# Wattbike Atom offline controller: specification and plan

Target: Wattbike Atom Next Generation, SN 26113232.
Goal: control the bike and see basic data over BLE with no login and no internet.

Scope (v1):
- Set **ergo mode** (target watts) or **gear mode** (gear number)
- Show **current power** (W) and **distance** (km)

Platforms: first a Rust CLI on Linux (`btleplug`), later nRF52840 (Rust, embassy).

---

## 1. Findings

### 1.1 Sources

- Wattbike product page: the Atom supports BLE FTMS and ANT+ FE-C for third-party apps.
- Wattbike Hub APK 7.4.74 (`com.wattbike.powerapp`), decompiled with jadx. The
  classes used are listed below; their names are obfuscated, so they are given as
  jadx prints them:
  - `K8/c.java`: BLE GATT client (service UUIDs, how characteristics are found, write queue)
  - `communication/manager/model/WattbikeCommand.java`: command opcodes
  - `communication/manager/model/MonitorPackage.java`, `SendMonitorPackage.java`, `ReceiveMonitorPackage.java`: packet framing
  - `communication/manager/o.java`: ergo command encoding
  - `core/communication/manager/training/b.java`: gear and grade command encoding
  - `communication/manager/TestCommunicationManager.java`: the app's built-in simulated
    bike, which shows the exact bytes the app expects back for each response
  - `communication/manager/model/RawRevolution.java`, `K8/o.java`: stroke packets and the power formula
  - `communication/monitor/BleMonitor.java`, `Monitor.java`: how scanning picks out a bike model

The Hub app does **not** use FTMS. It talks to the bike over a proprietary Wattbike
GATT service. FTMS is what the bike offers to third-party apps such as Zwift.

### 1.2 Bike identification

| Item | Value |
|---|---|
| App model enum | `ATOM_2020` (serial range 26100000–26299999, so 26113232 is in it) |
| Advertised name | `WattbikeAtom26113232` (**confirmed**: full serial) |
| Proprietary service | `B4CC1223-BC02-4CAE-ADB9-1217AD2860D1` (**confirmed**) |
| Notify characteristic | `B4CC1224-BC02-4CAE-ADB9-1217AD2860D1` [Read, Notify] + CCCD (**confirmed**) |
| Write characteristic | `B4CC1225-BC02-4CAE-ADB9-1217AD2860D1` [Read, Write]: write *with* response (**confirmed**) |

All of these services were confirmed on the bike, on one connection (blescan, 2026-12-30):

| Service | Characteristics |
|---|---|
| CSC `0x1816` | `2A55` SC Control Point [W,Ind], `2A5B` CSC Measurement [N], `2A5C` Feature [R], `2A5D` Location [R] |
| CPS `0x1818` | `2A5D` Location [R], `2A63` CP Measurement [N], `2A65` CP Feature [R] |
| FTMS `0x1826` | `2ACC` Feature [R], `2AD2` Indoor Bike Data [N], `2AD5` Inclination Range [R], `2AD8` Power Range [R], `2AD9` Control Point [W,Ind], `2ADA` Status [N] |
| Wattbike `B4CC1223…` | `B4CC1224` [R,N], `B4CC1225` [R,W] |

There is no Supported Resistance Level Range (`2AD6`). FTMS "Set Target Resistance"
is therefore probably unsupported, which is one more reason to set gears over the
proprietary service.

The app finds the characteristics by their properties. The CLI uses the confirmed
UUIDs above, which is simpler and matches the bike.

The scan showed the device address as a UUID, so it was run on macOS (CoreBluetooth).
On macOS, `--device` must match by name rather than MAC address.

### 1.3 Proprietary packet format

Every BLE packet is **20 bytes**, zero-padded:

```
byte 0   : sequence number (u8). Outbound: incremented per packet, wraps.
byte 1   : device byte. Outbound for ATOM_2020 = 0x07.
           Inbound: the app accepts {0x02,0x03,0x06,0x0A,0x0D,0x0E}. 0x07 is not in that
           list, so the bike probably answers with 0x03. Do NOT filter on it; log it.
byte 2   : command (see table)
byte 3.. : payload (up to 17 bytes, little-endian)
```

