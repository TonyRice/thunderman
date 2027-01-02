use crate::app::{AppModel, Msg};
use crate::sysfs::Snapshot;
use ksni::blocking::{Handle, TrayMethods};
use ksni::menu::{MenuItem, StandardItem, SubMenu};
use ksni::{Category, Status, ToolTip};
use relm4::ComponentSender;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ConnectionState {
    #[default]
    Disconnected,
    Connected,
    Unauthorized,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TrayDevice {
    pub pci_bdf: String,
    pub label: String,
    pub enabled: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TrayStatus {
    pub state: ConnectionState,
    pub connected_names: Vec<String>,
    pub unauthorized_names: Vec<String>,
    pub nvme_count: usize,
    pub nvme_devices: Vec<TrayDevice>,
    pub gpu_devices: Vec<TrayDevice>,
}

impl TrayStatus {
    pub fn from_snapshot(snapshot: &Snapshot) -> Self {
        let mut connected_names = Vec::new();
        let mut unauthorized_names = Vec::new();
        for device in &snapshot.tb_devices {
            if !device.connected {
                continue;
            }
            if device.authorized == Some(false) {
                unauthorized_names.push(device.display_name());
            } else {
                connected_names.push(device.display_name());
            }
        }
        connected_names.sort();
        unauthorized_names.sort();

        let mut nvme_devices: Vec<TrayDevice> = snapshot
            .nvme
            .iter()
            .filter(|device| device.tb_attached)
            .map(|device| TrayDevice {
                pci_bdf: device.pci_bdf.clone(),
                label: device.display_name(),
                enabled: true,
            })
            .collect();
        nvme_devices.sort_by(|left, right| left.label.cmp(&right.label));

        let mut gpu_devices: Vec<TrayDevice> = snapshot
            .pcie_displays
            .iter()
            .filter(|device| device.tb_attached)
            .map(|device| {
                let connected_displays = device.connected_displays();
                let enabled = connected_displays.is_empty();
                let label = if enabled {
                    device.display_name()
                } else {
                    format!(
                        "{} (display attached: {})",
                        device.display_name(),
                        connected_displays.join(", ")
                    )
                };
                TrayDevice {
                    pci_bdf: device.pci_bdf.clone(),
                    label,
                    enabled,
                }
            })
            .collect();
        gpu_devices.sort_by(|left, right| left.label.cmp(&right.label));

        let nvme_count = nvme_devices.len();
        let state = if !connected_names.is_empty() || nvme_count > 0 || !gpu_devices.is_empty() {
            ConnectionState::Connected
        } else if !unauthorized_names.is_empty() {
            ConnectionState::Unauthorized
        } else {
            ConnectionState::Disconnected
        };
        Self {
            state,
            connected_names,
            unauthorized_names,
            nvme_count,
            nvme_devices,
            gpu_devices,
        }
    }

    pub fn icon_name(&self) -> &'static str {
        match self.state {
            ConnectionState::Connected => "thunderbolt-symbolic",
            ConnectionState::Unauthorized => "dialog-warning-symbolic",
            ConnectionState::Disconnected => "thunderbolt-acquiring-symbolic",
        }
    }

    pub fn description(&self) -> String {
        match self.state {
            ConnectionState::Connected => {
                let mut parts = Vec::new();
                if !self.connected_names.is_empty() {
                    parts.push(self.connected_names.join(", "));
                }
                if self.nvme_count > 0 {
                    parts.push(format!(
                        "{} Thunderbolt NVMe controller(s)",
                        self.nvme_count
                    ));
                }
                if !self.gpu_devices.is_empty() {
                    parts.push(format!(
                        "{} Thunderbolt GPU(s)",
                        self.gpu_devices.len()
                    ));
                }
                format!("Connected: {}", parts.join(" · "))
            }
            ConnectionState::Unauthorized => format!(
                "Connected but not authorized: {}",
                self.unauthorized_names.join(", ")
            ),
            ConnectionState::Disconnected => "No Thunderbolt device connected".to_owned(),
        }
    }

    pub fn menu_label(&self) -> String {
        match self.state {
            ConnectionState::Connected => {
                let mut parts = Vec::new();
                if !self.connected_names.is_empty() {
                    parts.push(self.connected_names.join(", "));
                }
                if self.nvme_count > 0 {
                    parts.push(format!("{} Thunderbolt NVMe", self.nvme_count));
                }
                if !self.gpu_devices.is_empty() {
                    parts.push(format!("{} Thunderbolt GPU", self.gpu_devices.len()));
                }
                format!("Connected: {}", parts.join(" · "))
            }
            ConnectionState::Unauthorized => "Connected: authorization needed".to_owned(),
            ConnectionState::Disconnected => "Disconnected (NO Thunderbolt)".to_owned(),
        }
    }
}

pub struct ThunderTray {
    sender: ComponentSender<AppModel>,
    pub status: TrayStatus,
}

impl ThunderTray {
    fn request_show(&self) {
        let token = ksni::current_xdg_activation_token();
        self.sender.input(Msg::ShowWindow(token));
    }
}

impl ksni::Tray for ThunderTray {
    fn id(&self) -> String {
        "thunderman".to_owned()
    }

    fn category(&self) -> Category {
        Category::Hardware
    }

    fn title(&self) -> String {
        "Thunderman".to_owned()
    }

    fn icon_name(&self) -> String {
        self.status.icon_name().to_owned()
    }

    fn status(&self) -> Status {
        Status::Active
    }

    fn icon_accessible_desc(&self) -> String {
        self.status.description()
    }

    fn x_ayatana_label(&self) -> String {
        String::new()
    }

    fn x_ayatana_label_guide(&self) -> String {
        String::new()
    }

    fn tool_tip(&self) -> ToolTip {
        ToolTip {
            icon_name: self.status.icon_name().to_owned(),
            title: "Thunderman".to_owned(),
            description: self.status.description(),
            ..Default::default()
        }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        self.request_show();
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let mut menu: Vec<MenuItem<Self>> = vec![
            StandardItem {
                label: self.status.menu_label(),
                enabled: false,
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
        ];

        if !self.status.nvme_devices.is_empty() {
            let submenu: Vec<MenuItem<Self>> = self
                .status
                .nvme_devices
                .iter()
                .map(|device| {
                    let bdf = device.pci_bdf.clone();
                    StandardItem {
                        label: format!("Safely eject {}", device.label),
                        enabled: device.enabled,
                        activate: Box::new(move |tray: &mut Self| {
                            tray.sender.input(Msg::EjectRequested(bdf.clone()))
                        }),
                        ..Default::default()
                    }
                    .into()
                })
                .collect();
            menu.push(
                SubMenu {
                    label: "Eject NVMe".to_owned(),
                    icon_name: "drive-harddisk-symbolic".to_owned(),
                    submenu,
                    ..Default::default()
                }
                .into(),
            );
        }

        if !self.status.gpu_devices.is_empty() {
            let submenu: Vec<MenuItem<Self>> = self
                .status
                .gpu_devices
                .iter()
                .map(|device| {
                    let bdf = device.pci_bdf.clone();
                    StandardItem {
                        label: format!("Safely disconnect {}", device.label),
                        enabled: device.enabled,
                        activate: Box::new(move |tray: &mut Self| {
                            tray.sender
                                .input(Msg::DisconnectGpuRequested(bdf.clone()))
                        }),
                        ..Default::default()
                    }
                    .into()
                })
                .collect();
            menu.push(
                SubMenu {
                    label: "Disconnect GPU".to_owned(),
                    icon_name: "video-display-symbolic".to_owned(),
                    submenu,
                    ..Default::default()
                }
                .into(),
            );
        }

        if !self.status.nvme_devices.is_empty() || !self.status.gpu_devices.is_empty() {
            menu.push(MenuItem::Separator);
        }

        menu.extend([
            StandardItem {
                label: "Show Thunderman".to_owned(),
                icon_name: "window-new-symbolic".to_owned(),
                activate: Box::new(|tray: &mut Self| tray.request_show()),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Hide to top bar".to_owned(),
                icon_name: "window-minimize-symbolic".to_owned(),
                activate: Box::new(|tray: &mut Self| tray.sender.input(Msg::HideToTray)),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Refresh".to_owned(),
                icon_name: "view-refresh-symbolic".to_owned(),
                activate: Box::new(|tray: &mut Self| tray.sender.input(Msg::Refresh)),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: "Quit Thunderman".to_owned(),
                icon_name: "application-exit-symbolic".to_owned(),
                activate: Box::new(|tray: &mut Self| tray.sender.input(Msg::Quit)),
                ..Default::default()
            }
            .into(),
        ]);
        menu
    }
}

pub fn spawn(sender: ComponentSender<AppModel>) -> Option<Handle<ThunderTray>> {
    let tray = ThunderTray {
        sender,
        status: TrayStatus::default(),
    };
    match tray.spawn() {
        Ok(handle) => Some(handle),
        Err(err) => {
            eprintln!("thunderman: could not start top-bar indicator: {err}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sysfs::{NvmeDevice, TbPeripheral};

    fn peripheral(connected: bool, authorized: Option<bool>) -> TbPeripheral {
        TbPeripheral {
            sysfs_name: connected.then(|| "0-1".to_owned()),
            connected,
            uuid: "13444c17-a017-105d-ffff-ffffffffffff".to_owned(),
            name: "246x".to_owned(),
            vendor: "ASMedia".to_owned(),
            authorized,
            ..Default::default()
        }
    }

    #[test]
    fn disconnected_status_shows_tb_off() {
        let snapshot = Snapshot::default();
        let status = TrayStatus::from_snapshot(&snapshot);
        assert_eq!(status.state, ConnectionState::Disconnected);
        assert_eq!(status.icon_name(), "thunderbolt-acquiring-symbolic");
        assert_eq!(
            status.description(),
            "No Thunderbolt device connected"
        );
    }

    #[test]
    fn connected_status_shows_device() {
        let snapshot = Snapshot {
            tb_devices: vec![peripheral(true, Some(true))],
            ..Default::default()
        };
        let status = TrayStatus::from_snapshot(&snapshot);
        assert_eq!(status.state, ConnectionState::Connected);
        assert_eq!(status.icon_name(), "thunderbolt-symbolic");
        assert!(status.description().contains("ASMedia 246x"));
        assert_eq!(status.menu_label(), "Connected: ASMedia 246x");
    }

    #[test]
    fn unauthorized_status_shows_exclamation() {
        let snapshot = Snapshot {
            tb_devices: vec![peripheral(true, Some(false))],
            ..Default::default()
        };
        let status = TrayStatus::from_snapshot(&snapshot);
        assert_eq!(status.state, ConnectionState::Unauthorized);
        assert_eq!(status.icon_name(), "dialog-warning-symbolic");
    }

    #[test]
    fn stored_disconnected_device_does_not_count_as_connected() {
        let snapshot = Snapshot {
            tb_devices: vec![peripheral(false, None)],
            ..Default::default()
        };
        let status = TrayStatus::from_snapshot(&snapshot);
        assert_eq!(status.state, ConnectionState::Disconnected);
    }

    #[test]
    fn tb_attached_nvme_counts_as_connected() {
        let snapshot = Snapshot {
            nvme: vec![NvmeDevice {
                tb_attached: true,
                ..Default::default()
            }],
            ..Default::default()
        };
        let status = TrayStatus::from_snapshot(&snapshot);
        assert_eq!(status.state, ConnectionState::Connected);
        assert_eq!(status.icon_name(), "thunderbolt-symbolic");
        assert_eq!(status.nvme_devices.len(), 1);
    }

    #[test]
    fn tb_attached_gpu_counts_as_connected_without_bolt_entry() {
        use crate::sysfs::PcieDisplayDevice;
        let snapshot = Snapshot {
            pcie_displays: vec![PcieDisplayDevice {
                pci_bdf: "0000:22:00.0".to_owned(),
                model: "External GPU".to_owned(),
                tb_attached: true,
                ..Default::default()
            }],
            ..Default::default()
        };
        let status = TrayStatus::from_snapshot(&snapshot);
        assert_eq!(status.state, ConnectionState::Connected);
        assert_eq!(status.icon_name(), "thunderbolt-symbolic");
        assert!(status.description().contains("Thunderbolt GPU"));
        assert_eq!(status.menu_label(), "Connected: 1 Thunderbolt GPU");
    }

    #[test]
    fn tray_eject_list_excludes_internal_devices() {
        use crate::sysfs::PcieDisplayDevice;
        let snapshot = Snapshot {
            nvme: vec![
                NvmeDevice {
                    controller: "nvme0".to_owned(),
                    pci_bdf: "0000:04:00.0".to_owned(),
                    model: "Internal SSD".to_owned(),
                    tb_attached: false,
                    ..Default::default()
                },
                NvmeDevice {
                    controller: "nvme1".to_owned(),
                    pci_bdf: "0000:22:00.0".to_owned(),
                    model: "External SSD".to_owned(),
                    tb_attached: true,
                    ..Default::default()
                },
            ],
            pcie_displays: vec![
                PcieDisplayDevice {
                    pci_bdf: "0000:00:02.0".to_owned(),
                    model: "Integrated GPU".to_owned(),
                    tb_attached: false,
                    ..Default::default()
                },
                PcieDisplayDevice {
                    pci_bdf: "0000:22:00.0".to_owned(),
                    model: "External GPU".to_owned(),
                    tb_attached: true,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let status = TrayStatus::from_snapshot(&snapshot);
        assert_eq!(status.nvme_devices.len(), 1);
        assert_eq!(status.nvme_devices[0].pci_bdf, "0000:22:00.0");
        assert_eq!(status.nvme_devices[0].label, "External SSD");
        assert_eq!(status.gpu_devices.len(), 1);
        assert_eq!(status.gpu_devices[0].pci_bdf, "0000:22:00.0");
        assert!(status.gpu_devices[0].enabled);
    }
}
