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
use relm4::gtk::gio::prelude::ActionMapExt;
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
    LogErrorsOnlyToggled(bool),
    AutostartToggled(bool),
    ShowInternalToggled(bool),
    PauseLidSuspendToggled(bool),
    SleepHookToggled(bool),
    ShowWindow(Option<String>),
    HideToTray,
    About,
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
    summary_row: adw::ActionRow,
    empty_state: adw::StatusPage,
    autostart_switch: adw::SwitchRow,
    show_internal_switch: adw::SwitchRow,
    pause_lid_switch: adw::SwitchRow,
    auto_disconnect_switch: adw::SwitchRow,
    sleep_hook_details: adw::ExpanderRow,
    syncing: Rc<Cell<bool>>,
    toast_overlay: adw::ToastOverlay,
    error_banner: adw::Banner,
    toast_sig: RefCell<Option<(String, bool)>>,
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
    log_errors_only: bool,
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

    fn show_about(&self) {
        let about = adw::AboutDialog::builder()
            .application_icon("com.local.thunderman")
            .application_name("Thunderman")
            .developer_name("Tony Rice")
            .version(env!("CARGO_PKG_VERSION"))
            .comments("Manage Thunderbolt devices, safely eject NVMe storage, and control eGPUs.")
            .website("https://github.com/TonyRice/thunderman")
            .issue_url("https://github.com/TonyRice/thunderman/issues")
            .license_type(gtk::License::MitX11)
            .developers(vec!["Tony Rice https://github.com/TonyRice"])
            .build();
        about.present(Some(&self.window));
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
            if self.log_errors_only && item.ok {
                continue;
            }
            let state = if item.ok { "✓ ok" } else { "✕ failed" };
            text.push_str(&format!(
                "{}  {}  {}  {} ms\n",
                item.time, state, item.status, item.duration_ms
            ));
            text.push_str(&format!("  $ {}\n", item.command));
            if !item.detail.is_empty() {
                for line in item.detail.lines() {
                    text.push_str("    ");
                    text.push_str(line);
                    text.push('\n');
                }
            }
            text.push('\n');
        }
        if text.is_empty() {
            text.push_str(if self.log_errors_only {
                "No failed commands logged.\n"
            } else {
                "No commands logged yet.\n"
            });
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
        let (devices_page, summary_row, nvme_box, pcie_box, tb_box, empty_state) =
            build_devices_page();
        let SettingsParts {
            page: settings_page,
            autostart_switch,
            show_internal_switch,
            pause_lid_switch,
            auto_disconnect_switch,
            sleep_hook_details,
        } = build_settings_page(&sender, &syncing);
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
        let menu = gtk::gio::Menu::new();
        menu.append(Some("About Thunderman"), Some("win.about"));
        menu.append(Some("Quit Thunderman"), Some("win.quit"));
        let menu_button = gtk::MenuButton::new();
        menu_button.set_icon_name("open-menu-symbolic");
        menu_button.set_tooltip_text(Some("Main menu"));
        menu_button.set_menu_model(Some(&menu));
        let about_action = gtk::gio::SimpleAction::new("about", None);
        {
            let sender = sender.clone();
            about_action.connect_activate(move |_, _| sender.input(Msg::About));
        }
        root.add_action(&about_action);
        let quit_action = gtk::gio::SimpleAction::new("quit", None);
        {
            let sender = sender.clone();
            quit_action.connect_activate(move |_, _| sender.input(Msg::Quit));
        }
        root.add_action(&quit_action);

        let header_end = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        header_end.append(&busy_label);
        header_end.append(&busy_spinner);
        header_end.append(&refresh_button);
        header_end.append(&menu_button);
        header.pack_end(&header_end);

        let error_banner = adw::Banner::new("");
        error_banner.set_revealed(false);
        error_banner.set_use_markup(false);
        error_banner.set_button_label(Some("Dismiss"));
        error_banner.connect_button_clicked(|banner| banner.set_revealed(false));

        let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        content.append(&error_banner);
        content.append(&stack);

        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&header);
        toolbar.set_content(Some(&content));
        let toast_overlay = adw::ToastOverlay::new();
        toast_overlay.set_child(Some(&toolbar));
        root.set_content(Some(&toast_overlay));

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
            log_errors_only: false,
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
            domain_sig: RefCell::new(String::new()),
            pcie_box,
            pcie_sig: RefCell::new(String::new()),
            tb_box,
            tb_sig: RefCell::new(String::new()),
            summary_row,
            empty_state,
            autostart_switch,
            show_internal_switch,
            pause_lid_switch,
            auto_disconnect_switch,
            sleep_hook_details,
            syncing,
            toast_overlay,
            error_banner,
            toast_sig: RefCell::new(None),
            refresh_button,
            busy_spinner,
            busy_label,
            diag_storage_row: diag.storage_row,
            diag_tb_row: diag.tb_row,
            diag_tools_row: diag.tools_row,
            domain_box: diag.domain_box,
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
            Msg::LogErrorsOnlyToggled(enabled) => {
                self.log_errors_only = enabled;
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
            Msg::About => self.show_about(),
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
            "Disabled · lid close uses the system default."
        } else if tb_gpu_attached && self.lid_inhibitor.is_held() {
            "Active · lid close is inhibited while this eGPU is attached."
        } else if tb_gpu_attached {
            "Inhibitor unavailable · check the status message."
        } else {
            "Armed · normal lid behavior until a Thunderbolt eGPU is attached."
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
                "Installed · safely disconnects the eGPU before suspend and restores it on wake."
            } else {
                "Off · installs a system hook so deep sleep works with the eGPU connected."
            });
        widgets
            .sleep_hook_details
            .set_subtitle(if auto_disconnect_installed {
                "Installed · turn the switch off to remove the helper and drop-in"
            } else {
                "Not installed · requires administrator authentication"
            });
        widgets.auto_disconnect_switch.set_sensitive(!self.busy);
        widgets.syncing.set(false);
        widgets.refresh_button.set_sensitive(!self.busy);
        widgets.busy_spinner.set_visible(self.busy);
        widgets.busy_spinner.set_spinning(self.busy);
        widgets.busy_label.set_visible(self.busy);
        widgets.busy_label.set_text(&self.busy_label);

        if *widgets.toast_sig.borrow() != self.status {
            *widgets.toast_sig.borrow_mut() = self.status.clone();
            if let Some((message, error)) = &self.status {
                let toast = adw::Toast::new(message);
                toast.set_timeout(if *error { 8 } else { 4 });
                widgets.toast_overlay.add_toast(toast);
                widgets.error_banner.set_title(message);
                widgets.error_banner.set_revealed(*error);
            } else {
                widgets.error_banner.set_revealed(false);
            }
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
        let domain_count = self.snapshot.domains.len();
        let iommu_count = self
            .snapshot
            .domains
            .iter()
            .filter(|domain| domain.iommu_dma_protection)
            .count();
        let deauth_count = self
            .snapshot
            .domains
            .iter()
            .filter(|domain| domain.deauthorization)
            .count();
        let device_count = self.snapshot.tb_devices.len();
        widgets.diag_tb_row.set_subtitle(&if domain_count == 0 {
            format!(
                "No Thunderbolt domains · {} Thunderbolt device record{}",
                device_count,
                if device_count == 1 { "" } else { "s" }
            )
        } else {
            format!(
                "{} domain{} · {} device{} · IOMMU {}/{} · deauthorization {}/{}",
                domain_count,
                if domain_count == 1 { "" } else { "s" },
                device_count,
                if device_count == 1 { "" } else { "s" },
                iommu_count,
                domain_count,
                deauth_count,
                domain_count
            )
        });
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
            "Showing internal NVMe drives and display controllers too.".to_owned()
        } else {
            format!(
                "Hidden from Devices: {} internal device{}.",
                hidden_nvme + hidden_gpu,
                if hidden_nvme + hidden_gpu == 1 { "" } else { "s" }
            )
        };
        widgets.diag_tools_row.set_subtitle(&format!(
            "{visibility_note} Privileged actions use pkexec; polling stays read-only.",
        ));

        let show_empty =
            visible_nvme.is_empty() && visible_pcie.is_empty() && self.snapshot.tb_devices.is_empty();
        widgets.empty_state.set_visible(show_empty);
        widgets.nvme_box.set_visible(!visible_nvme.is_empty());
        widgets.pcie_box.set_visible(!visible_pcie.is_empty());
        widgets.tb_box.set_visible(!self.snapshot.tb_devices.is_empty());

        let summary_subtitle = if show_empty {
            "No Thunderbolt devices detected".to_owned()
        } else {
            let mut parts = Vec::new();
            if !self.snapshot.tb_devices.is_empty() {
                parts.push(format!(
                    "{} Thunderbolt device{}",
                    self.snapshot.tb_devices.len(),
                    if self.snapshot.tb_devices.len() == 1 {
                        ""
                    } else {
                        "s"
                    }
                ));
            }
            if !visible_nvme.is_empty() {
                parts.push(format!("{} NVMe storage", visible_nvme.len()));
            }
            if !visible_pcie.is_empty() {
                parts.push(format!("{} GPU/display", visible_pcie.len()));
            }
            if hidden_nvme + hidden_gpu > 0 && !self.settings.show_internal_devices {
                parts.push(format!("{} internal hidden", hidden_nvme + hidden_gpu));
            }
            parts.join(" · ")
        };
        widgets.summary_row.set_subtitle(&summary_subtitle);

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
    domain_box: gtk::Box,
    log_view: gtk::TextView,
    log_buffer: gtk::TextBuffer,
}