The app keeps **one write in flight**: it waits for the write to complete and, if a
write fails, retries up to 5 times 333 ms apart.

Commands needed for v1 (each response arrives as a notification with the Get* code):

| Command | Code | Payload (out) | Response |
|---|---|---|---|
| SetErgoMode | `0xB9` | `[mode, watts_lo, watts_hi]`, mode `0x02`=on, `0x01`=off | GetErgoMode `0xBA` `[mode, u16 watts]` |
| GetErgoMode | `0xBA` | none | `0xBA` `[mode, u16 watts]` |
| SetGear | `0xB5` | `[gear]`, 1-based gear number | GetGear `0xB6` `[gear]` |
| GetGear | `0xB6` | none | `0xB6` `[gear]` |
| StartSession | `0x39` | see below | (maybe needed before the bike streams stroke data) |
| EndSession | `0x3A` | `[trigger=0x03]` | `0x3A` |
| GetVersionEx | `0x59` | none | `0x59` `[2 bytes, u32 fw*100, u16, u8]` (useful for checking the link works) |
| StrokePackage0 | `0x9E` | inbound | 4×f32: forceSum, time (s/rev), forceLeftSum, timeHalfTurn |
| StrokePackage1 | `0x9F` | inbound | 4×f32: forceMax, timeLeftPeak, timeRightPeak, heartRate |

Notes:
- **Gear mode** in the app means: if ergo is on, send `SetErgoMode [0x01, last_watts]`, then `SetGear [n]`.
  The default gear preset has **22 gears**; there is also an 11-gear preset. The CLI
  accepts 1–22 and reports what the bike echoes back.
- StartSession payload (Mobile, Just Ride): `[0x03, 0x01] + u64 start_ms + [0x00] (no
  workout id) + u32 0` = 15 bytes. Whether gear or ergo need a session is **unknown**
  and is tested in step 0.
- The mapping 0x9E→first half-stroke and 0x9F→second is inferred and needs a capture to confirm.

Power from proprietary stroke data, as computed in `RawRevolution.b.a`. This is a
fallback and cross-check only, because FTMS gives power directly:

```
t       = time                       (seconds per revolution)
F       = forceSum / (100 * t)
power   = 2π · F · L / t             L = crank length, default 0.17 m
cadence = 60 / t
```

Distance in the app comes from speed, which is modelled from power and the current
gear. That model is too involved to copy for v1, so **FTMS supplies distance**.

### 1.4 FTMS (standard, Bluetooth SIG spec)

Indoor Bike Data `0x2AD2` (notify). Little-endian; the fields appear in this order and
each one is present only when its flag bit is set:

| Flag bit | Field | Type / unit |
|---|---|---|
| 0 (**inverted**: 0 = present) | Instantaneous speed | u16, 0.01 km/h |
| 1 | Average speed | u16 |
| 2 | Instantaneous cadence | u16, 0.5 rpm |
| 3 | Average cadence | u16 |
| 4 | **Total distance** | **u24, m** |
| 5 | Resistance level | s16 |
| 6 | **Instantaneous power** | **s16, W** |
| 7 | Average power | s16 |
| 8 | Expended energy | u16 + u16 + u8 |
| 9 | Heart rate | u8 |
| 10 | MET | u8 |
| 11 | Elapsed time | u16 s |
| 12 | Remaining time | u16 s |

Control Point `0x2AD9` (write + indicate) is used only as a fallback for ergo:
`0x00` Request Control → `0x07` Start → `0x05` Set Target Power `s16 W`. It replies
with `0x80 <op> <result>`. There is no standard way to set a gear over FTMS.

---

## 2. Design

**Decision: control the bike over the proprietary service, and read data from FTMS.**

- Gear is only available on the proprietary service, so ergo goes through it too. That
  leaves one control channel, and both commands get an echo we can check.
- FTMS Indoor Bike Data gives power and distance as the bike itself computes them. No
  calibration or gear model is needed, and it is easy to parse on the MCU.
- Proprietary stroke power is decoded only to log it and cross-check FTMS (with `--raw`).

