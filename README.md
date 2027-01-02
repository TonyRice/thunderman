# Thunderman

Thunderman is a native GNOME desktop utility for managing **Thunderbolt / USB4
devices** on Linux. It safely ejects external NVMe storage, disconnects eGPUs,
manages Thunderbolt authorization, and provides a top-bar indicator with quick
device actions.

Built with **Rust, Relm4, GTK4, and libadwaita**, Thunderman follows your GNOME
theme, dark mode, fonts, and accessibility settings without a webview or
external daemon.

## Screenshots

![Thunderman Devices page](docs/screenshots/devices.png)

| Settings | Logs & Diagnostics |
| --- | --- |
| ![Thunderman Settings](docs/screenshots/settings.png) | ![Thunderman Logs & Diagnostics](docs/screenshots/diagnostics.png) |

## Features

- **Safe NVMe ejection** — unmounts filesystems, disables swap, closes
  dm-crypt/LVM holders, checks open handles, flushes caches, then removes the
  PCIe device.
- **Safe eGPU disconnect** — checks display outputs and GPU users before
  removing the GPU and its audio function so an enclosure can be unplugged
  safely.
- **GPU performance levels** — per-GPU AMD DPM selector with `Auto`, `High`,
  `Low`, `Manual`, and profile presets.
- **Thunderbolt management** — inspect domains, root ports, security, IOMMU
  protection, connected/stored devices, authorize/deauthorize, and forget
  stored devices.
- **Top-bar indicator** — status icon with quick **Eject NVMe** and
  **Disconnect GPU** submenus.
- **Sleep safely with an eGPU** — optionally disconnect a Thunderbolt eGPU
  before suspend or hibernate so it restores cleanly on wake.
- **Built-in diagnostics** — command log with exit statuses, output, error
  filtering, copying, and clearing.
- **GNOME integration** — hides to the top bar when closed and can start hidden
  at login.

Internal NVMe drives, integrated GPUs, and other built-in PCI devices are hidden
from the Devices page by default so only removable Thunderbolt hardware is
shown.

## Requirements

Tested on Ubuntu 26.04 with GNOME 50, GTK 4.22, and libadwaita 1.9.

Runtime packages:

```bash
sudo apt install bolt util-linux pciutils psmisc cryptsetup lvm2
```

For the top-bar indicator, enable Ubuntu's **AppIndicators** GNOME Shell
extension (`ubuntu-appindicators@ubuntu.com`).

Build dependencies (Ubuntu/Debian):

```bash
sudo apt install build-essential pkg-config \
  libgtk-4-dev libadwaita-1-dev libglib2.0-dev \
  libwayland-dev libxkbcommon-dev
```

## Install

### User-local install (recommended)

```bash
git clone <your-fork-or-repo-url> thunderman
cd thunderman
make install
```

This builds the release binary and installs the binary to `~/.local/bin`, the
icon to `~/.local/share/icons/hicolor`, and the launcher to
`~/.local/share/applications`, refreshing the icon and desktop caches.

Launch **Thunderman** from the GNOME application grid. On first launch it will
enable the systemd user login service automatically. Remove the user-local
install with `make uninstall`.

### System-wide install

```bash
make build
sudo make install-system
```

This installs to `/usr/local/bin/thunderman`, `/usr/share/icons/hicolor`, and
`/usr/share/applications`. Override `PREFIX`, `DATADIR`, or `DESTDIR` if needed.
Remove the system-wide install with `sudo make uninstall-system`.

## Usage

- Open **Devices** to inspect attached Thunderbolt NVMe storage, GPUs, and
  Thunderbolt/USB4 peripherals.
- Click **Safely eject** on an NVMe card or **Safely disconnect GPU** on a GPU
  card, confirm the listed actions, and follow the result message.
- Use the top-bar indicator for quick access without opening the window.
- Open **Settings** to toggle login startup, reveal internal devices, or enable
  **Disconnect eGPU before sleep**.
- Open **Logs & Diagnostics** to review privileged commands and copy a summary.

Closing the window hides Thunderman to the top bar. Use **Quit Thunderman** in
the main menu or indicator menu to exit.

## Troubleshooting

- **Internal devices not listed**: intended. Enable **Settings → Show internal
  devices** to show them; safe eject/disconnect remains disabled for internal
  hardware.
- **Top-bar indicator missing**: verify the AppIndicators extension is enabled:
  `gnome-extensions list --enabled | grep appindicator`.
- **Sleep refused with an eGPU attached**: the pre-sleep hook could not safely
  disconnect the GPU. Disconnect the display or close GPU apps and retry.

See [TECHNICAL.md](TECHNICAL.md#troubleshooting) for detailed hardware, sleep,
and `pkexec` troubleshooting.

## Documentation

- [TECHNICAL.md](TECHNICAL.md) — architecture, privileged helper, sleep hooks,
  files and interfaces, security model, development, and full troubleshooting.
- [CHANGELOG.md](CHANGELOG.md) — release notes.

## License

MIT — see [LICENSE](LICENSE).
