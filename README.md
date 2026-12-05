# Klipper Crash Alert

`klipper-crash-alert` is a lightweight background daemon written in Rust that polls [Moonraker](https://github.com/Arksine/moonraker) (Klipper's API server) and plays an audio notification when your 3D printer enters a crashed or disconnected state (such as a firmware shutdown, error, thermal runaway, or lost connection).

---

## Features

* **Smart Fault Detection:** 
  * **Immediate Alerts:** Instantly triggers on hard firmware crashes like `shutdown` or `error`.
  * **Grace Period Filtering:** Ignores brief connection drops or restarts by requiring a configurable number of consecutive failed polls (`--grace`) before alerting on soft faults or unreachable states.
* **Low Resource Footprint:** Optimized with release profiles (`opt-level = "s"`, LTO, and stripping) for minimal CPU and memory usage on single-board computers like the Raspberry Pi.
* **Audio Flexibility:** Uses `rodio` to probe and decode audio streams directly, supporting various audio formats regardless of file extension.
* **Systemd Integration:** Runs smoothly as a user-level service (`systemd`), allowing it to route audio securely through your active session (PipeWire / PulseAudio).

---

## Command-Line Options

    klipper-crash-alert [--url <moonraker_url>]
                        [--audio <path_to_audio_file>]
                        [--interval <seconds>]
                        [--grace <polls>]
                        [--repeat <seconds>]

| Flag | Default | Description |
| :--- | :--- | :--- |
| `--url` | `http://127.0.0.1:7125` | Moonraker API server URL. |
| `--audio` | `~/audio-crash.ini` | Path to the notification audio file. |
| `--interval` | `2` | Polling frequency in seconds. |
| `--grace` | `5` | Consecutive failed soft-fault polls required before triggering an alert. |
| `--repeat` | `0` | Re-play alert every N seconds while still crashed (`0` = play once per crash). |

---

## Installation Instructions

### Prerequisites
Ensure your Debian/Ubuntu-based host has the required ALSA development libraries installed for audio decoding:

    sudo apt update && sudo apt install -y libasound2-dev

If you do not have a modern Rust toolchain (v1.88+) installed, install it via `rustup`:

    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
    source "$HOME/.cargo/env"
    rustup default stable

### 1. Build and Install the Binary
Clone or copy this repository to your printer host, navigate into the project directory, and compile/install the binary to your cargo path:

    cargo install --path .

### 2. Configure Your Audio File
Place your notification audio file (e.g., MP3 or WAV) in your home directory and name it `audio-crash.ini` (or update the service path to match your file name):

    cp /path/to/your-alarm.mp3 ~/audio-crash.ini

### 3. Set Up the Systemd User Service
Create the user systemd directory if it does not already exist:

    mkdir -p ~/.config/systemd/user

Create and open the service file:

    nano ~/.config/systemd/user/klipper-crash-alert.service

Paste the following configuration into the file:

    [Unit]
    Description=Play a sound when Klipper crashes
    After=network-online.target sound.target

    [Service]
    ExecStart=%h/.cargo/bin/klipper-crash-alert --url http://127.0.0.1:7125 --audio %h/audio-crash.ini
    Restart=always
    RestartSec=3

    [Install]
    WantedBy=default.target

### 4. Enable and Start the Service
Reload systemd to register the user service, then enable and start it immediately:

    systemctl --user daemon-reload
    systemctl --user enable --now klipper-crash-alert

Verify that the service is running properly:

    systemctl --user status klipper-crash-alert

---

## Testing the Alert

You can verify your setup is working by triggering a test condition:
* **Immediate Test (Emergency Stop):** Type `M112` into your printer console (Mainsail/Fluidd). Klipper will enter a shutdown state and trigger the audio alert immediately. Click *Firmware Restart* afterward to recover.
* **Soft Fault Test:** Temporarily stop Moonraker via SSH (`sudo systemctl stop moonraker`). After the grace period passes, the alert will sound. Remember to start Moonraker back up (`sudo systemctl start moonraker`).

---

## License
Distributed under the MIT License. See `LICENSE` for more information.
