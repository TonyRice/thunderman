use crate::app::{AppModel, GPU_PERFORMANCE_LEVELS, Msg};
use crate::sysfs::{self, NvmeDevice, PcieDisplayDevice, TbPeripheral};
use crate::ui::widgets::{
    action_row, card_details_expander, escape_markup, format_size, group, icon_button, icon_row,
    icon_tile, nvme_display_name, page_box, row_icon, scroll_page, section_heading, status_badge,
    tb_display_name,
};

use relm4::adw;
use relm4::adw::prelude::*;
use relm4::gtk;
use relm4::prelude::*;

pub(crate) fn build_devices_page() -> (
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
    summary_row.add_prefix(&icon_tile("thunderbolt-symbolic"));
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

pub(crate) fn rebuild_domains(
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
            let row = icon_row(&domain.name, "network-wired-symbolic");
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
            let badge = status_badge(
                if domain.iommu_dma_protection {
                    "IOMMU protected"
                } else {
                    "No IOMMU"
                },
                if domain.iommu_dma_protection {
                    "success"
                } else {
                    "warning"
                },
            );
            row.add_suffix(&badge);
            group.add(&row);
        }
    }
    container.append(&group);
}

pub(crate) fn rebuild_nvme_cards(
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
                "accent"
            } else {
                "neutral"
            },
        );
        card.set_header_suffix(Some(&badge));

        for block in &device.blocks {
            let row = icon_row(
                &format!("/dev/{} · {}", block.name, format_size(block.size_bytes)),
                "drive-harddisk-symbolic",
            );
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

        let actions = icon_row("Safe removal", "media-eject-symbolic");
        if device.tb_attached {
            actions.set_subtitle(
                "Unmounts filesystems, flushes caches, and removes the PCIe device.",
            );
            let eject_button = icon_button("Safely eject", "media-eject-symbolic");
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

pub(crate) fn rebuild_pcie_displays(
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
                "accent"
            } else {
                "neutral"
            },
        );
        card.set_header_suffix(Some(&badge));

        if let Some(current_level) = &device.performance_level {
            let combo = adw::ComboRow::new();
            combo.set_use_markup(false);
            combo.set_title("Performance level");
            combo.set_subtitle("AMD DPM preset · Auto restores the driver default");
            combo.add_prefix(&row_icon("power-profile-performance-symbolic"));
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

        let displays_row = icon_row("Display outputs", "video-display-symbolic");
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
            let badge = status_badge("Outputs idle", "neutral");
            displays_row.add_suffix(&badge);
        }
        card.add(&displays_row);

        let actions = icon_row("Safe disconnect", "media-eject-symbolic");
        if device.tb_attached {
            let button = icon_button("Safely disconnect GPU", "media-eject-symbolic");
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

pub(crate) fn rebuild_tb_devices(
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
            ("Stored · disconnected", "neutral")
        };
        let badge = status_badge(badge_text, badge_class);
        card.set_header_suffix(Some(&badge));

        let status_row = icon_row("Status", "network-wired-symbolic");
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
            let actions = icon_row("Actions", "object-select-symbolic");
            if device.connected && device.authorized == Some(false) {
                actions.set_subtitle("Authorize this device to create its PCIe tunnels.");
                let button = icon_button("Authorize", "object-select-symbolic");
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
                let button = icon_button("Deauthorize", "process-stop-symbolic");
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
            let actions = icon_row("Stored device", "user-trash-symbolic");
            actions.set_subtitle("Remove this stored authorization from the bolt database.");
            let button = icon_button("Forget", "user-trash-symbolic");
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