### 2.1 Crate layout (so the code can move to the MCU)

```
wattbike/
  Cargo.toml            # workspace
  proto/                # #![no_std], zero dependencies
    src/lib.rs          # UUID constants, encode/decode, FTMS parser, power calc
  cli/                  # std, btleplug
    src/main.rs
```

`proto` API (no allocation, plain byte slices in and out):

```rust
pub const DEVICE_ATOM_2020: u8 = 0x07;
pub enum Cmd { SetGear = 0xB5, GetGear = 0xB6, SetErgo = 0xB9, GetErgo = 0xBA, /* … */ }
pub fn encode(seq: u8, cmd: Cmd, payload: &[u8]) -> [u8; 20];
pub fn set_ergo(seq: u8, on: bool, watts: u16) -> [u8; 20];
pub fn set_gear(seq: u8, gear: u8) -> [u8; 20];
pub enum Event { Gear(u8), Ergo { on: bool, watts: u16 }, Stroke0 {..}, Unknown { cmd: u8 } }
pub fn decode(pkt: &[u8]) -> Option<Event>;
pub struct BikeData { power_w: Option<i16>, distance_m: Option<u32>, cadence_rpm: Option<f32>, speed_kmh: Option<f32> }
pub fn parse_indoor_bike_data(b: &[u8]) -> Option<BikeData>;
```

The same crate builds for `thumbv7em-none-eabihf`, and is used later with `trouble`
or `nrf-softdevice` on embassy.

### 2.2 CLI

Dependencies: `btleplug`, `tokio` (rt, macros, time, signal), `futures` (streams from
btleplug), `uuid` (already pulled in by btleplug). No clap or anyhow: arguments are
parsed by hand, and errors are returned as `Box<dyn Error>`.

```
wattbike scan                         # list nearby WattbikeAtom* devices (name, addr, RSSI)
wattbike probe [--device X] [--secs N] [--session] [--gear N | --erg W]
                                      # step 0: Get* commands, optional set, print raw notifications (WB + 2AD2)
wattbike ride  [--device X] [--erg W | --gear N] [--raw]
```

In `ride`, the CLI connects, subscribes to notifications, applies the starting mode,
then prints a status line once a second:

```
ERG 180W | power 178 W | cad 86 rpm | dist 3.42 km
```

Commands read from stdin while riding: `e <watts>`, `g <gear>`, `q`.
`--raw` prints every proprietary packet in hex, sent and received.

On quit (and on Ctrl-C), the CLI turns ergo off (`SetErgoMode [0x01, w]`) before
disconnecting. This avoids leaving the bike holding a fixed load.

