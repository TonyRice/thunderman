use crate::exec::{result_output, run_spec, CmdResult, CmdSpec};
use crate::inhibit::{self, LidSwitchInhibitor};
use crate::privileged::{self, HelperRequest, HelperResponse};
use crate::settings::{self, Settings};
use crate::sleep_hook;
use crate::startup;
use crate::sysfs::{self, NvmeDevice, PcieDisplayDevice, Snapshot, TbPeripheral};
use crate::tray::{self, ThunderTray, TrayStatus};

use relm4::adw;
use relm4::adw::prelude::*;
use relm4::gtk;
use relm4::prelude::*;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::mpsc::{self, Sender as MpscSender};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug)]
struct LogItem {
    time: String,
    command: String,
    ok: bool,
    status: String,
    detail: String,
    duration_ms: u128,
}

impl LogItem {
    fn from_result(result: CmdResult) -> Self {
        let ok = result.ok();
        let status = if result.timed_out {
            "timed out".to_owned()
        } else if let Some(code) = result.status {
            format!("exit {code}")
        } else if let Some(error) = &result.error {
            error.clone()
        } else {
            "no status".to_owned()
        };
        let detail = result_output(&result);
        Self {
            time: utc_time(),
            command: result.command,
            ok,
            status,
            detail,
            duration_ms: result.duration_ms,
        }
    }
}

const GPU_PERFORMANCE_LEVELS: [(&str, &str); 8] = [
    ("auto", "Auto"),
    ("high", "High"),
    ("low", "Low"),
    ("manual", "Manual"),
    ("profile_standard", "Profile: Standard"),
    ("profile_min_sclk", "Profile: Min SCLK"),
    ("profile_min_mclk", "Profile: Min MCLK"),
    ("profile_peak", "Profile: Peak"),
];

enum Action {
    Refresh { log: bool },
    EjectNvme { pci_bdf: String },
    EjectGpu { pci_bdf: String },
    SetGpuPerformance { pci_bdf: String, level: String },
    SetTbAuthorized { sysfs_name: String, authorized: bool },
    ForgetTb { uuid: String },
    SetSleepHook { enabled: bool },
}

#[derive(Debug)]
pub enum Event {
    Snapshot {
        snapshot: Snapshot,
        logs: Vec<CmdResult>,
        manual: bool,
    },
    ActionDone {
        ok: bool,
        message: String,
        logs: Vec<CmdResult>,
        snapshot: Snapshot,
    },
}

#[derive(Debug)]
pub enum Msg {
    Worker(Event),
    Tick,
    Refresh,
    EjectRequested(String),
    EjectConfirmed(String),
    DisconnectGpuRequested(String),
    DisconnectGpuConfirmed(String),
    GpuPerformanceRequested { pci_bdf: String, level: String },
    AuthorizeTb(String),
    DeauthorizeRequested(String),
    DeauthorizeConfirmed(String),
    ForgetRequested { uuid: String, name: String },
    ForgetConfirmed { uuid: String },
    ClearLogs,
    AutostartToggled(bool),
    ShowInternalToggled(bool),
    PauseLidSuspendToggled(bool),
    SleepHookToggled(bool),
    ShowWindow(Option<String>),
    HideToTray,
    Quit,
}

pub struct AppWidgets {
    nvme_box: gtk::Box,
    nvme_sig: RefCell<String>,
    domain_box: gtk::Box,
    domain_sig: RefCell<String>,
    pcie_box: gtk::Box,
    pcie_sig: RefCell<String>,
    tb_box: gtk::Box,
    tb_sig: RefCell<String>,
    empty_box: gtk::Box,
    autostart_switch: adw::SwitchRow,
    show_internal_switch: adw::SwitchRow,
    pause_lid_switch: adw::SwitchRow,
    auto_disconnect_switch: adw::SwitchRow,
    syncing: Rc<Cell<bool>>,
    status_label: gtk::Label,
    refresh_button: gtk::Button,
    busy_spinner: gtk::Spinner,
    busy_label: gtk::Label,
    diag_storage_row: adw::ActionRow,
    diag_tb_row: adw::ActionRow,
    diag_tools_row: adw::ActionRow,
    log_view: gtk::TextView,
    log_buffer: gtk::TextBuffer,
}

pub struct AppModel {
    window: adw::ApplicationWindow,
    snapshot: Snapshot,
    busy: bool,
    busy_label: String,
    status: Option<(String, bool)>,
    logs: Vec<LogItem>,
    last_refresh: Instant,
    refresh_pending: bool,
    tray_handle: Option<ksni::blocking::Handle<ThunderTray>>,
    tray_sig: String,
    settings: Settings,
    action_tx: MpscSender<Action>,
    lid_inhibitor: LidSwitchInhibitor,
    lid_inhibit_error: Option<String>,
}

impl AppModel {
    fn request_refresh(&mut self, log: bool) {
        if self.refresh_pending {
            return;
        }
        self.refresh_pending = true;
        self.last_refresh = Instant::now();
        if self.action_tx.send(Action::Refresh { log }).is_err() {
            self.refresh_pending = false;
        }
    }

