use crate::exec::{result_output, run_spec, CmdResult, CmdSpec};
use crate::privileged::{self, HelperRequest, HelperResponse};
use crate::settings::{self, Settings};
use crate::sleep_hook;
use crate::startup;
use crate::sysfs::{self, NvmeDevice, PcieDisplayDevice, Snapshot};
use crate::tray::{self, ThunderTray, TrayStatus};
use crate::ui::devices::{
    build_devices_page, rebuild_domains, rebuild_nvme_cards, rebuild_pcie_displays,
    rebuild_tb_devices,
};
use crate::ui::diagnostics::build_diagnostics_page;
use crate::ui::settings::{build_settings_page, SettingsParts};
use crate::ui::widgets::{install_styles, nvme_display_name, tb_display_name, utc_time};

use relm4::adw;
use relm4::adw::prelude::*;
use relm4::gtk;
use relm4::gtk::gio::prelude::ActionMapExt;
use relm4::prelude::*;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::mpsc::{self, Sender as MpscSender};
use std::time::{Duration, Instant};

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

pub(crate) const GPU_PERFORMANCE_LEVELS: [(&str, &str); 8] = [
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
    SleepHookToggled(bool),
    ShowWindow(Option<String>),
    HideToTray,
    About,
    Notify(String),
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
    auto_disconnect_switch: adw::SwitchRow,
    sleep_hook_details: adw::ExpanderRow,
    syncing: Rc<Cell<bool>>,
    toast_overlay: adw::ToastOverlay,
    error_banner: adw::Banner,
    sleep_error_banner: adw::Banner,
    toast_sig: RefCell<Option<(String, bool)>>,
    sleep_error_sig: RefCell<Option<u64>>,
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
        install_styles();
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
        let sleep_error_banner = adw::Banner::new("");
        sleep_error_banner.set_revealed(false);
        sleep_error_banner.set_use_markup(false);
        sleep_error_banner.set_button_label(Some("Dismiss"));
        sleep_error_banner.connect_button_clicked(|banner| banner.set_revealed(false));

        let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        content.append(&error_banner);
        content.append(&sleep_error_banner);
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
            auto_disconnect_switch,
            sleep_hook_details,
            syncing,
            toast_overlay,
            error_banner,
            sleep_error_banner,
            toast_sig: RefCell::new(None),
            sleep_error_sig: RefCell::new(None),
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
                self.set_status("Cleared activity log.", false);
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
            Msg::SleepHookToggled(enabled) => {
                self.dispatch(
                    Action::SetSleepHook { enabled },
                    if enabled {
                        "Installing sleep eGPU hook (pkexec)…"
                    } else {
                        "Removing sleep eGPU hook (pkexec)…"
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
            Msg::Notify(message) => self.set_status(message, false),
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
        let auto_disconnect_installed = sleep_hook::is_installed();
        if widgets.auto_disconnect_switch.is_active() != auto_disconnect_installed {
            widgets
                .auto_disconnect_switch
                .set_active(auto_disconnect_installed);
        }
        widgets
            .auto_disconnect_switch
            .set_subtitle(if auto_disconnect_installed {
                "Installed · safely disconnects the eGPU before suspend or hibernate and restores it on wake."
            } else {
                "Off · installs a system hook so suspend and hibernate work with the eGPU connected."
            });
        widgets
            .sleep_hook_details
            .set_subtitle(if auto_disconnect_installed {
                "Installed · turn the switch off to remove the helper, drop-ins, and hook"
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
        let sleep_error = sleep_hook::read_error();
        let sleep_error_sig = sleep_error.as_ref().map(|(timestamp, _)| *timestamp);
        if *widgets.sleep_error_sig.borrow() != sleep_error_sig {
            *widgets.sleep_error_sig.borrow_mut() = sleep_error_sig;
            if let Some((_, message)) = sleep_error {
                let title = format!("Sleep refused: {message}");
                let toast = adw::Toast::new(&title);
                toast.set_timeout(8);
                widgets.toast_overlay.add_toast(toast);
                widgets.sleep_error_banner.set_title(&title);
                widgets.sleep_error_banner.set_revealed(true);
            } else {
                widgets.sleep_error_banner.set_revealed(false);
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
