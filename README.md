# EBD-USB Studio — Native (Rust single executable)

## Download for Mac

**[Download the latest release](https://github.com/devicee/ebd-studio/releases/latest)** (Apple Silicon, M1 or newer; no Rust needed).

Unzip it, move **EBD-USB Studio** to Applications and open it. The app is not signed with an Apple
developer account, so macOS blocks it the first time: if you trust it, go to **System Settings →
Privacy & Security** and click **Open Anyway**. On Intel Macs or Linux, build it from source (below).

## About

A self-contained desktop rewrite of EBD-USB Studio in **Rust + egui/egui_plot**. One executable owns
the serial port, runs the load state machine and draws the live dashboard — no Python, Node, browser,
web server or runtime installation required.

| | |
|---|---|
| Source | Rust / Cargo project in this repository (the single-executable desktop app only) |
| Build output | `target/release/ebd-studio` — one native executable (~5.6 MB stripped on macOS arm64, ad-hoc linker-signed) |
| Build toolchain used | rustc / cargo 1.100.1 |
| GUI | eframe 0.38.1 (glow/OpenGL backend), egui_plot 0.39.0 |
| Serial | serialport 4.10.1 |
| Timestamps for CSV names | chrono 0.4 |
| Native Save dialog | rfd 0.18 (macOS NSSavePanel; Linux XDG desktop portal via default features) |

![Native app during a simulated discharge with Keep full history checked](docs/native-running.png)

With **Keep full history** unchecked the plots slide to follow only the newest 100 recorded points;
CSV export still contains the whole run:

![Native app showing only the newest 100 points](docs/native-window.png)

## Build and run from source

Build from the repository root, then run the single executable:

```bash
cargo build --release
./target/release/ebd-studio
./target/release/ebd-studio --version
./target/release/ebd-studio --help
```

- **No hardware?** The port dropdown starts on **Demo simulator** when no USB load is found. Press
  **Connect**, then **Start load** (defaults 1.000 A, 3.00 V cutoff; the 30 mAh demo cell drains in
  1–2 minutes). Each new Start while off uses a freshly charged simulated cell, so you can repeat
  discharges without reconnecting.
- **Real EBD-USB+?** Plug it in, press **Rescan**, pick its USB serial port from the dropdown, press
  **Connect**, set current/cutoff and press **Start load**. **Rescan** replaces the dropdown with the
  ports the OS reports right now: a device that disappeared is removed, and if it was selected the
  selection moves to the first remaining port or back to Demo simulator. No stale port entries are
  kept (while connected the picker is locked and simply shows the active port's name).
- **Export CSV** opens the native macOS **Save dialog** (`rfd` / `NSSavePanel`) so you can choose the
  filename and folder. It defaults to `~/Downloads/ebd-usb-YYYYMMDD-HHMMSS.csv` (or the current
  directory if `~/Downloads` does not exist); `.csv` is appended automatically if you type a filename
  without an extension. Cancelling the dialog writes nothing. On success the full saved path is shown
  in a banner. CSV columns: `seconds,volts,amps,watts,d_plus,d_minus,mah,wh,load_on`.

## What it does

- Same protocol as the original `ebd.py`: 9600 8E1, `FA <type> <data> <xor> F8`, base-240 values,
  10 ms inter-byte pacing, raw-XOR checksum.
- Same single-owner serial worker model: `disconnected → connecting → ready → starting → running →
  stopping → ready`, plus `error`; `CONNECT`, `START` retries (2 s, max 5), `UPDATE` until echoed,
  `TOGGLE` (resent only when a fresh reading shows the load is still on, until a reading confirms
  off; 15 s timeout), `DISCONNECT`.
- Safe shutdown: if the load is running when you press Disconnect or close the window, the app keeps
  retrying the off command and waits for confirmation before exiting. A load that is already on when
  you connect is treated as a running load, so Stop and Disconnect work on it too.
- On `error` (no data, or off not confirmed) the app sends a best-effort failsafe: `UPDATE` with 1 mA
  and a 21 V cutoff, which should make the load trip its own cutoff. The protocol has no absolute "off"
  command, and nothing can be sent if the USB link is dead, so **the load may still be on after an
  error**: disconnect the source under test. On a real EBD-USB+, raising the
  cutoff to 21 V while running does switch the load off; the full error path is tested against a
  simulated load only.
  Reset returns to disconnected.
- Live cards: voltage (V), current (A), power (W). Run summary: charge (mAh), energy (Wh), elapsed
  time, load state, D+/D− data-line voltages.
- Two stacked live plots sharing one time axis: voltage (amber) and current (cyan), auto-scaling
  continuously. **Hover anywhere over either plot**: the shared cursor line moves across both charts
  and the legend switches to `CURSOR` mode, showing the elapsed time at the mouse position and the
  voltage and current values of both drawn lines at that x position (linearly interpolated between
  the surrounding samples, so it tracks the visible segments; clamped at the first/last point). Move
  the mouse off the chart and the legend returns to the latest recorded reading.
- **Keep full history** checkbox (above the chart, **checked by default**): when checked, every
  recorded point of the run is plotted compressed into the chart; when unchecked, the chart follows
  the newest **100** recorded points in real time (a sliding window, shorter if fewer than 100 points
  exist). The footer shows which view is active and the point counts. This is a view-only option:
  recordings stay complete and **Export CSV always writes every recorded point**, whichever way the
  checkbox is set.
- Only samples taken with the load actually **on** during an active run are recorded and plotted, so
  finished runs don't end with a vertical drop. Totals/clock start at the first on-frame; idle
  readings still update the cards.
- Current and cutoff inputs accept dot or comma decimals; validation mirrors device limits
  (0.001–4.000 A, 0–21 V). While running, **Update setpoints** is enabled only when the entered values
  differ from the applied target.

### Design notes

- Native desktop window (no browser, server, remote access or Python/Node runtime).
- The chart auto-scales continuously (oscilloscope style) rather than drag-zoom; cursor hover shows
  interpolated values for both lines.
- CSV export uses a native OS Save dialog; cancel-safe, and the OS dialog remembers recent folders.
- Version 0.2.6.

## Rebuild on macOS

Requirements: Rust stable via [rustup](https://rustup.rs) and the Xcode command-line tools. From the
repository root:

```bash
cargo test                 # 29 tests: 6 protocol, 9 UI helper/CSV/layout/port-list/cursor tests, 14 session state-machine tests
cargo build --release      # -> target/release/ebd-studio
./target/release/ebd-studio
```

For an Intel Mac, compile on that Mac (`rustup target add x86_64-apple-darwin` and build there; no
cross-linker is configured in this repo).

## Rebuild on Linux

The code is pure Rust and uses only cross-platform crates; only eframe's `x11`/`wayland` features and
serialport's libudev discovery need Linux system libraries. On Debian/Ubuntu:

```bash
sudo apt-get update
sudo apt-get install -y build-essential pkg-config curl \
  libudev-dev libx11-dev libxi-dev libxcursor-dev libxrandr-dev libxinerama-dev \
  libxkbcommon-dev libxkbcommon-x11-dev libgl1-mesa-dev libegl1-mesa-dev libwayland-dev

curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
source "$HOME/.cargo/env"
# from the repository root:
cargo test
cargo build --release      # -> target/release/ebd-studio (x86_64 or aarch64 Linux ELF)
```

On Fedora/RHEL the equivalent packages are `gcc pkgconf-pkg-config systemd-devel libX11-devel
libXi-devel libXcursor-devel libXrandr-devel libXinerama-devel libxkbcommon-devel
libxkbcommon-x11-devel mesa-libGL-devel mesa-libEGL-devel wayland-devel`.

Notes for Linux hardware:

- The EBD-USB+ appears as `/dev/ttyUSB0` or `/dev/ttyACM0` (or `/dev/serial/by-id/...`). Give your
  user access: `sudo usermod -aG dialout "$USER"`, then log out/in. The port picker lists USB serial
  ports reported through libudev.
- Linux was **not** compiled or run in this environment (only macOS arm64 was); the Cargo project is
  set up for it (eframe features `glow`, `x11`, `wayland`). If your distro's OpenGL/Wayland stack
  differs, adjust the package list above; the Rust code has no platform-specific branches.
- The Save dialog uses `rfd`'s XDG desktop portal backend on Linux (standard on desktop distributions);
  if no portal is available, use the equivalent native file picker/portal package for your desktop.

## Architecture

```
.
├── Cargo.toml / Cargo.lock
├── LICENSE
├── docs/              # screenshots used by this README
├── src/
│   ├── main.rs        # window setup, CLI --version/--help
│   ├── app.rs         # egui desktop UI: theme, widgets, plots, actions, CSV export
│   ├── lib.rs         # library exports for tests
│   ├── protocol.rs    # pure wire protocol + unit tests
│   ├── transport.rs   # Transport trait, SerialTransport, USB port discovery
│   ├── simulator.rs   # protocol-speaking demo load (tiny Li-ion cell model)
│   └── session.rs     # worker thread + state machine + event channel
└── tests/session.rs   # simulator-driven integration/state-machine tests
```

- `LoadSession` spawns one named worker thread (`ebd-load-session`) that exclusively owns the
  `Box<dyn Transport>`. UI calls (`connect`, `start_load`, `stop_load`, `disconnect`, `begin_shutdown`)
  mutate a mutex-protected `Core` status and emit `Event::Status`/`Event::Reading` over an mpsc
  channel. The worker polls the shared status between frames and performs all blocking I/O; the UI
  thread never blocks on the serial device.
- `SimulatedTransport` decodes actual command frames and returns valid 19-byte measurement frames
  with deterministic noise. Model: 30 mAh cell, OCV `3.05 + 1.15·SoC`, 0.12 Ω internal resistance;
  cutoff turns the load off when loaded VBUS falls below the setpoint. A new `START` while off resets
  remaining capacity to full.
- `app.rs` drains events each frame, keeps the current/last run's recorded readings and two point
  series, and computes explicit plot bounds (`fit_bounds`) every frame for oscilloscope-style
  auto-scaling. Current setpoint is editable with a slider (1 mA steps) or numeric field.
- `cargo test` covers protocol frames, validation/formatting helpers, and the session state machine
  (start/stop, setpoint update, auto-cutoff + restart with fresh cell, invalid actions, disconnect
  while running, shutdown while running).

## Hardware caveat

Automated tests and screenshot verification use the built-in simulator. The app has also been used
with a physical EBD-USB+ on macOS arm64 (the unit streams a measurement roughly every 2 seconds /
~0.5 Hz over this protocol; the simulator intentionally runs faster at 10 Hz for demos). Linux has not
been tested on hardware here. The wire format, pacing, retries and toggle-off logic follow the
original project's proven protocol, and the captured real protocol frames are part of the Rust unit
tests.
