# wattbike

An offline BLE controller for the Wattbike Atom (Next Generation). See `SPEC.md`.

- `proto/`: `no_std` protocol crate with no dependencies (also builds for `thumbv7em-none-eabihf`)
- `cli/`: the `wattbike` binary (btleplug)

## Build

```
cargo test                     # unit tests (proto + cli)
cargo build --release
```

macOS needs nothing extra. Grant Bluetooth permission to your terminal when asked.
Linux needs BlueZ plus `libdbus-1-dev` and `pkg-config` (`sudo apt install libdbus-1-dev pkg-config`).

Close the Wattbike Hub app, or turn off Bluetooth on the phone, before connecting.

## Ride

```
wattbike ride                  # keep the bike's current mode
wattbike ride --erg 150        # start in ergo mode at 150 W
wattbike ride --gear 12        # start in gear mode, gear 12
wattbike ride --raw            # also print every Wattbike packet in hex
```

A status line is printed every second:

```
GEAR 12 | power 183 W | cad 78 rpm | dist 1.24 km
```

While riding, type a command and press Enter:

| Command | Effect |
|---|---|
| `e <watts>` | ergo mode at 0–2000 W |
| `g <gear>` | gear mode, gear 1–22 (turns ergo off first) |
| `q` | quit (Ctrl-C and Ctrl-D also quit) |

- **Confirmation:** each change is shown as `(setting …)` until the bike confirms it,
  then `bike set to …` is printed. If the bike doesn't confirm within 2 s, the command
  is resent once, then a warning is printed.
- **On exit:** ergo is turned off, and the ride's distance is printed.
- **Distance** is integrated from the bike's FTMS speed, because the bike doesn't send
  a distance itself.

The bike remembers its gear and ergo setting between connections.

Hardware checks: `SPEC.md` §4.3.

## Step 0 probe runs (done 2026-12-30)

Captures are in `proto/tests/fixtures/`. To re-run after a firmware update:

```
wattbike scan
wattbike probe --secs 20                  # 0.2/0.4: Get* replies, FTMS data while pedalling
wattbike probe --gear 6  --secs 30        # 0.3: does SetGear work without a session? pedal, feel resistance
wattbike probe --gear 16 --secs 30
wattbike probe --erg 150 --secs 45        # 0.3: does ergo hold ~150 W without a session?
wattbike probe --session --gear 16 --secs 30   # only if the above had no effect
wattbike probe --session --erg 150 --secs 45
```

Output: `>` lines are sent and `<` lines are received, each with a millisecond timestamp, the raw hex, and the decoded value.
