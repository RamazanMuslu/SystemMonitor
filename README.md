# SystemMonitor

A lightweight Linux dashboard that shows CPU, RAM, GPU and network usage in a web browser. The backend is written in Rust and serves a single HTML page with live updates over WebSocket.

## Features

- **CPU**: global usage and per-core usage, updated every second
- **Memory (RAM)**: usage percentage, used and total GB
- **GPU**: name, utilization, and VRAM usage
  - NVIDIA cards via `nvidia-smi`
  - AMD cards via `rocm-smi`
  - If no supported GPU is found, the GPU card is hidden in the dashboard
- **Network**: live download and upload speed in Mbps, with a 60-sample history chart
  - Traffic is captured with `libpcap` on the default network interface
- **Language**: English and Turkish, switchable from the dropdown in the bottom-left corner
- **Single WebSocket connection**: one message per second carries all the data

## Requirements

- Linux
- Rust and Cargo (stable toolchain)
- `libpcap` development headers
  - Debian/Ubuntu: `sudo apt install libpcap-dev`
  - Fedora: `sudo dnf install libpcap-devel`
  - Arch: `sudo pacman -S libpcap`
- `setcap` (from `libcap`) for granting network capture permissions
  - Debian/Ubuntu: `sudo apt install libcap2-bin`
  - Fedora: `sudo dnf install libcap`
  - Arch: `sudo pacman -S libcap`
- Optional, for GPU data:
  - `nvidia-smi` for NVIDIA cards
  - `rocm-smi` for AMD cards

## Installation

### 1. Clone and build

```bash
git clone https://github.com/RamazanMuslu/SystemMonitor.git
cd SystemMonitor
cargo build --release
```

### 2. Grant network capture permissions

Packet capture needs raw socket access. Instead of running the program with `sudo`, give the binary the required capabilities:

```bash
sudo setcap cap_net_raw,cap_net_admin=eip target/release/SystemMonitor
```

This command must be run again after every rebuild, because rebuilding the binary removes its capabilities.

### 3. Run

The server reads `index.html` from the current working directory, so start the program from the project folder:

```bash
./target/release/SystemMonitor
```

Then open the dashboard in your browser:

```
http://127.0.0.1:8844
```

## Running as a systemd service

The repository includes two helper scripts that set up the program to start automatically at boot and run in the background.

```bash
chmod +x install-service.sh remove-service.sh
./install-service.sh
```

`install-service.sh`:

- Builds the release binary if it does not exist yet
- Applies the `setcap` permissions
- Creates the `system-monitor.service` unit in `/etc/systemd/system/`
- Enables and starts the service

The service runs as the user who started the installation and uses the project folder as its working directory, so `index.html` is found correctly.

Useful commands after installation:

```bash
systemctl status system-monitor
journalctl -u system-monitor -f
sudo systemctl restart system-monitor
```

To remove the service:

```bash
./remove-service.sh
```

`remove-service.sh` stops and disables the service, deletes the unit file, and removes the capabilities from the binary. The project files themselves are not deleted.

Both scripts ask for `sudo` when needed.

## Updating

After pulling new changes or updating the Rust toolchain, run:

```bash
./finish-upgrade.sh
```

This script:

- Rebuilds the release binary
- Re-applies the packet capture capabilities (they are removed on every rebuild)
- Restarts the `system-monitor` service if it is installed

Run it as a regular user. It asks for `sudo` only when needed.

## Configuration

- **Port**: set in `src/main.rs` as `SERVER_ADDR` (default `127.0.0.1:8844`)
- **Network device**: the program uses the default device returned by `pcap`. Change `Device::lookup()` if you want a specific interface.

## Known limitations

- Upload and download are estimated from the source IP address of each packet. IPv4 packets from private addresses are counted as upload, everything else as download. This is a heuristic and may not match your router's numbers exactly.
- AMD GPU support depends on the output format of `rocm-smi`, which changes between ROCm versions.
- Intel GPUs are not supported yet.
- Only Linux is supported.

## License

MIT