    fn dispatch(&mut self, action: Action, label: impl Into<String>) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.busy_label = label.into();
        self.status = None;
        if let Err(err) = self.action_tx.send(action) {
            self.busy = false;
            self.busy_label.clear();
            self.status = Some((format!("Worker unavailable: {err}"), true));
        }
    }

    fn set_status(&mut self, message: impl Into<String>, error: bool) {
        self.status = Some((message.into(), error));
    }

    fn sync_lid_inhibitor(&mut self) {
        let tb_gpu_attached = self
            .snapshot
            .pcie_displays
            .iter()
            .any(|device| device.tb_attached);
        let should_hold = inhibit::should_inhibit(
            self.settings.pause_lid_suspend_with_egpu,
            tb_gpu_attached,
        );
        let previous_error = self.lid_inhibit_error.take();
        match self.lid_inhibitor.sync(should_hold) {
            Ok(()) => {
                if previous_error.is_some() {
                    self.set_status(
                        if should_hold {
                            "Lid-switch inhibitor is active for the attached Thunderbolt eGPU."
                        } else {
                            "Lid-switch inhibitor released."
                        },
                        false,
                    );
                }
            }
            Err(err) => {
                if previous_error.as_deref() != Some(err.as_str()) {
                    self.set_status(
                        format!("Could not pause lid-close suspend for eGPU: {err}"),
                        true,
                    );
                }
                self.lid_inhibit_error = Some(err);
            }
        }
    }

    fn present_window(&self) {
        if !self.window.is_visible() {
            self.window.set_visible(true);
        }
        self.window.present();
    }

    fn append_logs(&mut self, results: Vec<CmdResult>) {
        self.logs
            .extend(results.into_iter().map(LogItem::from_result));
        if self.logs.len() > 3000 {
            let drop_count = self.logs.len() - 3000;
            self.logs.drain(0..drop_count);
        }
    }

    fn update_tray(&mut self) {
        let status = TrayStatus::from_snapshot(&self.snapshot);
        let signature = format!("{status:?}");
        if signature == self.tray_sig {
            return;
        }
        self.tray_sig = signature;
        if let Some(handle) = &self.tray_handle {
            let _ = handle.update(move |tray| {
                tray.status = status;
            });
        }
    }

    fn log_text(&self) -> String {
        let mut text = String::new();
        for item in &self.logs {
            let state = if item.ok { "ok" } else { "FAILED" };
            text.push_str(&format!(
                "[{}] $ {}  [{}; {}; {} ms]\n",
                item.time, item.command, state, item.status, item.duration_ms
            ));
            if !item.detail.is_empty() {
                for line in item.detail.lines() {
                    text.push_str("  ");
                    text.push_str(line);
                    text.push('\n');
                }
            }
            text.push('\n');
        }
        if text.is_empty() {
            text.push_str("No commands logged yet.\n");
        }
        text
    }

    fn handle_event(&mut self, event: Event, _sender: &ComponentSender<Self>) {
        match event {
            Event::Snapshot {
                snapshot,
                logs,
                manual,
            } => {
                self.refresh_pending = false;
                self.last_refresh = Instant::now();
                self.snapshot = snapshot;
                self.append_logs(logs);
                self.update_tray();
                if manual {
                    let tb_nvme = self
                        .snapshot
                        .nvme
                        .iter()
                        .filter(|device| device.tb_attached)
                        .count();
                    let tb_gpu = self
                        .snapshot
                        .pcie_displays
                        .iter()
                        .filter(|device| device.tb_attached)
                        .count();
                    self.set_status(
                        format!(
                            "Refreshed: {} Thunderbolt device(s), {} Thunderbolt NVMe, {} Thunderbolt GPU(s).",
                            self.snapshot.tb_devices.len(),
                            tb_nvme,
                            tb_gpu
                        ),
                        false,
                    );
                }
                self.sync_lid_inhibitor();
            }
            Event::ActionDone {
                ok,
                message,
                logs,
                snapshot,
            } => {
                self.busy = false;
                self.busy_label.clear();
                self.refresh_pending = false;
                self.last_refresh = Instant::now();
                self.append_logs(logs);
                self.snapshot = snapshot;
                self.update_tray();
                self.set_status(message, !ok);
                self.sync_lid_inhibitor();
            }
        }
    }

    fn confirm_eject(&self, device: &NvmeDevice, sender: &ComponentSender<AppModel>) {
        let model = nvme_display_name(device);
        let mut details = Vec::new();
        if device.mounts.is_empty() {
            details.push("No filesystems are currently mounted on this controller.".to_owned());
        } else {
            details.push("The following filesystems will be unmounted:".to_owned());
            for mountpoint in &device.mounts {
                details.push(format!("  - {mountpoint}"));
            }
        }
        if !device.swaps.is_empty() {
            details.push(format!(
                "Swap will be disabled on: {}.",
                device
                    .swaps
                    .iter()
                    .map(|name| format!("/dev/{name}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        if !device.holders.is_empty() {
            details.push(format!(
                "Device-mapper holders will be closed: {}.",
                device.holders.join(", ")
            ));
        }
        details.push(String::new());
        details.push(format!(
            "Thunderman will then run sync, flush caches, and write 1 to /sys/bus/pci/devices/{}/remove.",
            device.pci_bdf
        ));
        details.push(
            "Save your work first. If a filesystem is busy or a block device is in use, ejection stops before anything is removed."
                .to_owned(),
        );

        let dialog = adw::AlertDialog::builder()
            .heading(format!("Safely eject {model}?"))
            .body_use_markup(false)
            .body(details.join("\n"))
            .build();
        dialog.add_response("cancel", "Cancel");
        dialog.add_response("eject", "Safely eject");
        dialog.set_response_appearance("eject", adw::ResponseAppearance::Suggested);
        let sender = sender.clone();
        let bdf = device.pci_bdf.clone();
        dialog.choose(
            Some(&self.window),
            None::<&gtk::gio::Cancellable>,
            move |response| {
                if response == "eject" {
                    sender.input(Msg::EjectConfirmed(bdf.clone()));
                }
            },
        );
    }

    fn confirm_disconnect_gpu(
        &self,
        device: &PcieDisplayDevice,
        sender: &ComponentSender<AppModel>,
    ) {
        let model = device.display_name();
        let mut details = Vec::new();
        details.push(
            "No display outputs are connected to this GPU. Thunderman will check that no process is using its render nodes, then remove these PCI functions from the bus:"
                .to_owned(),
        );
        for function in &device.functions {
            details.push(format!(
                "  - {} {} ({})",
                function.bdf,
                function.kind,
                if function.driver.is_empty() {
                    "unbound"
                } else {
                    &function.driver
                }
            ));
        }
        details.push(String::new());
        details.push(format!(
            "Thunderbolt path: root port {} · {}",
            device.tb_root_port.as_deref().unwrap_or("unknown"),
            device.tb_domain.as_deref().unwrap_or("unknown domain")
        ));
        details.push(
            "The Thunderbolt controller remains authorized, so you can unplug the enclosure after this completes. Save your work and close games/rendering apps first."
                .to_owned(),
        );

        let dialog = adw::AlertDialog::builder()
            .heading(format!("Safely disconnect {model}?"))
            .body_use_markup(false)
            .body(details.join("\n"))
            .build();
        dialog.add_response("cancel", "Cancel");
        dialog.add_response("disconnect", "Safely disconnect");
        dialog.set_response_appearance("disconnect", adw::ResponseAppearance::Destructive);
        let sender = sender.clone();
        let bdf = device.pci_bdf.clone();
        dialog.choose(
            Some(&self.window),
            None::<&gtk::gio::Cancellable>,
            move |response| {
                if response == "disconnect" {
                    sender.input(Msg::DisconnectGpuConfirmed(bdf.clone()));
                }
            },
        );
    }

    fn confirm_deauthorize(
        &self,
        sysfs_name: &str,
        display: &str,
        sender: &ComponentSender<AppModel>,
    ) {
        let dialog = adw::AlertDialog::builder()
            .heading(format!("Deauthorize {display}?"))
            .body_use_markup(false)
            .body(
                "Deauthorizing tears down the Thunderbolt PCIe tunnel, like a PCIe hot-remove.\n\nAny NVMe storage behind this device will be safely unmounted, flushed, and removed first. Other tunnels (USB and DisplayPort) on this device will disconnect.",
            )
            .build();
        dialog.add_response("cancel", "Cancel");
        dialog.add_response("deauthorize", "Deauthorize");
        dialog.set_response_appearance("deauthorize", adw::ResponseAppearance::Destructive);
        let sender = sender.clone();
        let name = sysfs_name.to_owned();
        dialog.choose(
            Some(&self.window),
            None::<&gtk::gio::Cancellable>,
            move |response| {
                if response == "deauthorize" {
                    sender.input(Msg::DeauthorizeConfirmed(name.clone()));
                }
            },
        );
    }

    fn confirm_forget(&self, uuid: &str, display: &str, sender: &ComponentSender<AppModel>) {
        let dialog = adw::AlertDialog::builder()
            .heading(format!("Forget {display}?"))
            .body_use_markup(false)
            .body(format!(
                "Remove the stored Thunderbolt authorization for {display} ({uuid})?\n\nThe device will need to be authorized again the next time it is connected."
            ))
            .build();
        dialog.add_response("cancel", "Cancel");
        dialog.add_response("forget", "Forget");
        dialog.set_response_appearance("forget", adw::ResponseAppearance::Destructive);
        let sender = sender.clone();
        let uuid = uuid.to_owned();
        dialog.choose(
            Some(&self.window),
            None::<&gtk::gio::Cancellable>,
            move |response| {
                if response == "forget" {
                    sender.input(Msg::ForgetConfirmed { uuid: uuid.clone() });
                }
            },
        );
    }
}

impl SimpleComponent for AppModel {
    type Init = bool;
    type Input = Msg;
    type Output = ();
    type Widgets = AppWidgets;
    type Root = adw::ApplicationWindow;

    fn init_root() -> Self::Root {
        gtk::Window::set_default_icon_name("com.local.thunderman");
        adw::ApplicationWindow::builder()
            .title("Thunderman")
            .default_width(900)
            .default_height(820)
            .build()
    }

    fn init(
        start_hidden: Self::Init,
        root: Self::Root,
        sender: ComponentSender<Self>,
    ) -> ComponentParts<Self> {
        let syncing = Rc::new(Cell::new(false));
        let mut settings = settings::load();
        let mut startup_notice: Option<(String, bool)> = None;
        if !settings.login_startup_initialized {
            let result = startup::set_enabled(true);
            settings.login_startup_initialized = true;
            let save_result = settings::save(&settings);
            match (result, save_result) {
                (Ok(()), Ok(())) => {
                    startup_notice = Some((
                        "Login startup enabled by default (systemd user service). Change it in Settings."
                            .to_owned(),
                        false,
                    ));
                }
                (Err(err), _) => {
                    startup_notice = Some((
                        format!("Could not enable login startup by default: {err}"),
                        true,
                    ));
                }
                (Ok(()), Err(err)) => {
                    startup_notice = Some((
                        format!("Login startup enabled, but saving settings failed: {err}"),
                        true,
                    ));
                }
            }
        }
        let (devices_page, nvme_box, pcie_box, tb_box, domain_box, empty_box) =
            build_devices_page();
        let (
            settings_page,
            autostart_switch,
            show_internal_switch,
            pause_lid_switch,
            auto_disconnect_switch,
        ) = build_settings_page(&sender, &syncing);
        let (diagnostics_page, diag) = build_diagnostics_page(&sender);

        let stack = adw::ViewStack::new();
        stack.set_vexpand(true);
        stack.add_titled_with_icon(
            &devices_page,
            Some("devices"),
            "Devices",
            "drive-harddisk-symbolic",
        );
        stack.add_titled_with_icon(
            &settings_page,
            Some("settings"),
            "Settings",
            "preferences-system-symbolic",
        );
        stack.add_titled_with_icon(
            &diagnostics_page,
            Some("diagnostics"),
            "Logs & Diagnostics",
            "utilities-terminal-symbolic",
        );

        let view_switcher = adw::ViewSwitcher::new();
        view_switcher.set_stack(Some(&stack));

        let header = adw::HeaderBar::new();
        header.set_title_widget(Some(&view_switcher));

        let hide_button = gtk::Button::builder()
            .icon_name("window-minimize-symbolic")
            .tooltip_text("Minimize to top bar")
            .build();
        header.pack_start(&hide_button);
        let refresh_button = gtk::Button::builder()
            .icon_name("view-refresh-symbolic")
            .tooltip_text("Refresh devices (read-only)")
            .build();
        let busy_spinner = gtk::Spinner::new();
        busy_spinner.set_visible(false);
        let busy_label = gtk::Label::new(None);
        busy_label.add_css_class("caption");
        busy_label.add_css_class("dim-label");
        busy_label.set_visible(false);
        let header_end = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        header_end.append(&busy_label);
        header_end.append(&busy_spinner);
        header_end.append(&refresh_button);
        header.pack_end(&header_end);

        let status_label = gtk::Label::new(None);
        status_label.set_wrap(true);
        status_label.set_xalign(0.0);
        status_label.set_visible(false);
        status_label.set_margin_start(18);
        status_label.set_margin_end(18);
        status_label.set_margin_top(6);
        status_label.set_margin_bottom(6);

        let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        content.append(&status_label);
        content.append(&stack);

        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&header);
        toolbar.set_content(Some(&content));
        root.set_content(Some(&toolbar));

        {
            let sender = sender.clone();
            refresh_button.connect_clicked(move |_| sender.input(Msg::Refresh));
        }
        {
            let sender = sender.clone();
            hide_button.connect_clicked(move |_| sender.input(Msg::HideToTray));
        }
        let tray_handle = tray::spawn(sender.clone());
        let has_tray = tray_handle.is_some();
        hide_button.set_sensitive(has_tray);
        root.connect_close_request(move |window| {
            if has_tray {
                window.set_visible(false);
                gtk::glib::Propagation::Stop
            } else {
                gtk::glib::Propagation::Proceed
            }
        });

        let (action_tx, action_rx) = mpsc::channel::<Action>();
        let (event_tx, event_rx) = mpsc::channel::<Event>();
        {
            std::thread::Builder::new()
                .name("thunderman-worker".to_owned())
                .spawn(move || worker_loop(action_rx, event_tx))
                .expect("starting thunderman worker");
        }
        {
            let bridge_sender = sender.clone();
            std::thread::Builder::new()
                .name("thunderman-events".to_owned())
                .spawn(move || {
                    while let Ok(event) = event_rx.recv() {
                        bridge_sender.input(Msg::Worker(event));
                    }
                })
                .expect("starting thunderman event bridge");
        }
        {
            let tick_sender = sender.clone();
            std::thread::Builder::new()
                .name("thunderman-ticker".to_owned())
                .spawn(move || loop {
                    std::thread::sleep(Duration::from_secs(1));
                    tick_sender.input(Msg::Tick);
                })
                .expect("starting thunderman ticker");
        }

        let mut model = Self {
            window: root.clone(),
            snapshot: Snapshot::default(),
            busy: false,
            busy_label: String::new(),
            status: None,
            logs: Vec::new(),
            last_refresh: Instant::now(),
            refresh_pending: false,
            tray_handle,
            tray_sig: String::new(),
            settings,
            action_tx,
            lid_inhibitor: LidSwitchInhibitor::new(),
            lid_inhibit_error: None,
        };
        if let Some((message, error)) = startup_notice {
            model.status = Some((message, error));
        }
        model.request_refresh(false);
        if start_hidden && !has_tray {
            sender.input(Msg::ShowWindow(None));
        }

        let widgets = AppWidgets {
            nvme_box,
            nvme_sig: RefCell::new(String::new()),
            domain_box,
            domain_sig: RefCell::new(String::new()),
            pcie_box,
            pcie_sig: RefCell::new(String::new()),
            tb_box,
            tb_sig: RefCell::new(String::new()),
            empty_box,
            autostart_switch,
            show_internal_switch,
            pause_lid_switch,
            auto_disconnect_switch,
            syncing,
            status_label,
            refresh_button,
            busy_spinner,
            busy_label,
            diag_storage_row: diag.storage_row,
            diag_tb_row: diag.tb_row,
            diag_tools_row: diag.tools_row,
            log_view: diag.log_view,
            log_buffer: diag.log_buffer,
        };

        ComponentParts { model, widgets }
    }

    fn update(&mut self, msg: Self::Input, sender: ComponentSender<Self>) {
        match msg {
            Msg::Worker(event) => self.handle_event(event, &sender),
            Msg::Tick => {
                if !self.busy
                    && !self.refresh_pending
                    && self.last_refresh.elapsed() >= Duration::from_secs(3)
                {
                    self.request_refresh(false);
                }
            }
            Msg::Refresh => {
                if !self.busy && !self.refresh_pending {
                    self.request_refresh(true);
                }
            }
            Msg::EjectRequested(pci_bdf) => {
                if self.busy {
                    return;
                }
                if let Some(device) = self
                    .snapshot
                    .nvme
                    .iter()
                    .find(|device| device.pci_bdf == pci_bdf)
                    .cloned()
                {
                    self.present_window();
                    self.confirm_eject(&device, &sender);
                }
            }
            Msg::EjectConfirmed(pci_bdf) => {
                let label = self
                    .snapshot
                    .nvme
                    .iter()
                    .find(|device| device.pci_bdf == pci_bdf)
                    .map(|device| format!("Safely ejecting {}…", nvme_display_name(device)))
                    .unwrap_or_else(|| "Safely ejecting NVMe…".to_owned());
                self.dispatch(Action::EjectNvme { pci_bdf }, label);
            }
            Msg::DisconnectGpuRequested(pci_bdf) => {
                if self.busy {
                    return;
                }
                if let Some(device) = self
                    .snapshot
                    .pcie_displays
                    .iter()
                    .find(|device| device.pci_bdf == pci_bdf)
                    .cloned()
                {
                    if device.tb_attached && !device.has_connected_display() {
                        self.present_window();
                        self.confirm_disconnect_gpu(&device, &sender);
                    }
                }
            }
            Msg::DisconnectGpuConfirmed(pci_bdf) => {
                let label = self
                    .snapshot
                    .pcie_displays
                    .iter()
                    .find(|device| device.pci_bdf == pci_bdf)
                    .map(|device| {
                        format!("Safely disconnecting {}…", device.display_name())
                    })
                    .unwrap_or_else(|| "Safely disconnecting GPU…".to_owned());
                self.dispatch(Action::EjectGpu { pci_bdf }, label);
            }
            Msg::GpuPerformanceRequested { pci_bdf, level } => {
                let human = GPU_PERFORMANCE_LEVELS
                    .iter()
                    .find(|(value, _)| *value == level)
                    .map(|(_, label)| (*label).to_owned())
                    .unwrap_or_else(|| level.clone());
                let model = self
                    .snapshot
                    .pcie_displays
                    .iter()
                    .find(|device| device.pci_bdf == pci_bdf)
                    .map(PcieDisplayDevice::display_name)
                    .unwrap_or_else(|| pci_bdf.clone());
                self.dispatch(
                    Action::SetGpuPerformance { pci_bdf, level },
                    format!("Setting {model} performance to {human}…"),
                );
            }
            Msg::AuthorizeTb(sysfs_name) => {
                let label = format!("Authorizing Thunderbolt device {sysfs_name}…");
                self.dispatch(
                    Action::SetTbAuthorized {
                        sysfs_name,
                        authorized: true,
                    },
                    label,
                );
            }
            Msg::DeauthorizeRequested(sysfs_name) => {
                if self.busy {
                    return;
                }
                let Some(device) = self
                    .snapshot
                    .tb_devices
                    .iter()
                    .find(|device| device.sysfs_name.as_deref() == Some(sysfs_name.as_str()))
                    .cloned()
                else {
                    return;
                };
                if device.deauthorization_supported {
                    let display = tb_display_name(&device);
                    self.confirm_deauthorize(&sysfs_name, &display, &sender);
                }
            }
            Msg::DeauthorizeConfirmed(sysfs_name) => {
                let label = format!("Deauthorizing Thunderbolt device {sysfs_name}…");
                self.dispatch(
                    Action::SetTbAuthorized {
                        sysfs_name,
                        authorized: false,
                    },
                    label,
                );
            }
            Msg::ForgetRequested { uuid, name } => {
                if !self.busy {
                    self.confirm_forget(&uuid, &name, &sender);
                }
            }
            Msg::ForgetConfirmed { uuid } => {
                self.dispatch(
                    Action::ForgetTb {
                        uuid: uuid.clone(),
                    },
                    "Removing stored Thunderbolt device…",
                );
            }
            Msg::ClearLogs => {
                self.logs.clear();
            }
            Msg::AutostartToggled(enabled) => match startup::set_enabled(enabled) {
                Ok(()) => {
                    self.settings.login_startup_initialized = true;
                    let _ = settings::save(&self.settings);
                    self.set_status(
                        if enabled {
                            format!(
                                "Start at login enabled via {}. Manage with: systemctl --user status thunderman.service",
                                startup::backend_label()
                            )
                        } else {
                            "Start at login disabled. The systemd unit stays installed; re-enable with the switch or systemctl --user enable thunderman.service.".to_owned()
                        },
                        false,
                    );
                }
                Err(err) => {
                    self.set_status(format!("Could not update login startup: {err}"), true);
                }
            },
            Msg::ShowInternalToggled(enabled) => {
                let previous = self.settings.show_internal_devices;
                self.settings.show_internal_devices = enabled;
                match settings::save(&self.settings) {
                    Ok(()) => {
                        self.set_status(
                            if enabled {
                                "Internal NVMe drives and display controllers are now shown on the Devices page."
                            } else {
                                "Internal NVMe drives and display controllers are hidden."
                            },
                            false,
                        );
                    }
                    Err(err) => {
                        self.settings.show_internal_devices = previous;
                        self.set_status(format!("Could not save settings: {err}"), true);
                    }
                }
            }
            Msg::PauseLidSuspendToggled(enabled) => {
                let previous = self.settings.pause_lid_suspend_with_egpu;
                self.settings.pause_lid_suspend_with_egpu = enabled;
                match settings::save(&self.settings) {
                    Ok(()) => {
                        self.sync_lid_inhibitor();
                        if self.lid_inhibit_error.is_none() {
                            self.set_status(
                                if enabled {
                                    "Lid suspend pause enabled: it will apply automatically only while a Thunderbolt eGPU is attached."
                                } else {
                                    "Lid suspend pause disabled: lid close uses the system default."
                                },
                                false,
                            );
                        }
                    }
                    Err(err) => {
                        self.settings.pause_lid_suspend_with_egpu = previous;
                        self.set_status(format!("Could not save settings: {err}"), true);
                    }
                }
            }
            Msg::SleepHookToggled(enabled) => {
                self.dispatch(
                    Action::SetSleepHook { enabled },
                    if enabled {
                        "Installing automatic eGPU suspend disconnect hook (pkexec)…"
                    } else {
                        "Removing automatic eGPU suspend disconnect hook (pkexec)…"
                    },
                );
            }
            Msg::ShowWindow(token) => {
                if let Some(token) = token.as_deref() {
                    self.window.set_startup_id(token);
                }
                self.present_window();
            }
            Msg::HideToTray => {
                if self.tray_handle.is_some() {
                    self.window.set_visible(false);
                } else {
                    self.window.minimize();
                }
            }
            Msg::Quit => {
                if let Some(handle) = self.tray_handle.take() {
                    handle.shutdown().wait();
                }
                if let Some(app) = self.window.application() {
                    app.quit();
                }
            }
        }
    }

    fn update_view(&self, widgets: &mut Self::Widgets, sender: ComponentSender<Self>) {
        widgets.syncing.set(true);
        let autostart_enabled = startup::is_enabled();
        if widgets.autostart_switch.is_active() != autostart_enabled {
            widgets.autostart_switch.set_active(autostart_enabled);
        }
        if widgets.show_internal_switch.is_active() != self.settings.show_internal_devices {
            widgets
                .show_internal_switch
                .set_active(self.settings.show_internal_devices);
        }
        if widgets.pause_lid_switch.is_active() != self.settings.pause_lid_suspend_with_egpu {
            widgets
                .pause_lid_switch
                .set_active(self.settings.pause_lid_suspend_with_egpu);
        }
        let tb_gpu_attached = self
            .snapshot
            .pcie_displays
            .iter()
            .any(|device| device.tb_attached);
        let lid_subtitle = if !self.settings.pause_lid_suspend_with_egpu {
            "Disabled: lid close uses the system default even with an eGPU attached."
        } else if tb_gpu_attached && self.lid_inhibitor.is_held() {
            "Active: lid-close suspend is inhibited while this Thunderbolt eGPU is attached."
        } else if tb_gpu_attached {
            "Inhibitor unavailable — check the status message for details."
        } else {
            "Armed: normal lid-close behavior applies until a Thunderbolt eGPU is attached."
        };
        widgets.pause_lid_switch.set_subtitle(lid_subtitle);
        let auto_disconnect_installed = sleep_hook::is_installed();
        if widgets.auto_disconnect_switch.is_active() != auto_disconnect_installed {
            widgets
                .auto_disconnect_switch
                .set_active(auto_disconnect_installed);
        }
        widgets
            .auto_disconnect_switch
            .set_subtitle(if auto_disconnect_installed {
                "Installed: the eGPU is safely disconnected before suspend and re-enumerated by Thunderbolt on resume. Suspend is refused if it cannot be disconnected safely."
            } else {
                "Off: installs a root-owned systemd suspend hook via pkexec so deep sleep works with the eGPU connected."
            });
        widgets.auto_disconnect_switch.set_sensitive(!self.busy);
        widgets.syncing.set(false);
        widgets.refresh_button.set_sensitive(!self.busy);
        widgets.busy_spinner.set_visible(self.busy);
        widgets.busy_spinner.set_spinning(self.busy);
        widgets.busy_label.set_visible(self.busy);
        widgets.busy_label.set_text(&self.busy_label);

        if let Some((message, error)) = &self.status {
            widgets.status_label.set_text(message);
            widgets.status_label.set_visible(true);
            widgets.status_label.set_css_classes(if *error {
                &["caption", "error"]
            } else {
                &["caption", "success"]
            });
        } else {
            widgets.status_label.set_visible(false);
        }

        let nvme_summary = self
            .snapshot
            .nvme
            .iter()
            .map(|device| {
                format!(
                    "{} @ {} ({})",
                    device.controller,
                    device.pci_bdf,
                    if device.tb_attached {
                        "Thunderbolt"
                    } else {
                        "Internal"
                    }
                )
            })
            .collect::<Vec<_>>();
        widgets.diag_storage_row.set_subtitle(&if nvme_summary.is_empty() {
            "No NVMe controllers detected".to_owned()
        } else {
            nvme_summary.join(" · ")
        });
        let tb_summary = self
            .snapshot
            .domains
            .iter()
            .map(|domain| {
                format!(
                    "{} · NHI {} · security {} · IOMMU {} · deauth {} · root port{} {}",
                    domain.name,
                    if domain.nhi_bdf.is_empty() {
                        "?"
                    } else {
                        &domain.nhi_bdf
                    },
                    if domain.security.is_empty() {
                        "?"
                    } else {
                        &domain.security
                    },
                    if domain.iommu_dma_protection {
                        "on"
                    } else {
                        "off"
                    },
                    if domain.deauthorization {
                        "supported"
                    } else {
                        "unsupported"
                    },
                    if domain.root_ports.len() == 1 { "" } else { "s" },
                    if domain.root_ports.is_empty() {
                        "—".to_owned()
                    } else {
                        domain.root_ports.join(", ")
                    }
                )
            })
            .collect::<Vec<_>>();
        widgets.diag_tb_row.set_subtitle(&format!(
            "{} · {} Thunderbolt device(s)",
            if tb_summary.is_empty() {
                "No Thunderbolt domains".to_owned()
            } else {
                tb_summary.join(" · ")
            },
            self.snapshot.tb_devices.len()
        ));
        let visible_nvme: Vec<NvmeDevice> = self
            .snapshot
            .nvme
            .iter()
            .filter(|device| self.settings.show_internal_devices || device.tb_attached)
            .cloned()
            .collect();
        let visible_pcie: Vec<PcieDisplayDevice> = self
            .snapshot
            .pcie_displays
            .iter()
            .filter(|device| self.settings.show_internal_devices || device.tb_attached)
            .cloned()
            .collect();
        let hidden_nvme = self.snapshot.nvme.len() - visible_nvme.len();
        let hidden_gpu = self.snapshot.pcie_displays.len() - visible_pcie.len();

        let visibility_note = if self.settings.show_internal_devices {
            format!(
                "Showing all devices, including {hidden_nvme} internal NVMe controller(s) and {hidden_gpu} internal display controller(s)."
            )
        } else {
            format!(
                "Hidden from Devices page: {hidden_nvme} internal NVMe controller(s), {hidden_gpu} internal display controller(s)."
            )
        };
        widgets.diag_tools_row.set_subtitle(&format!(
            "{visibility_note} Safe eject/disconnect and authorization changes use pkexec; polling never prompts. Diagnostics logs privileged actions and manual refreshes.",
        ));

        let show_empty =
            visible_nvme.is_empty() && visible_pcie.is_empty() && self.snapshot.tb_devices.is_empty();
        widgets.empty_box.set_visible(show_empty);
        widgets.nvme_box.set_visible(!visible_nvme.is_empty());
        widgets.pcie_box.set_visible(!visible_pcie.is_empty());
        widgets.tb_box.set_visible(!self.snapshot.tb_devices.is_empty());

        let nvme_sig = format!("{}|{:?}", self.busy, visible_nvme);
        if *widgets.nvme_sig.borrow() != nvme_sig {
            *widgets.nvme_sig.borrow_mut() = nvme_sig;
            rebuild_nvme_cards(&widgets.nvme_box, &visible_nvme, self.busy, &sender);
        }
        let domain_sig = format!("{}|{:?}", self.busy, self.snapshot.domains);
        if *widgets.domain_sig.borrow() != domain_sig {
            *widgets.domain_sig.borrow_mut() = domain_sig;
            rebuild_domains(&widgets.domain_box, &self.snapshot.domains, &sender);
        }
        let pcie_sig = format!("{}|{:?}", self.busy, visible_pcie);
        if *widgets.pcie_sig.borrow() != pcie_sig {
            *widgets.pcie_sig.borrow_mut() = pcie_sig;
            rebuild_pcie_displays(&widgets.pcie_box, &visible_pcie, self.busy, &sender);
        }
        let tb_sig = format!("{}|{:?}", self.busy, self.snapshot.tb_devices);
        if *widgets.tb_sig.borrow() != tb_sig {
            *widgets.tb_sig.borrow_mut() = tb_sig;
            rebuild_tb_devices(&widgets.tb_box, &self.snapshot.tb_devices, self.busy, &sender);
        }

        let text = self.log_text();
        if widgets
            .log_buffer
            .text(
                &widgets.log_buffer.start_iter(),
                &widgets.log_buffer.end_iter(),
                true,
            )
            != text
        {
            widgets.log_buffer.set_text(&text);
            let end = widgets.log_buffer.end_iter();
            widgets
                .log_view
                .scroll_to_iter(&mut end.clone(), 0.0, false, 0.0, 0.0);
        }
    }
}

struct DiagnosticsParts {
    storage_row: adw::ActionRow,
    tb_row: adw::ActionRow,
    tools_row: adw::ActionRow,
    log_view: gtk::TextView,
    log_buffer: gtk::TextBuffer,
}

fn build_devices_page() -> (
    gtk::ScrolledWindow,
    gtk::Box,
    gtk::Box,
    gtk::Box,
    gtk::Box,
    gtk::Box,
) {
    let page = page_box();
    let intro = group("Thunderbolt devices");
    let row = action_row("Thunderbolt & USB4 only");
    row.set_subtitle(
        "Only Thunderbolt-attached NVMe storage, GPUs, and USB4 peripherals are shown by default. Internal NVMe drives and GPUs can be revealed in Settings.",
    );
    intro.add(&row);
    page.append(&intro);

    let empty_box = gtk::Box::new(gtk::Orientation::Vertical, 18);
    let empty_group = group("No Thunderbolt devices attached");
    let empty_row = action_row("Connect a Thunderbolt NVMe enclosure, eGPU, or USB4 device");
    empty_row.set_subtitle(
        "Items update automatically when a device is plugged in. Internal drives and GPUs are intentionally hidden.",
    );
    empty_group.add(&empty_row);
    empty_box.append(&empty_group);
    empty_box.set_visible(false);
    page.append(&empty_box);

    let nvme_box = gtk::Box::new(gtk::Orientation::Vertical, 18);
    nvme_box.set_hexpand(true);
    nvme_box.set_visible(false);
    page.append(&nvme_box);
    let pcie_box = gtk::Box::new(gtk::Orientation::Vertical, 18);
    pcie_box.set_hexpand(true);
    pcie_box.set_visible(false);
    page.append(&pcie_box);
    let tb_box = gtk::Box::new(gtk::Orientation::Vertical, 18);
    tb_box.set_hexpand(true);
    tb_box.set_visible(false);
    page.append(&tb_box);
    let domain_box = gtk::Box::new(gtk::Orientation::Vertical, 18);
    domain_box.set_hexpand(true);
    page.append(&domain_box);
    (
        scroll_page(&page),
        nvme_box,
        pcie_box,
        tb_box,
        domain_box,
        empty_box,
    )
}

fn build_settings_page(
    sender: &ComponentSender<AppModel>,
    syncing: &Rc<Cell<bool>>,
) -> (
    gtk::ScrolledWindow,
    adw::SwitchRow,
    adw::SwitchRow,
    adw::SwitchRow,
    adw::SwitchRow,
) {
    let page = page_box();

    let intro = group("Settings");
    let note = action_row("Preferences");
    note.set_subtitle(
        "Changes apply immediately and are saved in ~/.config/thunderman/settings.json.",
    );
    intro.add(&note);
    page.append(&intro);

    let startup_group = group("Startup");
    let autostart_switch = adw::SwitchRow::new();
    autostart_switch.set_use_markup(false);
    autostart_switch.set_title("Start Thunderman at login");
    autostart_switch.set_subtitle(&format!(
        "Starts hidden in the top bar via {}",
        startup::backend_label()
    ));
    {
        let sender = sender.clone();
        let syncing = syncing.clone();
        autostart_switch.connect_active_notify(move |switch| {
            if !syncing.get() {
                sender.input(Msg::AutostartToggled(switch.is_active()));
            }
        });
    }
    startup_group.add(&autostart_switch);
    let service_row = action_row("Login startup service");
    service_row.set_subtitle(&format!(
        "Active backend: {}. systemd unit: ~/.config/systemd/user/thunderman.service · manage with systemctl --user status|enable|disable thunderman.service",
        startup::backend_label()
    ));
    startup_group.add(&service_row);
    page.append(&startup_group);

    let devices_group = group("Devices");
    let show_internal_switch = adw::SwitchRow::new();
    show_internal_switch.set_use_markup(false);
    show_internal_switch.set_title("Show internal devices");
    show_internal_switch.set_subtitle(
        "Also list built-in NVMe drives and GPUs on the Devices page. Hidden by default.",
    );
    {
        let sender = sender.clone();
        let syncing = syncing.clone();
        show_internal_switch.connect_active_notify(move |switch| {
            if !syncing.get() {
                sender.input(Msg::ShowInternalToggled(switch.is_active()));
            }
        });
    }
    devices_group.add(&show_internal_switch);
    page.append(&devices_group);

    let lid_group = group("Power and lid");
    let pause_lid_switch = adw::SwitchRow::new();
    pause_lid_switch.set_use_markup(false);
    pause_lid_switch.set_title("Pause lid suspend while eGPU is attached");
    pause_lid_switch.set_subtitle(
        "Uses a temporary logind handle-lid-switch inhibitor only while a Thunderbolt GPU is present. No /etc files are changed; Thunderman must be running.",
    );
    {
        let sender = sender.clone();
        let syncing = syncing.clone();
        pause_lid_switch.connect_active_notify(move |switch| {
            if !syncing.get() {
                sender.input(Msg::PauseLidSuspendToggled(switch.is_active()));
            }
        });
    }
    lid_group.add(&pause_lid_switch);

    let auto_disconnect_switch = adw::SwitchRow::new();
    auto_disconnect_switch.set_use_markup(false);
    auto_disconnect_switch.set_title("Automatically disconnect eGPU before suspend");
    auto_disconnect_switch.set_subtitle(
        "Off: installs a root-owned systemd suspend hook via pkexec so deep sleep works with the eGPU connected.",
    );
    {
        let sender = sender.clone();
        let syncing = syncing.clone();
        auto_disconnect_switch.connect_active_notify(move |switch| {
            if !syncing.get() {
                sender.input(Msg::SleepHookToggled(switch.is_active()));
            }
        });
    }
    lid_group.add(&auto_disconnect_switch);
    page.append(&lid_group);

    (
        scroll_page(&page),
        autostart_switch,
        show_internal_switch,
        pause_lid_switch,
        auto_disconnect_switch,
    )
}

fn build_diagnostics_page(
    sender: &ComponentSender<AppModel>,
) -> (gtk::ScrolledWindow, DiagnosticsParts) {
    let page = page_box();

    let system_group = group("System");
    let storage_row = action_row("NVMe controllers (all)");
    let tb_row = action_row("Thunderbolt topology");
    let tools_row = action_row("Visibility & privileged helper");
    system_group.add(&storage_row);
    system_group.add(&tb_row);
    system_group.add(&tools_row);
    page.append(&system_group);

    let log_group = group("Command log");
    let log_actions = action_row("Privileged commands and manual refresh output");
    let copy_button = gtk::Button::with_label("Copy all");
    let clear_button = gtk::Button::with_label("Clear");
    log_actions.add_suffix(&clear_button);
    log_actions.add_suffix(&copy_button);
    log_group.add(&log_actions);

    let log_buffer = gtk::TextBuffer::new(None);
    let log_view = gtk::TextView::with_buffer(&log_buffer);
    log_view.set_editable(false);
    log_view.set_monospace(true);
    log_view.set_wrap_mode(gtk::WrapMode::WordChar);
    log_view.set_cursor_visible(false);
    log_view.set_margin_top(8);
    log_view.set_margin_bottom(8);
    log_view.set_margin_start(8);
    log_view.set_margin_end(8);
    let log_scroll = gtk::ScrolledWindow::new();
    log_scroll.set_min_content_height(320);
    log_scroll.set_vexpand(true);
    log_scroll.set_child(Some(&log_view));
    log_scroll.add_css_class("card");
    page.append(&log_group);
    page.append(&log_scroll);

    {
        let buffer = log_buffer.clone();
        copy_button.connect_clicked(move |button| {
            let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), false);
            button.clipboard().set_text(&text);
        });
    }
    {
        let sender = sender.clone();
        clear_button.connect_clicked(move |_| sender.input(Msg::ClearLogs));
    }

    (
        scroll_page(&page),
        DiagnosticsParts {
            storage_row,
            tb_row,
            tools_row,
            log_view,
            log_buffer,
        },
    )
}

