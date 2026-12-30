# Thunderman

Thunderman is a native GNOME desktop utility for managing **Thunderbolt / USB4
devices** on Linux. It safely ejects external NVMe storage, disconnects eGPUs,
manages Thunderbolt authorization, and provides a top-bar indicator with quick
device actions.

Built with **Rust, Relm4, GTK4, and libadwaita**, Thunderman follows your GNOME
theme, dark mode, fonts, and accessibility settings without a webview or
external daemon.

## Features

- **Safe NVMe ejection** — unmount filesystems, disable swap on the target
  device, close dm-crypt/LVM holders, check open handles, flush caches, and
  remove the PCIe device.
- **Safe eGPU disconnect** — checks display outputs and GPU users, then removes
  the GPU and its HDMI audio function from the PCI bus so the enclosure can be
  unplugged safely.
- **GPU performance levels** — per-GPU selector for AMD DPM levels such as
  `Auto`, `High`, `Low`, and profile presets.
- **Thunderbolt management** — inspect domains, root ports, security level,
  IOMMU protection, connected/stored devices, authorize/deauthorize (when
  supported by the controller), and forget stored devices.
- **Top-bar indicator** — icon-only status (connected, unauthorized, or
  disconnected) with submenus for safely ejecting NVMe drives or disconnecting
  GPUs without opening the window.
- **Built-in diagnostics** — command log with exit statuses, stdout/stderr and
  copy/clear actions.
- **Settings** — enable login startup (systemd user service, on by default),
  optionally show internal devices on the Devices page, and lock the screen
  instead of suspending when the lid closes (handy with an eGPU attached).
- **GNOME integration** — hides to the top bar on minimize/close and starts
  hidden at login when login startup is enabled.

Internal NVMe drives, integrated GPUs, and other built-in PCI devices are hidden
from the main Devices page by default so only removable Thunderbolt hardware is
shown.

## How it works

### Safe NVMe eject

For a selected Thunderbolt-attached NVMe controller, the privileged helper runs:

1. Re-validates that the PCI device is behind a Thunderbolt PCIe root port.
2. Finds all namespaces, partitions, and recursive device-mapper holders.
3. Disables swap on the target block devices or target swap files.
4. Unmounts target mountpoints deepest-first with normal `umount` (no lazy or
   forced unmounts).
5. Tears down `dm-*` holders leaf-first (`cryptsetup close` for `CRYPT-`
   mappings, otherwise `dmsetup remove`).
6. Checks for open block-device handles with `fuser`.
7. Runs `sync` and `blockdev --flushbufs /dev/<namespace>`.
8. Writes `1` to `/sys/bus/pci/devices/<bdf>/remove`.

Any busy filesystem, open handle, active swap, non-Thunderbolt target, or
unsupported holder aborts the operation before the PCI remove.

### Safe GPU disconnect

For a Thunderbolt-attached display controller, the helper:

1. Re-validates the PCI path against Thunderbolt root ports.
2. Refuses if any display connector reports `connected`.
3. Refuses if a process has the GPU's `renderD*` node or `/dev/kfd` open, or a
   non-compositor/non-root process holds a GPU `card*` node.
4. Refuses unexpected non-display/non-audio functions at the same PCI slot.
5. Removes sibling audio functions first, then the GPU, via
   `/sys/bus/pci/devices/<bdf>/remove`.
6. Verifies the primary PCI device disappeared.

The Thunderbolt controller remains authorized (needed on controllers where
`deauthorization=0`), and the enclosure can be unplugged after the helper
reports success.

### GPU performance level

For a GPU that exposes `power_dpm_force_performance_level` (AMD `amdgpu`), the
GPU card includes a **Performance level** selector:

- `Auto` (driver default), `High`, `Low`, `Manual`, and the `profile_standard`,
  `profile_min_sclk`, `profile_min_mclk`, and `profile_peak` presets.
- The privileged helper validates the request and writes only to the selected
  GPU's `/sys/class/drm/<card>/device/power_dpm_force_performance_level`.
- Selecting `Auto` restores the driver's default behavior.
- This controls amdgpu DPM clocks/power state (GPU performance), not the PCIe
  link speed. The setting is not persisted across GPU removal/reconnect; the
  driver returns to its default on probe.

### Lid close behavior

