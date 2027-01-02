use crate::app::{AppModel, Msg};
use crate::startup;
use crate::ui::widgets::{action_row, group, icon_button, icon_row, page_box, row_icon, scroll_page};

use relm4::adw;
use relm4::adw::prelude::*;
use relm4::gtk;
use relm4::prelude::*;

use std::cell::Cell;
use std::rc::Rc;

pub(crate) struct SettingsParts {
    pub(crate) page: gtk::ScrolledWindow,
    pub(crate) autostart_switch: adw::SwitchRow,
    pub(crate) show_internal_switch: adw::SwitchRow,
    pub(crate) auto_disconnect_switch: adw::SwitchRow,
    pub(crate) sleep_hook_details: adw::ExpanderRow,
}

fn settings_details_row(title: &str, subtitle: &str) -> adw::ActionRow {
    let row = action_row(title);
    row.set_subtitle(subtitle);
    row
}

pub(crate) fn build_settings_page(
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
    autostart_switch.add_prefix(&row_icon("system-run-symbolic"));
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
    startup_details.add_prefix(&row_icon("emblem-system-symbolic"));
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
    show_internal_switch.add_prefix(&row_icon("drive-harddisk-symbolic"));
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
    let auto_disconnect_switch = adw::SwitchRow::new();
    auto_disconnect_switch.set_use_markup(false);
    auto_disconnect_switch.set_title("Disconnect eGPU before sleep");
    auto_disconnect_switch.set_subtitle(
        "Off · installs a system hook so suspend and hibernate work with the eGPU connected.",
    );
    auto_disconnect_switch.add_prefix(&row_icon("weather-clear-night-symbolic"));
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
    sleep_hook_details.set_title("Sleep hook details");
    sleep_hook_details.set_subtitle("Not installed · requires administrator authentication");
    sleep_hook_details.add_prefix(&row_icon("emblem-system-symbolic"));
    sleep_hook_details.add_row(&settings_details_row(
        "Root helper",
        "/usr/local/libexec/thunderman-sleep-helper",
    ));
    sleep_hook_details.add_row(&settings_details_row(
        "Systemd drop-ins",
        "/etc/systemd/system/systemd-{suspend,hibernate,hybrid-sleep,suspend-then-hibernate}.service.d/50-thunderman-egpu.conf",
    ));
    sleep_hook_details.add_row(&settings_details_row(
        "Hibernate phase",
        "/etc/systemd/system-sleep/50-thunderman-egpu · handles the later hibernate stage of suspend-then-hibernate",
    ));
    sleep_hook_details.add_row(&settings_details_row(
        "Behavior",
        "Safely disconnects the eGPU before suspend or hibernate; Thunderbolt re-enumerates it on resume. Direct sleep actions are refused if the GPU is busy or a display is attached.",
    ));
    sleep_group.add(&sleep_hook_details);
    page.append(&sleep_group);

    let about_group = group("About");
    let about_row = icon_row("Thunderman", "help-about-symbolic");
    about_row.set_subtitle(&format!(
        "Version {} · MIT License · github.com/TonyRice/thunderman",
        env!("CARGO_PKG_VERSION")
    ));
    let about_button = icon_button("About", "help-about-symbolic");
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
        auto_disconnect_switch,
        sleep_hook_details,
    }
}