Validation: watts 0–2000 (the Atom's maximum), gear 1–22. A Set command that gets no
matching Get* echo within 2 s is retried once, then reported as an error.

Close the official Hub app first, or turn off Bluetooth on the phone: the bike may
accept only one central at a time.

---

## 3. Plan

### Step 0: Discovery on the real bike (do this first; 0.1 done)
A minimal `probe` command that answers the open questions:
1. ~~Advertised name format, and whether FTMS `0x1826` and `B4CC1223…` are both
   present on one connection.~~ **Done**: `WattbikeAtom26113232`, and both are present (§1.2).
2. ~~Notify/write characteristic UUIDs~~ (**done**: `B4CC1224` / `B4CC1225`). Still to do:
   write `GetVersionEx`, `GetGear` and `GetErgoMode` to `B4CC1225`, and record the
   replies on `B4CC1224` (including the inbound device byte).
3. Whether `SetGear` and `SetErgoMode` take effect **without** StartSession. If they
   don't, add StartSession/EndSession to `ride`.
4. Whether FTMS Indoor Bike Data streams with no Control Point interaction, and which flags the bike sets.
5. Whether proprietary commands still work while the FTMS data subscription is active.

Save the hex captures in `proto/tests/fixtures/` and use them as golden test data.

**Exit:** all five answered. Update §1 of this spec with the results.

### Step 1: `proto` crate
Encoder, decoder, FTMS parser and power calculation, with unit tests (§4.1).
**Exit:** `cargo test -p proto` passes, and `cargo build -p proto --target thumbv7em-none-eabihf` builds.

### Step 2: CLI `scan` / `probe` / `ride`
**Exit:** the hardware checks in §4.3 pass.

### Step 3 (later): nRF52840 firmware
Embassy plus a BLE central stack, reusing `proto`. The UI could be buttons for gear
±/ergo ±, and a small display or RTT log for power and distance. Out of scope here.

---

## 4. Testing

### 4.1 Unit tests (`proto`, run on the host)
- **Framing:** `set_ergo(5, true, 200)` = `05 07 B9 02 C8 00` followed by 14 zero bytes;
  `set_gear(6, 12)` = `06 07 B5 0C` + zeros. The packet is always 20 bytes, and the
  sequence number wraps from 255 to 0.
- **Decoding:** the response bytes from `TestCommunicationManager`, for example
  `09 07 B6 06 …` decodes to `Gear(6)`, and `0D 07 BA 02 C8 00 …` decodes to
  `Ergo{on:true,watts:200}`. Also any inbound device byte, unknown commands
  (giving `Unknown`), and short packets (giving `None`, never a panic).
- **FTMS parser:** hand-built vectors for flag combinations (no speed via inverted bit
  0, distance and power only, all fields, a truncated buffer). Include the Atom's real
  flags once they are captured in step 0.
- **Power calculation:** for t = 0.7 s and forceSum chosen to give F = 150 N with L =
  0.17 m, the expected power is 2π·150·0.17/0.7 ≈ 228.9 W, within 0.1 W.
- **Replay:** run the step 0 captures through `decode` and `parse_indoor_bike_data`.
  The test checks that nothing panics and the values are plausible.

### 4.2 CLI logic tests
Keep the link-independent parts (argument parsing, stdin command parsing, status line
formatting, the retry-on-missing-echo state machine) as plain functions with unit
tests. No BLE mocking framework is needed.

### 4.3 Hardware acceptance checklist (manual, with the bike)

| # | Test | Pass criteria |
|---|---|---|
| H1 | `scan` with Wi-Fi/internet off | bike listed by name/addr |
| H2 | `probe` | GetVersionEx/GetGear/GetErgoMode replies received; 2AD2 notifications arrive while pedalling |
| H3 | `ride --erg 150`, pedal at 70 then 100 rpm | bike echoes `Ergo{on,150}`; displayed power settles at 150 ±10 W at both cadences |
| H4 | `e 250` while riding | echo 250; power moves to ≈250 within ~5 s |
| H5 | `ride --gear 8`, then `g 14`, at a steady cadence | echo `Gear(8)` then `Gear(14)`; power rises noticeably at the same cadence; resistance clearly changes |
| H6 | `g` while in ergo | ergo-off echo first, then gear echo; power now follows cadence |
| H7 | invalid input (`e -5`, `g 30`) | rejected locally, nothing sent |
| H8 | ride 2 km (by FTMS) | distance increases monotonically; matches the bike's own figure / a third-party app within 2 % over the same ride |
| H9 | `--raw` stroke power vs FTMS power | agree within ~5 % at steady state (checks the decode) |
| H10 | `q` / Ctrl-C during ergo | ergo-off sent; on next connect `GetErgoMode` reports off |
| H11 | pull the bike's power / walk out of range | CLI reports disconnect and exits cleanly (no hang) |

Cross-reference for H3–H8: if available, run Zwift or nRF Connect on the same session,
or compare against a previous Hub ride.

---

## 5. Risks and open questions
- A session may be required before gear or ergo take effect (step 0.3). The fix is
  known (StartSession), but it adds a little state.
- FTMS data and the proprietary service might not work together on one connection
  (step 0.5). If they don't, compute power from strokes. Distance would then need a
  model; the simplest is integrating FTMS speed, or failing that the app's default
  speed formula in `RawRevolution.b.a` (the polynomial in log10(power)).
- The gear count depends on the gearing preset configured on the bike (11 or 22).
  `GetGearsConfig` (`0xEB`) can read it later if needed.
- The proprietary protocol is undocumented and may change with firmware. Log the
  firmware version from `GetVersionEx` in captures.