**Settings → Power and lid** includes a switch to lock the screen instead of
suspending when the lid closes. Enabling it writes
`/etc/systemd/logind.conf.d/99-lid.conf` through the privileged helper:

```ini
[Login]
HandleLidSwitch=lock
HandleLidSwitchExternalPower=lock
HandleLidSwitchDocked=ignore
```

The helper then runs `systemctl reload systemd-logind` so the change takes
effect immediately. Disabling the switch removes that drop-in and reloads
`systemd-logind` again. The switch reflects the actual contents of the managed
drop-in file; if the file is edited manually or removed, Thunderman shows it as
off unless it matches the configuration above, and enabling the switch replaces
it with the managed configuration.

### Top-bar indicator

The indicator uses StatusNotifierItem/AppIndicator via `ksni` and is displayed
by Ubuntu's AppIndicators GNOME Shell extension (`ubuntu-appindicators`). It
uses only a single icon slot with no text label:

- `thunderbolt-symbolic` — a Thunderbolt device, NVMe, or GPU is connected.
- `dialog-warning-symbolic` — a Thunderbolt device is attached but not
  authorized.
- `thunderbolt-acquiring-symbolic` — no Thunderbolt device connected.

Hovering shows a tooltip with connected device names and NVMe/GPU counts; the
same status text appears as the first line of the menu.

The indicator menu includes:

- Status line and connected device names.
- **Eject NVMe** submenu with **Safely eject \<device\>** entries.
- **Disconnect GPU** submenu with **Safely disconnect \<device\>** entries.
- **Show Thunderman**, **Hide to top bar**, **Refresh**, and **Quit Thunderman**.

Selecting an eject/disconnect entry opens the confirmation dialog in the app
and then runs the same privileged helper as the Devices page.

### Login startup

On first launch, Thunderman enables login startup by default using a per-user
systemd service:

- Unit file: `~/.config/systemd/user/thunderman.service`
- Started with `--hidden`, so it appears only in the top bar at login.
- Managed with the Settings switch or directly:

```bash
systemctl --user status thunderman.service
systemctl --user enable thunderman.service
systemctl --user disable thunderman.service
```

Disabling from the Settings switch or with `systemctl --user disable` is
persisted and is not undone on later launches. The unit file remains installed
so you can re-enable it at any time.

If systemd is unavailable, Thunderman falls back to XDG autostart at
`~/.config/autostart/thunderman.desktop`.

## Requirements

Thunderman targets modern GNOME systems (tested on Ubuntu 26.04 with GNOME 50,
GTK 4.22, and libadwaita 1.9).

Build dependencies (Ubuntu/Debian):

```bash
sudo apt update
sudo apt install build-essential pkg-config \
  libgtk-4-dev libadwaita-1-dev libglib2.0-dev \
  libwayland-dev libxkbcommon-dev
```

Runtime tools:

```bash
sudo apt install bolt util-linux pciutils psmisc cryptsetup lvm2
```

Runtime packages provide `boltctl`, `fuser`, `umount`, `swapoff`, `sync`,
`blockdev`, `cryptsetup`, and `dmsetup`. The Ubuntu AppIndicators extension
(`ubuntu-appindicators@ubuntu.com`) should be enabled for the top-bar indicator.

## Build

```bash
git clone <your-fork-or-repo-url> thunderman
cd thunderman
cargo build --release
```

The binary is `target/release/thunderman`.

Run tests:

```bash
cargo test
```

## Install

### User-local install (recommended)

```bash
install -Dm755 target/release/thunderman ~/.local/bin/thunderman
mkdir -p ~/.local/share/applications
sed "s|^Exec=.*|Exec=$HOME/.local/bin/thunderman|" \
  dist/thunderman.desktop > ~/.local/share/applications/thunderman.desktop
update-desktop-database ~/.local/share/applications 2>/dev/null || true
```

Launch **Thunderman** from the GNOME application grid. On first launch it will
enable the systemd user login service automatically.

### System-wide install

```bash
sudo install -Dm755 target/release/thunderman /usr/local/bin/thunderman
install -Dm644 dist/thunderman.desktop ~/.local/share/applications/thunderman.desktop
update-desktop-database ~/.local/share/applications 2>/dev/null || true
```

## Usage

- Open **Devices** to inspect attached Thunderbolt NVMe storage, GPUs, and
  Thunderbolt/USB4 peripherals.
