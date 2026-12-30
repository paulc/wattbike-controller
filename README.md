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

## Step 0 probe runs

Save each run's output. These logs answer the open questions in SPEC.md §3 step 0
and become test fixtures.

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
