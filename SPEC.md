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
           Inbound: the bike's own counter. It keeps counting across connections.
byte 1   : device byte. Outbound for ATOM_2020 = 0x07.
           Inbound: 0x03 (confirmed). Don't filter on it.
byte 2   : command (see table)
byte 3.. : payload (up to 17 bytes, little-endian)
```

The app keeps **one write in flight**: it waits for the write to complete and, if a
write fails, retries up to 5 times 333 ms apart.

Commands needed for v1 (each response arrives as a notification with the Get* code):

| Command | Code | Payload (out) | Response |
|---|---|---|---|
| SetErgoMode | `0xB9` | `[mode, watts_lo, watts_hi]`, mode `0x02`=on, `0x01`=off | one GetErgoMode `0xBA` `[mode, u16 watts, 0x01]` (confirmed) |
| GetErgoMode | `0xBA` | none | `0xBA` `[mode, u16 watts, 0x01]` (confirmed) |
| SetGear | `0xB5` | `[gear]`, 1-based gear number | **two** GetGear `0xB6` packets: `[gear, 0x00]` then `[gear, 0x01]` (confirmed) |
| GetGear | `0xB6` | none | `0xB6` `[gear, 0x01]` (confirmed) |
| StartSession | `0x39` | see below | not needed for gear, ergo or FTMS data |
| EndSession | `0x3A` | `[trigger=0x03]` | `0x3A` |
| GetVersionEx | `0x59` | none | `0x59` `[00 68, u32 fw*100, 00 B9 00 03]`: 1035100 means firmware 10351 (confirmed) |
| StrokePackage0 | `0x9E` | inbound | 4×f32: forceSum, time (s/rev), forceLeftSum, timeHalfTurn |
| StrokePackage1 | `0x9F` | inbound | 4×f32: forceMax, timeLeftPeak, timeRightPeak, heartRate |

Notes:
- **Gear mode** in the app means: if ergo is on, send `SetErgoMode [0x01, last_watts]`, then `SetGear [n]`.
  The default gear preset has **22 gears**; there is also an 11-gear preset. The CLI
  accepts 1–22 and reports what the bike echoes back.
- The trailing byte after the gear is unexplained. It is probably "applied": `00` on
  the immediate acknowledgement, `01` once the change has taken effect. The decoder
  ignores it, and either packet counts as the echo.
- **Gear and ergo state persist on the bike across connections.** Gear 16 set in one
  run was still active at the start of the next, and ergo stays on until it is turned
  off. Turning ergo off on exit therefore matters.
- StartSession payload (Mobile, Just Ride): `[0x03, 0x01] + u64 start_ms + [0x00] (no
  workout id) + u32 0` = 15 bytes. It **isn't needed**: gear, ergo and FTMS data all
  worked without it. It stays in `proto` but v1 doesn't use it.
- No stroke packets (0x9E/0x9F) arrived without a session, so the stroke-power
  cross-check isn't available in v1. The mapping 0x9E→first half-stroke and 0x9F→second
  remains unconfirmed.

Power from proprietary stroke data, as computed in `RawRevolution.b.a`. This is a
fallback and cross-check only, because FTMS gives power directly:

```
t       = time                       (seconds per revolution)
F       = forceSum / (100 * t)
power   = 2π · F · L / t             L = crank length, default 0.17 m
cadence = 60 / t
```

Distance in the app comes from speed, which is modelled from power and the current
gear. The bike's FTMS speed is that same modelled speed: at about 83 rpm it read
22.7 km/h in gear 6, and about 32 km/h at 66 rpm in gear 16. **Distance is therefore
integrated from FTMS speed** (§1.4).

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

**What the Atom actually sends (confirmed):**
- The flags are always `0x0044`: instantaneous speed, cadence and power, and **no
  total distance**. Example frame: `44 00 AE 0C 85 00 E7 00` = 32.46 km/h, 66.5 rpm, 231 W.
- Notifications arrive about every 450–550 ms. The values change about once a second,
  so most frames are repeats.
- Data streams as soon as the characteristic is subscribed, with no Control Point
  interaction, and it runs alongside the proprietary service on the same connection.

Distance is the integral of speed over time, computed by `proto::Odometer`. Each
frame's speed is held until the next frame arrives, and a gap longer than 2 s is
counted as 2 s, so a dropped link doesn't add distance.

The bike also has CSC `0x1816` (cumulative wheel revolutions). It could serve as a
cross-check later, but the virtual wheel circumference is unknown.

Control Point `0x2AD9` (write + indicate) is used only as a fallback for ergo:
`0x00` Request Control → `0x07` Start → `0x05` Set Target Power `s16 W`. It replies
with `0x80 <op> <result>`. There is no standard way to set a gear over FTMS.

---

## 2. Design

**Decision: control the bike over the proprietary service, and read data from FTMS.**

- Gear is only available on the proprietary service, so ergo goes through it too. That
  leaves one control channel, and both commands get an echo we can check.
- FTMS Indoor Bike Data gives power and speed as the bike itself computes them.
  Distance is integrated from that speed (§1.4). No calibration or gear model is
  needed, and it is easy to do on the MCU.
- Proprietary stroke power is decoded but not used in v1. The bike only streams it
  during a session.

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
pub struct Odometer;  // update(now_ms, speed_kmh), metres()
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
wattbike ride  [--device X] [--erg W | --gear N] [--raw]   # --raw: hex of every WB packet
```