- Click **Safely eject** on an NVMe card or **Safely disconnect GPU** on a GPU
  card, confirm the listed actions, and follow the result message.
- Use the top-bar indicator for quick access from anywhere on the desktop.
- Use **Settings** to toggle login startup, reveal internal devices, or lock
  the screen on lid close instead of suspending.
- Use **Logs & Diagnostics** to inspect commands run by the privileged helper.

## Files and interfaces

Read-only sources:

- `/sys/bus/thunderbolt/devices`
- `/sys/bus/pci/devices`
- `/sys/class/block`, `/sys/class/nvme`, `/sys/dev/block`
- `/proc/self/mountinfo`, `/proc/swaps`
- `/run/udev/data`
- `boltctl list`

Writes made through the privileged `pkexec` helper:

- `/sys/bus/pci/devices/<bdf>/remove`
- `/sys/bus/thunderbolt/devices/<name>/authorized`
- `/sys/class/drm/<card>/device/power_dpm_force_performance_level` (GPU
  performance level)
- `boltctl forget <uuid>`
- `/etc/systemd/logind.conf.d/99-lid.conf` (lid-close lock option, plus
  `systemctl reload systemd-logind`)

User files:

- Settings: `~/.config/thunderman/settings.json`
- Login startup unit: `~/.config/systemd/user/thunderman.service`
- XDG fallback: `~/.config/autostart/thunderman.desktop`
- Launcher: `~/.local/share/applications/thunderman.desktop`

## Security model

- The GUI runs as your user; read-only polling never prompts for a password.
- Each mutating operation (safe eject/disconnect, authorization changes, GPU
  performance level, forget, lid-close configuration) prompts once through
  `pkexec` and runs the same binary in `--helper` mode with a JSON request over
  stdin.
- The helper re-discovers block devices, mountpoints, holders, and process
  users from the kernel instead of trusting UI state.
- Safe eject/disconnect refuses internal or non-Thunderbolt PCI devices and
  aborts before removal if filesystems, swap, holders, open handles, display
  outputs, or GPU render users are still active.

## Troubleshooting

- **Internal NVMe/GPU not listed**: intended. Enable **Settings → Show internal
  devices** to reveal internal hardware; safe eject/disconnect remains disabled
  for it.
- **Top-bar indicator missing**: verify the AppIndicators extension is enabled:
  `gnome-extensions list --enabled | grep appindicator`.
- **App still running after closing the window**: intended; closing hides it to
  the top bar. Use **Quit Thunderman** in the indicator menu to exit.
- **Deauthorize disabled**: the host controller reports `deauthorization=0`.
  Use **Safely disconnect GPU** or **Safely eject** and unplug afterwards.
- **GPU disconnect disabled (Display attached)**: move/unplug the display cable
  from the eGPU first.
- **GPU still in use**: close games, browsers, or compute/render apps using the
  GPU's `renderD*`/`card*` node or `/dev/kfd`.
- **Eject fails (unmount/in use)**: close programs using the filesystem or
  block device and retry. Lazy/forced unmount is intentionally not used.
- **pkexec cancelled**: the operation aborts and the reason is shown in the
  status line; read-only polling continues.
- **Closing the lid still suspends**: enable **Settings → Power and lid → Lock
  screen instead of suspending on lid close**, or verify
  `/etc/systemd/logind.conf.d/99-lid.conf` exists and run
  `systemctl reload systemd-logind`. Drop-ins sorted after `99-lid.conf` can
  override it if they set the same keys.
- **Thunderbolt device not reappearing after suspend/resume**: reset the
  Thunderbolt controller with a reboot if the kernel reports a runtime-PM error
  for the NHI device.

## Development

Project layout:

```text
src/app.rs         Relm4/GTK4/libadwaita UI and worker coordination
src/sysfs.rs       Thunderbolt, PCIe, NVMe, block, DRM, and mount discovery
src/privileged.rs  pkexec helper protocol and safe eject/disconnect logic
src/tray.rs        StatusNotifierItem top-bar indicator and menu
src/settings.rs    User settings persistence
src/startup.rs     systemd user unit / XDG autostart management
src/lid.rs         Managed logind lid-switch drop-in and state detection
src/exec.rs        Command execution, timeouts, and logging
```

## License

MIT — see [LICENSE](LICENSE).