fn rebuild_domains(
    container: &gtk::Box,
    domains: &[sysfs::TbDomain],
    _sender: &ComponentSender<AppModel>,
) {
    while let Some(child) = container.first_child() {
        container.remove(&child);
    }
    let group = group("Thunderbolt host controllers");
    if domains.is_empty() {
        let row = action_row("No Thunderbolt host controllers detected");
        row.set_subtitle("Check that the thunderbolt kernel module is loaded.");
        group.add(&row);
    } else {
        for domain in domains {
            let row = action_row(&domain.name);
            let root_ports = if domain.root_ports.is_empty() {
                "unknown".to_owned()
            } else {
                domain.root_ports.join(", ")
            };
            row.set_subtitle(&format!(
                "NHI {} · security {} · IOMMU DMA protection {} · deauthorization {} · root port {}",
                if domain.nhi_bdf.is_empty() {
                    "unknown"
                } else {
                    &domain.nhi_bdf
                },
                if domain.security.is_empty() {
                    "unknown"
                } else {
                    &domain.security
                },
                if domain.iommu_dma_protection { "on" } else { "off" },
                if domain.deauthorization {
                    "supported"
                } else {
                    "unsupported"
                },
                root_ports
            ));
            let badge = gtk::Label::new(Some(if domain.iommu_dma_protection {
                "IOMMU protected"
            } else {
                "No IOMMU"
            }));
            badge.add_css_class("caption");
            badge.add_css_class(if domain.iommu_dma_protection {
                "success"
            } else {
                "warning"
            });
            row.add_suffix(&badge);
            group.add(&row);
        }
    }
    container.append(&group);
}