In `ride`, the CLI connects, subscribes to notifications, applies the starting mode,
then prints a status line once a second:

```
ERG 180W | power 178 W | cad 86 rpm | dist 3.42 km
```

Commands read from stdin while riding: `e <watts>`, `g <gear>`, `q`. EOF (Ctrl-D)
also quits. `--raw` prints every proprietary packet in hex, sent and received.
With no `--erg` or `--gear`, the bike keeps its current mode, which `GetGear` and
`GetErgoMode` read at connect.

The confirm and retry logic lives in `RideState`, which does no I/O. Its methods
return the packets to send, and the unit tests drive it with captured echo sequences.
A pending change is shown in the status line as `(setting GEAR 8)`.

If no FTMS frame arrives for 5 s, `ride` checks `is_connected()` and exits if the link
has dropped. Turning ergo off on exit is bounded at 2 s, so a dead link can't hang it.

On quit (and on Ctrl-C), the CLI turns ergo off (`SetErgoMode [0x01, w]`) before
disconnecting. This avoids leaving the bike holding a fixed load.

Validation: watts 0–2000 (the Atom's maximum), gear 1–22. A Set command that gets no
matching Get* echo within 2 s is retried once, then reported as an error.

Close the official Hub app first, or turn off Bluetooth on the phone: the bike may
accept only one central at a time.

---

## 3. Plan

### Step 0: Discovery on the real bike (**done** 2026-12-30)
A minimal `probe` command answered the open questions. Captures are in
`proto/tests/fixtures/probe-2026-12-30.log`.
1. **Name and services:** `WattbikeAtom26113232`, with FTMS and the Wattbike service
   on one connection (§1.2).
2. **Characteristics and replies:** `B4CC1224` notifies and `B4CC1225` takes writes.
   Replies come back in about 60–90 ms with inbound device byte `0x03` (§1.3).
3. **No session needed:** `SetGear` and `SetErgoMode` work without StartSession. Gear 6
   gave about 60 W at 83 rpm and gear 16 about 215 W at 66 rpm. Ergo held 150 W ±10 at
   76 rpm after about 10 s.
4. **FTMS data:** it streams with no Control Point interaction. The flags are `0x0044`
   (speed, cadence, power) and there is **no distance**, so distance is integrated (§1.4).
5. **Both together:** proprietary commands work while FTMS data is subscribed.

### Step 1: `proto` crate
Encoder, decoder, FTMS parser, power calculation and odometer, with unit and replay
tests (§4.1). **Done.**
**Exit:** `cargo test -p wattbike-proto` passes, and `cargo build -p wattbike-proto --target thumbv7em-none-eabihf` builds.

### Step 2: CLI `scan` / `probe` / `ride`
Implemented, and the unit tests pass. It has **not yet been run on the bike**.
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
- **Odometer:** constant speed, stopping, a long gap being capped, and the clock going backwards.
- **Replay** (`proto/tests/replay.rs`, using the step 0 captures):
  - Every sent packet must equal what the builders produce.
  - Every bike packet must decode, with device byte `0x03`, and include the expected
    gear and ergo states.
  - Every FTMS frame must parse with flags `0x0044`.
  - Integrating the 21.5 s gear 16 stream must give 160–185 m.

### 4.2 CLI logic tests
Keep the link-independent parts (argument parsing, stdin command parsing, status line
formatting, the retry-on-missing-echo state machine) as plain functions with unit
tests. No BLE mocking framework is needed.

### 4.3 Hardware acceptance checklist (manual, with the bike)

| # | Test | Pass criteria |
|---|---|---|
| H1 | `scan` with Wi-Fi/internet off | bike listed by name/addr |
| H2 | `probe` | GetVersionEx/GetGear/GetErgoMode replies received; 2AD2 notifications arrive while pedalling (**passed** 2026-12-30) |
| H3 | `ride --erg 150`, pedal at 70 then 100 rpm | bike echoes `Ergo{on,150}`; displayed power settles at 150 ±10 W at both cadences (probe: passed at 76 rpm) |
| H4 | `e 250` while riding | echo 250; power moves to ≈250 within ~5 s |
| H5 | `ride --gear 8`, then `g 14`, at a steady cadence | echo `Gear(8)` then `Gear(14)`; power rises noticeably at the same cadence; resistance clearly changes |
| H6 | `g` while in ergo | ergo-off echo first, then gear echo; power now follows cadence |
| H7 | invalid input (`e -5`, `g 30`) | rejected locally, nothing sent |
| H8 | ride about 2 km | distance increases monotonically, and matches a Hub ride or a third-party app (Zwift etc.) over a similar ride within 3 % |
| H9 | `q` / Ctrl-C during ergo | ergo-off sent; on next connect `GetErgoMode` reports off |
| H10 | pull the bike's power / walk out of range | CLI reports disconnect and exits cleanly (no hang) |

Cross-reference for H3–H8: if available, run Zwift or nRF Connect on the same session,
or compare against a previous Hub ride.

---

## 5. Risks and open questions
- Integrated distance may drift slightly from the Hub app's figure, because the app
  integrates per revolution while we integrate per second of FTMS speed. H8 checks it.
- The gear count depends on the gearing preset configured on the bike (11 or 22).
  `GetGearsConfig` (`0xEB`) can read it later if needed.
- The proprietary protocol is undocumented and may change with firmware. Log the
  firmware version from `GetVersionEx` in captures.