fn build_devices_page() -> (
    gtk::ScrolledWindow,
    adw::ActionRow,
    gtk::Box,
    gtk::Box,
    gtk::Box,
    adw::StatusPage,
) {
    let page = page_box();

    let overview_group = group("Overview");
    let summary_row = action_row("Connected devices");
    let summary_icon = gtk::Image::from_icon_name("thunderbolt-symbolic");
    summary_row.add_prefix(&summary_icon);
    summary_row.set_subtitle("Scanning for Thunderbolt devices…");
    overview_group.add(&summary_row);
    page.append(&overview_group);

    let empty_state = adw::StatusPage::new();
    empty_state.set_icon_name(Some("thunderbolt-acquiring-symbolic"));
    empty_state.set_title("No Thunderbolt devices");
    empty_state.set_description(Some(
        "Connect a Thunderbolt NVMe enclosure, eGPU, or USB4 peripheral. Devices appear here automatically.",
    ));
    empty_state.set_hexpand(true);
    empty_state.set_margin_top(24);
    empty_state.set_margin_bottom(24);
    empty_state.set_visible(false);
    page.append(&empty_state);

    let nvme_box = gtk::Box::new(gtk::Orientation::Vertical, 12);
    nvme_box.set_hexpand(true);
    nvme_box.set_visible(false);
    page.append(&nvme_box);
    let pcie_box = gtk::Box::new(gtk::Orientation::Vertical, 12);
    pcie_box.set_hexpand(true);
    pcie_box.set_visible(false);
    page.append(&pcie_box);
    let tb_box = gtk::Box::new(gtk::Orientation::Vertical, 12);
    tb_box.set_hexpand(true);
    tb_box.set_visible(false);
    page.append(&tb_box);
    (
        scroll_page(&page),
        summary_row,
        nvme_box,
        pcie_box,
        tb_box,
        empty_state,
    )
}