fn rebuild_nvme_cards(
    container: &gtk::Box,
    devices: &[NvmeDevice],
    busy: bool,
    sender: &ComponentSender<AppModel>,
) {
    while let Some(child) = container.first_child() {
        container.remove(&child);
    }
    if devices.is_empty() {
        return;
    }

    for device in devices {
        let card = group(&nvme_display_name(device));
        card.set_description(Some(&escape_markup(&format!(
            "{} · {} · {}",
            device.controller,
            device.pci_bdf,
            format_size(device.size_bytes)
        ))));

        let status_row = action_row("Connection");
        if device.tb_attached {
            status_row.set_subtitle(&format!(
                "Thunderbolt-attached behind root port {}{}",
                device.tb_root_port.as_deref().unwrap_or("unknown"),
                device
                    .tb_domain
                    .as_deref()
                    .map(|domain| format!(" ({domain})"))
                    .unwrap_or_default()
            ));
            let badge = gtk::Label::new(Some("Thunderbolt"));
            badge.add_css_class("caption");
            badge.add_css_class("success");
            status_row.add_suffix(&badge);
        } else {
            status_row.set_subtitle(
                "Internal or non-Thunderbolt NVMe — shown because Show internal devices is enabled.",
            );
            let badge = gtk::Label::new(Some("Internal"));
            badge.add_css_class("caption");
            badge.add_css_class("dim-label");
            status_row.add_suffix(&badge);
        }
        card.add(&status_row);

        let info_row = action_row("Controller");
        let mut info = vec![];
        if !device.serial.trim().is_empty() {
            info.push(format!("serial {}", device.serial.trim()));
        }
        if !device.firmware.trim().is_empty() {
            info.push(format!("firmware {}", device.firmware.trim()));
        }
        if !device.state.trim().is_empty() {
            info.push(format!("state {}", device.state.trim()));
        }
        if !device.transport.trim().is_empty() {
            info.push(format!("transport {}", device.transport.trim()));
        }
        if !device.tb_connected_names.is_empty() {
            info.push(format!("via {}", device.tb_connected_names.join(", ")));
        }
        info_row.set_subtitle(&if info.is_empty() {
            "No additional controller details".to_owned()
        } else {
            info.join(" · ")
        });
        card.add(&info_row);

        for block in &device.blocks {
            let row = action_row(&format!(
                "/dev/{}  ·  {}",
                block.name,
                format_size(block.size_bytes)
            ));
            let mut parts = Vec::new();
            if !block.fstype.is_empty() {
                parts.push(block.fstype.clone());
            }
            if !block.label.is_empty() {
                parts.push(format!("label {}", block.label));
            }
            if block.is_swap {
                parts.push("swap".to_owned());
            } else if !block.mountpoints.is_empty() {
                parts.push(format!("mounted at {}", block.mountpoints.join(", ")));
            }
            if let Some(dm_name) = &block.dm_name {
                parts.push(format!(
                    "device-mapper {} ({})",
                    dm_name,
                    if sysfs::dm_is_crypt(&block.name) {
                        "LUKS/crypt"
                    } else {
                        "mapped device"
                    }
                ));
            }
            if !block.holders.is_empty() {
                parts.push(format!("holders: {}", block.holders.join(", ")));
            }
            if !block.base {
                parts.push("holder of controller".to_owned());
            }
            if parts.is_empty() {
                parts.push("unmounted".to_owned());
            }
            row.set_subtitle(&parts.join(" · "));
            card.add(&row);
        }

        let actions = action_row("Safe removal");
        if device.tb_attached {
            actions.set_subtitle(
                "Unmounts all filesystems and swap, closes holders, checks open handles, flushes caches, then removes the PCIe device.",
            );
            let eject_button = gtk::Button::with_label("Safely eject");
            eject_button.add_css_class("suggested-action");
            eject_button.set_sensitive(!busy);
            let bdf = device.pci_bdf.clone();
            let sender = sender.clone();
            eject_button.connect_clicked(move |_| sender.input(Msg::EjectRequested(bdf.clone())));
            actions.add_suffix(&eject_button);
        } else {
            actions.set_subtitle(
                "Internal NVMe — safe eject is only available for Thunderbolt-attached devices.",
            );
        }
        card.add(&actions);

        container.append(&card);
    }
}

