# Changelog

All notable changes to Thunderman are documented in this file.

## [Unreleased]

### Changed

- Split documentation into a concise user-facing `README.md` and a detailed
  `TECHNICAL.md` reference.

## [0.2.1] - 2027-01-02

### Changed

- Added a visual polish pass: native pill-style status badges, icons on rows and
  action buttons, an accent overview tile, and toast feedback for copying or
  clearing Diagnostics data.
- Refreshed README screenshots using the default Adwaita dark theme and Yaru
  icon theme.

## [0.2.0] - 2027-01-02

### Added

- Safe Thunderbolt NVMe ejection with filesystem, swap, dm-crypt/LVM holder,
  open-handle, and cache-flush checks.
- Safe Thunderbolt GPU disconnect with display-output, render-node, `/dev/kfd`,
  and card-node checks.
- Per-GPU AMD DPM performance level selector.
- Thunderbolt domain inspection, device authorization/deauthorization, and
  stored-device forgetting.
- Top-bar indicator with quick eject/disconnect submenus and status icons.
- Diagnostics page with command log, errors-only filter, summary copying, and
  clean status formatting.
- Deep sleep eGPU hook for suspend, hibernate, hybrid sleep, and
  suspend-then-hibernate, including a hibernate-stage hook for
  suspend-then-hibernate and refusal-reason reporting in the UI.
- Custom application icon and Wayland app ID-matched desktop entry.
- `Makefile` targets for building, testing, user-local install, and
  system-wide install.

### Changed

- Reworked the UI with an `AdwAboutDialog`, toast/error feedback, empty states,
  section headings, condensed device cards, expandable technical details, and
  reorganized Settings/Diagnostics pages.
- Simplified sleep settings to a single **Disconnect eGPU before sleep** switch
  and removed the redundant lid-suspend inhibitor.
- Split the UI into dedicated `src/ui/` modules for Devices, Settings,
  Diagnostics, and shared widgets.
- Expanded README documentation with screenshots, install workflows, sleep-hook
  behavior, security model, and troubleshooting guidance.
