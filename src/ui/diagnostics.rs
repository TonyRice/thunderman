use crate::app::{AppModel, Msg};
use crate::ui::widgets::{group, icon_button, icon_row, page_box, scroll_page};

use relm4::adw;
use relm4::adw::prelude::*;
use relm4::gtk;
use relm4::prelude::*;

pub(crate) struct DiagnosticsParts {
    pub(crate) storage_row: adw::ActionRow,
    pub(crate) tb_row: adw::ActionRow,
    pub(crate) tools_row: adw::ActionRow,
    pub(crate) domain_box: gtk::Box,
    pub(crate) log_view: gtk::TextView,
    pub(crate) log_buffer: gtk::TextBuffer,
}

pub(crate) fn build_diagnostics_page(
    sender: &ComponentSender<AppModel>,
) -> (gtk::ScrolledWindow, DiagnosticsParts) {
    let page = page_box();

    let system_group = group("System");
    let storage_row = icon_row("NVMe controllers", "drive-harddisk-symbolic");
    let tb_row = icon_row("Thunderbolt summary", "thunderbolt-symbolic");
    let tools_row = icon_row("Visibility & permissions", "system-users-symbolic");
    system_group.add(&storage_row);
    system_group.add(&tb_row);
    system_group.add(&tools_row);
    page.append(&system_group);

    let domain_box = gtk::Box::new(gtk::Orientation::Vertical, 18);
    domain_box.set_hexpand(true);
    page.append(&domain_box);

    let log_group = group("Activity log");
    let log_actions = icon_row("Command log", "utilities-terminal-symbolic");
    let errors_only_button = gtk::ToggleButton::with_label("Errors only");
    errors_only_button.add_css_class("flat");
    let summary_button = icon_button("Copy summary", "edit-copy-symbolic");
    let copy_button = icon_button("Copy all", "edit-copy-symbolic");
    let clear_button = icon_button("Clear", "user-trash-symbolic");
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
        let sender = sender.clone();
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
            sender.input(Msg::Notify("Copied diagnostics summary to clipboard.".to_owned()));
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
        let sender = sender.clone();
        let buffer = log_buffer.clone();
        copy_button.connect_clicked(move |button| {
            let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), false);
            button.clipboard().set_text(&text);
            sender.input(Msg::Notify("Copied activity log to clipboard.".to_owned()));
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