fn rebuild_pcie_displays(
    container: &gtk::Box,
    devices: &[PcieDisplayDevice],
    busy: bool,
    sender: &ComponentSender<AppModel>,
) {
    while let Some(child) = container.first_child() {
        container.remove(&child);
    }
    if devices.is_empty() {
        return;
    }

    for device in devices {
        let card = group(&device.display_name());
        let mut description = Vec::new();
        if !device.vendor.trim().is_empty() {
            description.push(device.vendor.trim().to_owned());
        }
        description.push(device.pci_bdf.clone());
        card.set_description(Some(&escape_markup(&description.join(" · "))));

        let status_row = action_row("Connection");
        if device.tb_attached {
            status_row.set_subtitle(&format!(
                "Thunderbolt-attached behind root port {}{}",
                device.tb_root_port.as_deref().unwrap_or("unknown"),
                device
                    .tb_domain
                    .as_deref()
                    .map(|domain| format!(" ({domain})"))
                    .unwrap_or_default()
            ));
            let badge = gtk::Label::new(Some("Thunderbolt"));
            badge.add_css_class("caption");
            badge.add_css_class("success");
            status_row.add_suffix(&badge);
        } else {
            status_row.set_subtitle(
                "Internal or non-Thunderbolt display controller — shown because Show internal devices is enabled.",
            );
            let badge = gtk::Label::new(Some("Internal"));
            badge.add_css_class("caption");
            badge.add_css_class("dim-label");
            status_row.add_suffix(&badge);
        }
        card.add(&status_row);

        let functions_row = action_row("PCI functions");
        functions_row.set_subtitle(
            &device
                .functions
                .iter()
                .map(|function| {
                    format!(
                        "{} {} ({})",
                        function.bdf,
                        function.kind,
                        if function.driver.is_empty() {
                            "unbound"
                        } else {
                            &function.driver
                        }
                    )
                })
                .collect::<Vec<_>>()
                .join(" · "),
        );
        card.add(&functions_row);

        if let Some(current_level) = &device.performance_level {
            let combo = adw::ComboRow::new();
            combo.set_use_markup(false);
            combo.set_title("Performance level");
            combo.set_subtitle(
                "power_dpm_force_performance_level · Auto restores the driver default",
            );
            let labels: Vec<&str> = GPU_PERFORMANCE_LEVELS
                .iter()
                .map(|(_, label)| *label)
                .collect();
            combo.set_model(Some(&gtk::StringList::new(&labels)));
            let selected = GPU_PERFORMANCE_LEVELS
                .iter()
                .position(|(value, _)| value.eq_ignore_ascii_case(current_level.trim()))
                .unwrap_or(0) as u32;
            combo.set_selected(selected);
            combo.set_sensitive(!busy);
            let bdf = device.pci_bdf.clone();
            let sender = sender.clone();
            combo.connect_selected_notify(move |combo| {
                let Some((level, _)) = GPU_PERFORMANCE_LEVELS.get(combo.selected() as usize) else {
                    return;
                };
                sender.input(Msg::GpuPerformanceRequested {
                    pci_bdf: bdf.clone(),
                    level: (*level).to_owned(),
                });
            });
            card.add(&combo);
        }

        let displays_row = action_row("Display outputs");
        if device.connectors.is_empty() {
            displays_row.set_subtitle("No DRM display connectors reported");
        } else {
            displays_row.set_subtitle(
                &device
                    .connectors
                    .iter()
                    .map(|connector| {
                        format!(
                            "{}: {}",
                            connector.name,
                            if connector.status.is_empty() {
                                "unknown"
                            } else {
                                &connector.status
                            }
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(" · "),
            );
        }
        if device.has_connected_display() {
            let badge = gtk::Label::new(Some("Display attached"));
            badge.add_css_class("caption");
            badge.add_css_class("warning");
            displays_row.add_suffix(&badge);
        } else if !device.connectors.is_empty() {
            let badge = gtk::Label::new(Some("Outputs idle"));
            badge.add_css_class("caption");
            badge.add_css_class("dim-label");
            displays_row.add_suffix(&badge);
        }
        card.add(&displays_row);

        if !device.cards.is_empty() || !device.render_nodes.is_empty() {
            let drm_row = action_row("DRM devices");
            let mut parts = Vec::new();
            if !device.cards.is_empty() {
                parts.push(device.cards.join(", "));
            }
            if !device.render_nodes.is_empty() {
                parts.push(device.render_nodes.join(", "));
            }
            drm_row.set_subtitle(&parts.join(" · "));
            card.add(&drm_row);
        }

        let actions = action_row("Safe disconnect");
        if device.tb_attached {
            let button = gtk::Button::with_label("Safely disconnect GPU");
            button.add_css_class("destructive-action");
            if device.has_connected_display() {
                actions.set_subtitle(&format!(
                    "Move or unplug the display cable(s) on {} first.",
                    device.connected_displays().join(", ")
                ));
                button.set_sensitive(false);
            } else {
                actions.set_subtitle(
                    "Checks display outputs and open render nodes, then removes the GPU and its audio function from the PCI bus. Safe to unplug afterwards.",
                );
                button.set_sensitive(!busy);
                let bdf = device.pci_bdf.clone();
                let sender = sender.clone();
                button.connect_clicked(move |_| {
                    sender.input(Msg::DisconnectGpuRequested(bdf.clone()))
                });
            }
            actions.add_suffix(&button);
        } else {
            actions.set_subtitle(
                "Internal display controller — safe disconnect is only available for Thunderbolt GPUs.",
            );
        }
        card.add(&actions);

        container.append(&card);
    }
}

fn rebuild_tb_devices(
    container: &gtk::Box,
    devices: &[TbPeripheral],
    busy: bool,
    sender: &ComponentSender<AppModel>,
) {
    while let Some(child) = container.first_child() {
        container.remove(&child);
    }
    if devices.is_empty() {
        return;
    }

    for device in devices {
        let display = tb_display_name(device);
        let card = group(&display);
        let mut identity = Vec::new();
        if !device.vendor.is_empty() {
            identity.push(device.vendor.clone());
        }
        if !device.generation.is_empty() {
            identity.push(device.generation.clone());
        }
        if !device.kind.is_empty() {
            identity.push(device.kind.clone());
        }
        if !device.uuid.is_empty() {
            identity.push(format!("UUID {}", device.uuid));
        }
        if !identity.is_empty() {
            card.set_description(Some(&escape_markup(&identity.join(" · "))));
        }

        let status_row = action_row("Status");
        let (badge_text, badge_class) = if device.connected {
            match device.authorized {
                Some(false) => ("Not authorized", "warning"),
                _ => ("Connected", "success"),
            }
        } else {
            ("Stored · disconnected", "dim-label")
        };
        let badge = gtk::Label::new(Some(badge_text));
        badge.add_css_class("caption");
        badge.add_css_class(badge_class);
        status_row.add_suffix(&badge);

        let status_subtitle = if device.connected {
            let mut parts = Vec::new();
            if !device.domain.is_empty() {
                parts.push(format!("domain {}", device.domain));
            }
            if !device.security.is_empty() {
                parts.push(format!("security {}", device.security));
            }
            if device.authorized == Some(false) {
                parts.push("waiting for authorization; PCIe tunnels are not active".to_owned());
            } else if device.status.is_empty() {
                parts.push("authorized".to_owned());
            } else {
                parts.push(device.status.clone());
            }
            parts.join(" · ")
        } else if device.policy.is_empty() {
            "Known to bolt but not currently connected".to_owned()
        } else {
            format!("Known to bolt (stored policy: {})", device.policy)
        };
        status_row.set_subtitle(&status_subtitle);
        card.add(&status_row);

        let identity_row = action_row("Device");
        identity_row.set_subtitle(&format!(
            "uuid {} · sysfs {}",
            if device.uuid.is_empty() {
                "unknown"
            } else {
                &device.uuid
            },
            device.sysfs_name.as_deref().unwrap_or("—")
        ));
        card.add(&identity_row);

        if let Some(sysfs_name) = &device.sysfs_name {
            let actions = action_row("Actions");
            if device.connected && device.authorized == Some(false) {
                actions.set_subtitle("Authorize this device to create its PCIe tunnels.");
                let button = gtk::Button::with_label("Authorize");
                button.add_css_class("suggested-action");
                button.set_sensitive(!busy);
                let name = sysfs_name.clone();
                let sender = sender.clone();
                button.connect_clicked(move |_| sender.input(Msg::AuthorizeTb(name.clone())));
                actions.add_suffix(&button);
            } else {
                actions.set_subtitle(if device.deauthorization_supported {
                    "Deauthorizing tears down the PCIe tunnel (like PCIe hot-remove); storage is safely ejected first."
                } else {
                    "Deauthorization is not supported by this Thunderbolt host controller. Use Safely disconnect GPU for GPUs or Safely eject for NVMe drives."
                });
                let button = gtk::Button::with_label("Deauthorize");
                button.add_css_class("destructive-action");
                button.set_sensitive(!busy && device.deauthorization_supported);
                if !device.deauthorization_supported {
                    button.set_tooltip_text(Some(
                        "The host controller reports deauthorization=0. Use Safely eject for NVMe devices.",
                    ));
                }
                let name = sysfs_name.clone();
                let sender = sender.clone();
                button.connect_clicked(move |_| {
                    sender.input(Msg::DeauthorizeRequested(name.clone()))
                });
                actions.add_suffix(&button);
            }
            card.add(&actions);
        } else if device.stored && !device.uuid.is_empty() {
            let actions = action_row("Stored device");
            actions.set_subtitle("Remove this stored authorization from the bolt database.");
            let button = gtk::Button::with_label("Forget");
            button.add_css_class("destructive-action");
            button.set_sensitive(!busy);
            let uuid = device.uuid.clone();
            let display = display.clone();
            let sender = sender.clone();
            button.connect_clicked(move |_| {
                sender.input(Msg::ForgetRequested {
                    uuid: uuid.clone(),
                    name: display.clone(),
                })
            });
            actions.add_suffix(&button);
            card.add(&actions);
        }

        container.append(&card);
    }
}

fn worker_loop(rx: mpsc::Receiver<Action>, tx: mpsc::Sender<Event>) {
    while let Ok(action) = rx.recv() {
        match action {
            Action::Refresh { log } => {
                let mut logs = Vec::new();
                let bolt_result = run_spec(&CmdSpec::new("boltctl", vec!["list".to_owned()]).timeout(15));
                if log {
                    logs.push(bolt_result.clone());
                }
                let bolt_text = bolt_result.ok().then(|| bolt_result.stdout.clone());
                let snapshot = sysfs::discover_snapshot(bolt_text.as_deref());
                let _ = tx.send(Event::Snapshot {
                    snapshot,
                    logs,
                    manual: log,
                });
            }
            Action::EjectNvme { pci_bdf } => {
                let response = privileged::call_helper(&HelperRequest::EjectNvme { pci_bdf });
                finish_action(response, &tx);
            }
            Action::EjectGpu { pci_bdf } => {
                let response = privileged::call_helper(&HelperRequest::EjectGpu { pci_bdf });
                finish_action(response, &tx);
            }
            Action::SetGpuPerformance { pci_bdf, level } => {
                let response = privileged::call_helper(&HelperRequest::SetGpuPerformance {
                    pci_bdf,
                    level,
                });
                finish_action(response, &tx);
            }
            Action::SetTbAuthorized {
                sysfs_name,
                authorized,
            } => {
                let response = privileged::call_helper(&HelperRequest::SetTbAuthorized {
                    sysfs_name,
                    authorized,
                });
                finish_action(response, &tx);
            }
            Action::ForgetTb { uuid } => {
                let response = privileged::call_helper(&HelperRequest::ForgetTb { uuid });
                finish_action(response, &tx);
            }
            Action::SetSleepHook { enabled } => {
                let response = privileged::call_helper(&HelperRequest::SetSleepHook { enabled });
                finish_action(response, &tx);
            }
        }
    }
}

fn finish_action(response: anyhow::Result<HelperResponse>, tx: &mpsc::Sender<Event>) {
    let bolt_result = run_spec(&CmdSpec::new("boltctl", vec!["list".to_owned()]).timeout(15));
    let bolt_text = bolt_result.ok().then(|| bolt_result.stdout.clone());
    let snapshot = sysfs::discover_snapshot(bolt_text.as_deref());
    match response {
        Ok(response) => {
            let _ = tx.send(Event::ActionDone {
                ok: response.ok,
                message: response.message,
                logs: response.logs,
                snapshot,
            });
        }
        Err(err) => {
            let _ = tx.send(Event::ActionDone {
                ok: false,
                message: format!("Privileged operation failed or was cancelled: {err}"),
                logs: Vec::new(),
                snapshot,
            });
        }
    }
}

fn nvme_display_name(device: &NvmeDevice) -> String {
    device.display_name()
}

fn tb_display_name(device: &TbPeripheral) -> String {
    device.display_name()
}

fn format_size(bytes: u64) -> String {
    if bytes == 0 {
        return "unknown size".to_owned();
    }
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut index = 0;
    while value >= 1000.0 && index < UNITS.len() - 1 {
        value /= 1000.0;
        index += 1;
    }
    if index == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[index])
    }
}

fn group(title: &str) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::new();
    group.set_title(&escape_markup(title));
    group
}

fn escape_markup(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn action_row(title: &str) -> adw::ActionRow {
    let row = adw::ActionRow::new();
    row.set_use_markup(false);
    row.set_title(title);
    row
}

fn scroll_page(content: &gtk::Box) -> gtk::ScrolledWindow {
    let clamp = adw::Clamp::new();
    clamp.set_maximum_size(900);
    clamp.set_tightening_threshold(700);
    clamp.set_child(Some(content));
    let scrolled = gtk::ScrolledWindow::new();
    scrolled.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scrolled.set_vexpand(true);
    scrolled.set_child(Some(&clamp));
    scrolled
}

fn page_box() -> gtk::Box {
    let page = gtk::Box::new(gtk::Orientation::Vertical, 18);
    page.set_margin_top(18);
    page.set_margin_bottom(24);
    page.set_margin_start(18);
    page.set_margin_end(18);
    page.set_hexpand(true);
    page
}

fn utc_time() -> String {
    utc_timestamp(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_secs())
            .unwrap_or(0),
    )
}

fn utc_timestamp(unix: u64) -> String {
    let seconds = unix % 86_400;
    format!(
        "{:02}:{:02}:{:02}Z",
        seconds / 3600,
        (seconds % 3600) / 60,
        seconds % 60
    )
}
