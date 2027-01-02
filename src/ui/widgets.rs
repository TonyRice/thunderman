use crate::sysfs::{NvmeDevice, TbPeripheral};
use relm4::adw;
use relm4::adw::prelude::*;
use relm4::gtk;

use std::time::{SystemTime, UNIX_EPOCH};

pub(crate) fn install_styles() {
    let provider = gtk::CssProvider::new();
    provider.load_from_string(include_str!("style.css"));
    if let Some(display) = gtk::gdk::Display::default() {
        gtk::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }
}

pub(crate) fn nvme_display_name(device: &NvmeDevice) -> String {
    device.display_name()
}

pub(crate) fn tb_display_name(device: &TbPeripheral) -> String {
    device.display_name()
}

pub(crate) fn format_size(bytes: u64) -> String {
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

pub(crate) fn section_heading(title: &str, count: usize) -> gtk::Label {
    let label = gtk::Label::new(Some(&format!("{title} · {count}")));
    label.set_xalign(0.0);
    label.add_css_class("heading");
    label.set_margin_start(6);
    label.set_margin_end(6);
    label.set_margin_top(6);
    label
}

pub(crate) fn status_badge(text: &str, class: &str) -> gtk::Label {
    let badge = gtk::Label::new(Some(text));
    badge.add_css_class("status-pill");
    badge.add_css_class(class);
    badge.set_valign(gtk::Align::Center);
    badge
}

pub(crate) fn row_icon(icon_name: &str) -> gtk::Image {
    let icon = gtk::Image::from_icon_name(icon_name);
    icon.add_css_class("row-icon");
    icon
}

pub(crate) fn icon_tile(icon_name: &str) -> gtk::Box {
    let tile = gtk::Box::new(gtk::Orientation::Vertical, 0);
    tile.add_css_class("icon-tile");
    tile.set_halign(gtk::Align::Center);
    tile.set_valign(gtk::Align::Center);
    let icon = gtk::Image::from_icon_name(icon_name);
    icon.set_pixel_size(20);
    tile.append(&icon);
    tile
}

pub(crate) fn icon_button(label: &str, icon_name: &str) -> gtk::Button {
    let button = gtk::Button::new();
    let content = adw::ButtonContent::new();
    content.set_icon_name(icon_name);
    content.set_label(label);
    button.set_child(Some(&content));
    button
}

pub(crate) fn card_details_expander(title: &str, subtitle: &str) -> adw::ExpanderRow {
    let details = adw::ExpanderRow::new();
    details.set_use_markup(false);
    details.set_title(title);
    details.set_subtitle(subtitle);
    details.add_prefix(&row_icon("emblem-system-symbolic"));
    details
}

pub(crate) fn group(title: &str) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::new();
    group.set_title(&escape_markup(title));
    group
}

pub(crate) fn escape_markup(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

pub(crate) fn action_row(title: &str) -> adw::ActionRow {
    let row = adw::ActionRow::new();
    row.set_use_markup(false);
    row.set_title(title);
    row
}

pub(crate) fn icon_row(title: &str, icon_name: &str) -> adw::ActionRow {
    let row = action_row(title);
    row.add_prefix(&row_icon(icon_name));
    row
}

pub(crate) fn scroll_page(content: &gtk::Box) -> gtk::ScrolledWindow {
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

pub(crate) fn page_box() -> gtk::Box {
    let page = gtk::Box::new(gtk::Orientation::Vertical, 18);
    page.set_margin_top(18);
    page.set_margin_bottom(24);
    page.set_margin_start(18);
    page.set_margin_end(18);
    page.set_hexpand(true);
    page
}

pub(crate) fn utc_time() -> String {
    utc_timestamp(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_secs())
            .unwrap_or(0),
    )
}

pub(crate) fn utc_timestamp(unix: u64) -> String {
    let seconds = unix % 86_400;
    format!(
        "{:02}:{:02}:{:02}Z",
        seconds / 3600,
        (seconds % 3600) / 60,
        seconds % 60
    )
}