struct SettingsParts {
    page: gtk::ScrolledWindow,
    autostart_switch: adw::SwitchRow,
    show_internal_switch: adw::SwitchRow,
    pause_lid_switch: adw::SwitchRow,
    auto_disconnect_switch: adw::SwitchRow,
    sleep_hook_details: adw::ExpanderRow,
}

fn settings_details_row(title: &str, subtitle: &str) -> adw::ActionRow {
    let row = action_row(title);
    row.set_subtitle(subtitle);
    row
}

fn build_settings_page(
    sender: &ComponentSender<AppModel>,
    syncing: &Rc<Cell<bool>>,
) -> SettingsParts {
    let page = page_box();

    let startup_group = group("Startup");
    let autostart_switch = adw::SwitchRow::new();
    autostart_switch.set_use_markup(false);
    autostart_switch.set_title("Start Thunderman at login");
    autostart_switch.set_subtitle(&format!(
        "Starts hidden in the top bar via {}.",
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
    let startup_details = adw::ExpanderRow::new();
    startup_details.set_use_markup(false);
    startup_details.set_title("Login startup details");
    startup_details.set_subtitle("Service files and terminal controls");
    startup_details.add_row(&settings_details_row(
        "Active backend",
        startup::backend_label(),
    ));
    startup_details.add_row(&settings_details_row(
        "Managed files",
        "~/.config/systemd/user/thunderman.service · ~/.config/autostart/thunderman.desktop",
    ));
    startup_details.add_row(&settings_details_row(
        "Terminal",
        "systemctl --user status|enable|disable thunderman.service",
    ));
    startup_group.add(&startup_details);
    page.append(&startup_group);

    let devices_group = group("Devices");
    let show_internal_switch = adw::SwitchRow::new();
    show_internal_switch.set_use_markup(false);
    show_internal_switch.set_title("Show internal devices");
    show_internal_switch.set_subtitle(
        "Also show built-in NVMe drives and display controllers on the Devices page.",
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

    let sleep_group = group("Sleep & eGPU");
    let pause_lid_switch = adw::SwitchRow::new();
    pause_lid_switch.set_use_markup(false);
    pause_lid_switch.set_title("Pause lid suspend while eGPU is attached");
    pause_lid_switch.set_subtitle(
        "Uses a temporary user-level inhibitor while a Thunderbolt GPU is connected.",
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
    sleep_group.add(&pause_lid_switch);
    let pause_details = adw::ExpanderRow::new();
    pause_details.set_use_markup(false);
    pause_details.set_title("How lid suspend pause works");
    pause_details.set_subtitle("No root access or /etc changes required");
    pause_details.add_row(&settings_details_row(
        "Mechanism",
        "Holds a logind handle-lid-switch inhibitor only while a Thunderbolt GPU is present.",
    ));
    pause_details.add_row(&settings_details_row(
        "Requires",
        "Thunderman running in the top bar (login startup enabled).",
    ));
    sleep_group.add(&pause_details);

    let auto_disconnect_switch = adw::SwitchRow::new();
    auto_disconnect_switch.set_use_markup(false);
    auto_disconnect_switch.set_title("Automatically disconnect eGPU before suspend");
    auto_disconnect_switch.set_subtitle(
        "Off · installs a system hook so deep sleep works with the eGPU connected.",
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
    sleep_group.add(&auto_disconnect_switch);
    let sleep_hook_details = adw::ExpanderRow::new();
    sleep_hook_details.set_use_markup(false);
    sleep_hook_details.set_title("System hook details");
    sleep_hook_details.set_subtitle("Not installed · requires administrator authentication");
    sleep_hook_details.add_row(&settings_details_row(
        "Root helper",
        "/usr/local/libexec/thunderman-sleep-helper",
    ));
    sleep_hook_details.add_row(&settings_details_row(
        "Systemd drop-in",
        "/etc/systemd/system/systemd-suspend.service.d/50-thunderman-egpu.conf",
    ));
    sleep_hook_details.add_row(&settings_details_row(
        "Behavior",
        "Safely disconnects the eGPU before deep sleep; Thunderbolt re-enumerates it on resume. Suspend is refused if the GPU is busy or a display is attached.",
    ));
    sleep_group.add(&sleep_hook_details);
    page.append(&sleep_group);

    let about_group = group("About");
    let about_row = action_row("Thunderman");
    about_row.set_subtitle(&format!(
        "Version {} · MIT License · github.com/TonyRice/thunderman",
        env!("CARGO_PKG_VERSION")
    ));
    let about_button = gtk::Button::with_label("About");
    {
        let sender = sender.clone();
        about_button.connect_clicked(move |_| sender.input(Msg::About));
    }
    about_row.add_suffix(&about_button);
    about_group.add(&about_row);
    page.append(&about_group);

    SettingsParts {
        page: scroll_page(&page),
        autostart_switch,
        show_internal_switch,
        pause_lid_switch,
        auto_disconnect_switch,
        sleep_hook_details,
    }
}

fn build_diagnostics_page(
    sender: &ComponentSender<AppModel>,
) -> (gtk::ScrolledWindow, DiagnosticsParts) {
    let page = page_box();

    let system_group = group("System");
    let storage_row = action_row("NVMe controllers");
    let tb_row = action_row("Thunderbolt summary");
    let tools_row = action_row("Visibility & permissions");
    system_group.add(&storage_row);
    system_group.add(&tb_row);
    system_group.add(&tools_row);
    page.append(&system_group);

    let domain_box = gtk::Box::new(gtk::Orientation::Vertical, 18);
    domain_box.set_hexpand(true);
    page.append(&domain_box);

    let log_group = group("Activity log");
    let log_actions = action_row("Command log");
    let errors_only_button = gtk::ToggleButton::with_label("Errors only");
    errors_only_button.add_css_class("flat");
    let summary_button = gtk::Button::with_label("Copy summary");
    let copy_button = gtk::Button::with_label("Copy all");
    let clear_button = gtk::Button::with_label("Clear");
    log_actions.add_suffix(&errors_only_button);
    log_actions.add_suffix(&summary_button);
    log_actions.add_suffix(&copy_button);
    log_actions.add_suffix(&clear_button);
    log_group.add(&log_actions);

    {
        let sender = sender.clone();
        errors_only_button.connect_toggled(move |button| {
            sender.input(Msg::LogErrorsOnlyToggled(button.is_active()));
        });
    }
    {
        let storage = storage_row.clone();
        let tb = tb_row.clone();
        let tools = tools_row.clone();
        summary_button.connect_clicked(move |button| {
            let text = format!(
                "Thunderman {}\n\n{}\n{}\n\n{}\n{}\n\n{}\n{}\n",
                env!("CARGO_PKG_VERSION"),
                storage.title(),
                storage.subtitle().unwrap_or_default(),
                tb.title(),
                tb.subtitle().unwrap_or_default(),
                tools.title(),
                tools.subtitle().unwrap_or_default(),
            );
            button.clipboard().set_text(&text);
        });
    }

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
            domain_box,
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

    container.append(&section_heading("NVMe storage", devices.len()));
    for device in devices {
        let card = group(&nvme_display_name(device));
        card.set_description(Some(&escape_markup(&format!(
            "{} · {} · {}",
            if device.tb_attached {
                "Thunderbolt storage"
            } else {
                "Internal storage"
            },
            device.pci_bdf,
            format_size(device.size_bytes)
        ))));
        let badge = status_badge(
            if device.tb_attached {
                "Thunderbolt"
            } else {
                "Internal"
            },
            if device.tb_attached {
                "success"
            } else {
                "dim-label"
            },
        );
        card.set_header_suffix(Some(&badge));

        for block in &device.blocks {
            let row = action_row(&format!(
                "/dev/{} · {}",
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
                parts.push("swap device".to_owned());
            } else if !block.mountpoints.is_empty() {
                parts.push(format!("mounted at {}", block.mountpoints.join(", ")));
            } else {
                parts.push("not mounted".to_owned());
            }
            let crypt = block
                .dm_name
                .as_ref()
                .map(|_| sysfs::dm_is_crypt(&block.name))
                .unwrap_or(false);
            if let Some(dm_name) = &block.dm_name {
                parts.push(format!(
                    "{} {}",
                    if crypt { "LUKS" } else { "device-mapper" },
                    dm_name
                ));
            }
            if !block.holders.is_empty() {
                parts.push(format!("holders: {}", block.holders.join(", ")));
            }
            if !block.base {
                parts.push("holder".to_owned());
            }
            row.set_subtitle(&parts.join(" · "));
            let badge = if block.is_swap {
                Some(("Swap", "warning"))
            } else if crypt {
                Some(("LUKS", "warning"))
            } else if !block.mountpoints.is_empty() {
                Some(("Mounted", "success"))
            } else {
                None
            };
            if let Some((text, class)) = badge {
                let badge = status_badge(text, class);
                row.add_suffix(&badge);
            }
            card.add(&row);
        }

        let actions = action_row("Safe removal");
        if device.tb_attached {
            actions.set_subtitle(
                "Unmounts filesystems, flushes caches, and removes the PCIe device.",
            );
            let eject_button = gtk::Button::with_label("Safely eject");
            eject_button.add_css_class("suggested-action");
            eject_button.set_sensitive(!busy);
            let bdf = device.pci_bdf.clone();
            let sender = sender.clone();
            eject_button.connect_clicked(move |_| sender.input(Msg::EjectRequested(bdf.clone())));
            actions.add_suffix(&eject_button);
        } else {
            actions.set_subtitle("Only available for Thunderbolt-attached NVMe devices.");
        }
        card.add(&actions);

        let details = card_details_expander(
            "Technical details",
            "Controller, transport, and Thunderbolt path",
        );
        let info_row = action_row("Controller");
        let mut info = Vec::new();
        if !device.controller.trim().is_empty() {
            info.push(device.controller.trim().to_owned());
        }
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
        if device.tb_attached {
            info.push(format!(
                "root port {}",
                device.tb_root_port.as_deref().unwrap_or("unknown")
            ));
            if let Some(domain) = device.tb_domain.as_deref() {
                info.push(format!("domain {domain}"));
            }
        }
        if !device.tb_connected_names.is_empty() {
            info.push(format!("via {}", device.tb_connected_names.join(", ")));
        }
        info_row.set_subtitle(&if info.is_empty() {
            "No additional controller details".to_owned()
        } else {
            info.join(" · ")
        });
        details.add_row(&info_row);
        card.add(&details);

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

    container.append(&section_heading("eGPUs & display controllers", devices.len()));
    for device in devices {
        let card = group(&device.display_name());
        let mut description = vec![if device.tb_attached {
            "Thunderbolt eGPU".to_owned()
        } else {
            "Internal display controller".to_owned()
        }];
        if !device.vendor.trim().is_empty() {
            description.push(device.vendor.trim().to_owned());
        }
        description.push(device.pci_bdf.clone());
        card.set_description(Some(&escape_markup(&description.join(" · "))));
        let badge = status_badge(
            if device.tb_attached {
                "Thunderbolt"
            } else {
                "Internal"
            },
            if device.tb_attached {
                "success"
            } else {
                "dim-label"
            },
        );
        card.set_header_suffix(Some(&badge));

        if let Some(current_level) = &device.performance_level {
            let combo = adw::ComboRow::new();
            combo.set_use_markup(false);
            combo.set_title("Performance level");
            combo.set_subtitle("AMD DPM preset · Auto restores the driver default");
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
            displays_row.set_subtitle("No display connectors reported");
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
            let badge = status_badge("Display attached", "warning");
            displays_row.add_suffix(&badge);
        } else if !device.connectors.is_empty() {
            let badge = status_badge("Outputs idle", "dim-label");
            displays_row.add_suffix(&badge);
        }
        card.add(&displays_row);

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
                    "Checks display outputs and GPU users, then removes the GPU from the PCI bus.",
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
            actions.set_subtitle("Only available for Thunderbolt GPUs.");
        }
        card.add(&actions);

        let details = card_details_expander(
            "Technical details",
            "PCI functions, DRM devices, and connection path",
        );
        let connection_row = action_row("Connection");
        let connection_text = if device.tb_attached {
            format!(
                "Behind Thunderbolt root port {}{}",
                device.tb_root_port.as_deref().unwrap_or("unknown"),
                device
                    .tb_domain
                    .as_deref()
                    .map(|domain| format!(" ({domain})"))
                    .unwrap_or_default()
            )
        } else {
            "Internal or non-Thunderbolt display controller".to_owned()
        };
        connection_row.set_subtitle(&connection_text);
        details.add_row(&connection_row);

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
        details.add_row(&functions_row);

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
            details.add_row(&drm_row);
        }
        card.add(&details);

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

    container.append(&section_heading("Thunderbolt peripherals", devices.len()));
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
        if !identity.is_empty() {
            card.set_description(Some(&escape_markup(&identity.join(" · "))));
        }
        let (badge_text, badge_class) = if device.connected {
            match device.authorized {
                Some(false) => ("Not authorized", "warning"),
                _ => ("Connected", "success"),
            }
        } else {
            ("Stored · disconnected", "dim-label")
        };
        let badge = status_badge(badge_text, badge_class);
        card.set_header_suffix(Some(&badge));

        let status_row = action_row("Status");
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
                    "Tears down the PCIe tunnel after safely ejecting storage."
                } else {
                    "Not supported by this host controller; use the device-specific eject or disconnect actions."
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

        let details = card_details_expander("Technical details", "UUID and sysfs device name");
        let identity_row = action_row("Identity");
        identity_row.set_subtitle(&format!(
            "UUID {} · sysfs {}",
            if device.uuid.is_empty() {
                "unknown"
            } else {
                &device.uuid
            },
            device.sysfs_name.as_deref().unwrap_or("—")
        ));
        details.add_row(&identity_row);
        card.add(&details);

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

fn section_heading(title: &str, count: usize) -> gtk::Label {
    let label = gtk::Label::new(Some(&format!("{title} · {count}")));
    label.set_xalign(0.0);
    label.add_css_class("heading");
    label.set_margin_start(6);
    label.set_margin_end(6);
    label.set_margin_top(6);
    label
}

fn status_badge(text: &str, class: &str) -> gtk::Label {
    let badge = gtk::Label::new(Some(text));
    badge.add_css_class("caption");
    badge.add_css_class(class);
    badge
}

fn card_details_expander(title: &str, subtitle: &str) -> adw::ExpanderRow {
    let details = adw::ExpanderRow::new();
    details.set_use_markup(false);
    details.set_title(title);
    details.set_subtitle(subtitle);
    details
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
