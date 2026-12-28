use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

pub const TB_DEVICES: &str = "/sys/bus/thunderbolt/devices";
pub const PCI_DEVICES: &str = "/sys/bus/pci/devices";
pub const BLOCK_CLASS: &str = "/sys/class/block";
pub const NVME_CLASS: &str = "/sys/class/nvme";

fn read_trim(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.trim().to_owned())
}

fn read_attr(dir: &Path, name: &str) -> String {
    read_trim(&dir.join(name)).unwrap_or_default()
}

fn dirty_flag(path: &Path) -> bool {
    read_trim(path)
        .map(|v| matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"))
        .unwrap_or(false)
}

pub fn is_bdf(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() != 12 {
        return false;
    }
    bytes[4] == b':'
        && bytes[7] == b':'
        && bytes[10] == b'.'
        && bytes[..4].iter().all(u8::is_ascii_hexdigit)
        && bytes[5..7].iter().all(u8::is_ascii_hexdigit)
        && bytes[8..10].iter().all(u8::is_ascii_hexdigit)
        && bytes[11].is_ascii_hexdigit()
}

pub fn extract_bdf(path: &Path) -> Option<String> {
    path.components().rev().find_map(|component| {
        let text = component.as_os_str().to_string_lossy();
        if is_bdf(&text) {
            Some(text.into_owned())
        } else {
            None
        }
    })
}

pub fn is_uuid_like(value: &str) -> bool {
    let value = value.trim();
    value.len() == 36
        && value.chars().filter(|ch| *ch == '-').count() == 4
        && value.chars().all(|ch| ch.is_ascii_hexdigit() || ch == '-')
}

pub fn is_tb_sysfs_name(name: &str) -> bool {
    let Some((domain, rest)) = name.split_once('-') else {
        return false;
    };
    if domain.is_empty() || !domain.chars().all(|ch| ch.is_ascii_digit()) {
        return false;
    }
    let (main, suffix) = match rest.split_once('.') {
        Some((main, suffix)) => (main, Some(suffix)),
        None => (rest, None),
    };
    if main.is_empty() || !main.chars().all(|ch| ch.is_ascii_digit()) {
        return false;
    }
    match suffix {
        Some(suffix) => {
            !suffix.is_empty() && suffix.chars().all(|ch| ch.is_ascii_digit())
        }
        None => true,
    }
}

pub fn is_tb_peripheral_sysfs_name(name: &str) -> bool {
    if !is_tb_sysfs_name(name) {
        return false;
    }
    let Some((_, rest)) = name.split_once('-') else {
        return false;
    };
    let main = rest.split('.').next().unwrap_or_default();
    main != "0"
}

fn power_resources(bdf: &str) -> Vec<String> {
    let dir = Path::new(PCI_DEVICES)
        .join(bdf)
        .join("firmware_node")
        .join("power_resources_D0");
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut resources: Vec<String> = entries
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    resources.sort();
    resources.dedup();
    resources
}

fn udev_pci_field(bdf: &str, key: &str) -> String {
    let content = fs::read_to_string(format!("/run/udev/data/+pci:{bdf}")).unwrap_or_default();
    let prefix = format!("E:{key}=");
    for line in content.lines() {
        if let Some(value) = line.strip_prefix(&prefix) {
            return value.to_owned();
        }
    }
    String::new()
}

fn udev_pci_model(bdf: &str) -> String {
    udev_pci_field(bdf, "ID_MODEL_FROM_DATABASE")
}

fn udev_pci_vendor(bdf: &str) -> String {
    udev_pci_field(bdf, "ID_VENDOR_FROM_DATABASE")
}

fn pci_driver_name(dir: &Path) -> String {
    fs::read_link(dir.join("driver"))
        .ok()
        .and_then(|target| target.file_name().map(|name| name.to_string_lossy().into_owned()))
        .unwrap_or_default()
}

fn pci_model_mentions_thunderbolt(bdf: &str) -> bool {
    let model = udev_pci_model(bdf).to_ascii_lowercase();
    model.contains("thunderbolt") || model.contains("usb4")
}

#[derive(Clone, Debug, Default)]
pub struct TbDomain {
    pub name: String,
    pub nhi_bdf: String,
    pub security: String,
    pub deauthorization: bool,
    pub iommu_dma_protection: bool,
    pub root_ports: Vec<String>,
    resources: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct TbTopology {
    pub domains: Vec<TbDomain>,
    pub root_ports: HashMap<String, String>,
    pub tb_root_ports: HashSet<String>,
}

impl TbTopology {
    pub fn root_port_for_pci_path(&self, path: &Path) -> Option<String> {
        path.components().find_map(|component| {
            let text = component.as_os_str().to_string_lossy();
            if self.root_ports.contains_key(text.as_ref()) || self.tb_root_ports.contains(text.as_ref())
            {
                Some(text.into_owned())
            } else {
                None
            }
        })
    }

    pub fn is_tb_pci_path(&self, path: &Path) -> bool {
        self.root_port_for_pci_path(path).is_some()
    }
}

pub fn discover_topology() -> TbTopology {
    let mut domains = Vec::new();
    if let Ok(entries) = fs::read_dir(TB_DEVICES) {
        let mut names: Vec<String> = entries
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| {
                name.strip_prefix("domain")
                    .map(|rest| !rest.is_empty() && rest.chars().all(|ch| ch.is_ascii_digit()))
                    .unwrap_or(false)
            })
            .collect();
        names.sort();
        for name in names {
            let link = Path::new(TB_DEVICES).join(&name);
            let real = fs::canonicalize(&link).unwrap_or(link);
            let nhi_bdf = extract_bdf(&real).unwrap_or_default();
            let resources = if nhi_bdf.is_empty() {
                Vec::new()
            } else {
                power_resources(&nhi_bdf)
            };
            let security = read_attr(&real, "security");
            let deauthorization = dirty_flag(&real.join("deauthorization"));
            let iommu_dma_protection = dirty_flag(&real.join("iommu_dma_protection"));
            domains.push(TbDomain {
                name,
                nhi_bdf,
                security,
                deauthorization,
                iommu_dma_protection,
                root_ports: Vec::new(),
                resources,
            });
        }
    }

    let mut root_ports = HashMap::new();
    let mut tb_root_ports = HashSet::new();

    if let Ok(entries) = fs::read_dir(PCI_DEVICES) {
        for entry in entries.flatten() {
            let bdf = entry.file_name().to_string_lossy().into_owned();
            if !is_bdf(&bdf) {
                continue;
            }
            let dir = entry.path();
            let class = read_attr(&dir, "class");
            if !class.eq_ignore_ascii_case("0x060400") {
                continue;
            }
            let resources = power_resources(&bdf);
            let mut mapped = None;
            if !resources.is_empty() && !domains.is_empty() {
                for (index, domain) in domains.iter().enumerate() {
                    if domain.resources.is_empty() {
                        continue;
                    }
                    let has_unique_resource = resources.iter().any(|resource| {
                        domain.resources.contains(resource)
                            && domains
                                .iter()
                                .enumerate()
                                .filter(|(other_idx, other)| {
                                    *other_idx != index && other.resources.contains(resource)
                                })
                                .count()
                                == 0
                    });
                    if has_unique_resource {
                        mapped = Some(domain.name.clone());
                        break;
                    }
                }
            }
            if let Some(domain) = mapped {
                root_ports.insert(bdf.clone(), domain);
                tb_root_ports.insert(bdf);
            } else if pci_model_mentions_thunderbolt(&bdf) {
                tb_root_ports.insert(bdf);
            }
        }
    }

    for domain in &mut domains {
        let mut ports: Vec<String> = tb_root_ports
            .iter()
            .filter(|port| root_ports.get(*port) == Some(&domain.name))
            .cloned()
            .collect();
        ports.sort();
        domain.root_ports = ports;
    }

    TbTopology {
        domains,
        root_ports,
        tb_root_ports,
    }
}

#[derive(Clone, Debug, Default)]
pub struct BlockInfo {
    pub name: String,
    pub size_bytes: u64,
    pub kind: String,
    pub real_path: PathBuf,
    pub fstype: String,
    pub label: String,
    pub mountpoints: Vec<String>,
    pub is_swap: bool,
    pub holders: Vec<String>,
    pub dm_name: Option<String>,
    pub base: bool,
}

impl BlockInfo {
    pub fn is_partition(&self) -> bool {
        self.kind == "partition"
    }
}

fn unescape_mountinfo(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = String::new();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\\'
            && index + 3 < bytes.len()
            && bytes[index + 1..index + 4]
                .iter()
                .all(|byte| (b'0'..=b'7').contains(byte))
        {
            let number = ((bytes[index + 1] - b'0') as u32) * 64
                + ((bytes[index + 2] - b'0') as u32) * 8
                + ((bytes[index + 3] - b'0') as u32);
            out.push(char::from_u32(number).unwrap_or('\u{fffd}'));
            index += 4;
            continue;
        }
        let Some(ch) = value[index..].chars().next() else {
            break;
        };
        out.push(ch);
        index += ch.len_utf8();
    }
    out
}

pub fn mounts_by_block() -> HashMap<String, Vec<String>> {
    let mut mounts: HashMap<String, Vec<String>> = HashMap::new();
    let content = fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    for line in content.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 5 {
            continue;
        }
        let majmin = fields[2];
        let mountpoint = unescape_mountinfo(fields[4]);
        let link = PathBuf::from("/sys/dev/block").join(majmin);
        let Ok(target) = fs::read_link(&link) else {
            continue;
        };
        let Some(name) = target
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
        else {
            continue;
        };
        mounts.entry(name).or_default().push(mountpoint);
    }
    mounts
}

#[derive(Clone, Debug, Default)]
pub struct SwapEntry {
    pub path: String,
    pub block: Option<String>,
    pub is_file: bool,
}

pub fn active_swaps() -> Vec<SwapEntry> {
    let content = fs::read_to_string("/proc/swaps").unwrap_or_default();
    let mut swaps = Vec::new();
    for line in content.lines().skip(1) {
        let Some(path) = line.split_whitespace().next() else {
            continue;
        };
        if path.starts_with("/dev/") {
            let block = fs::canonicalize(path)
                .ok()
                .and_then(|real| real.file_name().map(|name| name.to_string_lossy().into_owned()));
            swaps.push(SwapEntry {
                path: path.to_owned(),
                block,
                is_file: false,
            });
        } else {
            swaps.push(SwapEntry {
                path: path.to_owned(),
                block: None,
                is_file: true,
            });
        }
    }
    swaps
}

pub fn holders_of(name: &str) -> Vec<String> {
    let dir = Path::new(BLOCK_CLASS).join(name).join("holders");
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut holders: Vec<String> = entries
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    holders.sort();
    holders
}

pub fn dm_name_of(name: &str) -> Option<String> {
    read_trim(&Path::new(BLOCK_CLASS).join(name).join("dm/name"))
}

pub fn dm_is_crypt(name: &str) -> bool {
    read_trim(&Path::new(BLOCK_CLASS).join(name).join("dm/uuid"))
        .map(|uuid| uuid.starts_with("CRYPT-"))
        .unwrap_or(false)
}

fn udev_fs_info(dev: &str) -> (String, String) {
    if dev.is_empty() {
        return (String::new(), String::new());
    }
    let content = fs::read_to_string(format!("/run/udev/data/b{dev}")).unwrap_or_default();
    let mut fstype = String::new();
    let mut label = String::new();
    for line in content.lines() {
        if let Some(value) = line.strip_prefix("E:ID_FS_TYPE=") {
            fstype = value.to_owned();
        } else if let Some(value) = line.strip_prefix("E:ID_FS_LABEL=") {
            label = value.to_owned();
        }
    }
    (fstype, label)
}

pub fn all_blocks() -> BTreeMap<String, BlockInfo> {
    let mounts = mounts_by_block();
    let swap_blocks: HashSet<String> = active_swaps()
        .into_iter()
        .filter_map(|entry| entry.block)
        .collect();
    let mut blocks = BTreeMap::new();
    let Ok(entries) = fs::read_dir(BLOCK_CLASS) else {
        return blocks;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let block_dir = Path::new(BLOCK_CLASS).join(&name);
        let real_path = fs::canonicalize(&block_dir).unwrap_or_else(|_| block_dir.clone());
        let dev = read_attr(&block_dir, "dev");
        let size_bytes = read_attr(&block_dir, "size")
            .parse::<u64>()
            .unwrap_or(0)
            .saturating_mul(512);
        let is_partition = block_dir.join("partition").exists();
        let kind = if name.starts_with("dm-") {
            "dm"
        } else if name.starts_with("md") {
            "md"
        } else if is_partition {
            "partition"
        } else {
            "disk"
        };
        let (fstype, label) = udev_fs_info(&dev);
        let holders = holders_of(&name);
        let mountpoints = mounts.get(&name).cloned().unwrap_or_default();
        let is_swap = swap_blocks.contains(&name);
        let dm_name = if kind == "dm" {
            read_trim(&block_dir.join("dm/name"))
        } else {
            None
        };
        blocks.insert(
            name.clone(),
            BlockInfo {
                name,
                size_bytes,
                kind: kind.to_owned(),
                real_path,
                fstype,
                label,
                mountpoints,
                is_swap,
                holders,
                dm_name,
                base: false,
            },
        );
    }
    blocks
}

pub fn collect_device_blocks(
    blocks: &BTreeMap<String, BlockInfo>,
    base: &[String],
) -> BTreeSet<String> {
    let mut names: BTreeSet<String> = base.iter().cloned().collect();
    loop {
        let mut changed = false;
        let current: Vec<String> = names.iter().cloned().collect();
        for name in current {
            let Some(info) = blocks.get(&name) else {
                continue;
            };
            for holder in &info.holders {
                if names.insert(holder.clone()) {
                    changed = true;
                }
            }
            for (other_name, other) in blocks {
                if other.real_path.starts_with(&info.real_path)
                    && names.insert(other_name.clone())
                {
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
    names
}

#[derive(Clone, Debug, Default)]
pub struct NvmeDevice {
    pub controller: String,
    pub pci_bdf: String,
    pub model: String,
    pub serial: String,
    pub firmware: String,
    pub state: String,
    pub transport: String,
    pub size_bytes: u64,
    pub blocks: Vec<BlockInfo>,
    pub mounts: Vec<String>,
    pub swaps: Vec<String>,
    pub holders: Vec<String>,
    pub tb_attached: bool,
    pub tb_domain: Option<String>,
    pub tb_root_port: Option<String>,
    pub tb_connected_names: Vec<String>,
}

fn tb_names_for_domain(domain: &str) -> Vec<String> {
    let prefix = domain.strip_prefix("domain").unwrap_or_default();
    let mut names = Vec::new();
    if let Ok(entries) = fs::read_dir(TB_DEVICES) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !is_tb_peripheral_sysfs_name(&name) {
                continue;
            }
            let Some((device_domain, _)) = name.split_once('-') else {
                continue;
            };
            if device_domain != prefix {
                continue;
            }
            let dir = entry.path();
            if !dir.join("authorized").exists() {
                continue;
            }
            let vendor = read_attr(&dir, "vendor_name");
            let device = read_attr(&dir, "device_name");
            let label = match (vendor.is_empty(), device.is_empty()) {
                (false, false) => {
                    if device.to_ascii_lowercase().contains(&vendor.to_ascii_lowercase()) {
                        device
                    } else {
                        format!("{vendor} {device}")
                    }
                }
                (false, true) => vendor,
                (true, false) => device,
                (true, true) => name.clone(),
            };
            names.push(label);
        }
    }
    names.sort();
    names.dedup();
    names
}

fn discover_nvme(
    topology: &TbTopology,
    blocks: &BTreeMap<String, BlockInfo>,
) -> Vec<NvmeDevice> {
    let mut controllers: Vec<String> = fs::read_dir(NVME_CLASS)
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    controllers.sort();

    let mut devices = Vec::new();
    for controller in controllers {
        let ctrl_dir = Path::new(NVME_CLASS).join(&controller);
        let ctrl_real = fs::canonicalize(&ctrl_dir).unwrap_or_else(|_| ctrl_dir.clone());
        let pci_bdf = extract_bdf(&ctrl_real).unwrap_or_default();
        if pci_bdf.is_empty() {
            continue;
        }

        let base_names: Vec<String> = blocks
            .values()
            .filter(|block| block.real_path.starts_with(&ctrl_real))
            .map(|block| block.name.clone())
            .collect();
        let mut base_sorted = base_names.clone();
        base_sorted.sort();
        let all_names = collect_device_blocks(blocks, &base_sorted);
        let base_set: BTreeSet<String> = base_sorted.iter().cloned().collect();
        let mut holder_names: Vec<String> = all_names
            .iter()
            .filter(|name| !base_set.contains(*name))
            .cloned()
            .collect();
        holder_names.sort();

        let mut out_blocks = Vec::new();
        for name in &base_sorted {
            if let Some(info) = blocks.get(name) {
                let mut info = info.clone();
                info.base = true;
                out_blocks.push(info);
            }
        }
        for name in &holder_names {
            if let Some(info) = blocks.get(name) {
                let mut info = info.clone();
                info.base = false;
                out_blocks.push(info);
            }
        }

        let mut mount_set = BTreeSet::new();
        let mut swap_set = BTreeSet::new();
        for block in &out_blocks {
            for mountpoint in &block.mountpoints {
                mount_set.insert(mountpoint.clone());
            }
            if block.is_swap {
                swap_set.insert(block.name.clone());
            }
        }

        let size_bytes = {
            let disks: u64 = out_blocks
                .iter()
                .filter(|block| block.base && !block.is_partition())
                .map(|block| block.size_bytes)
                .sum();
            if disks > 0 {
                disks
            } else {
                out_blocks
                    .iter()
                    .filter(|block| block.base)
                    .map(|block| block.size_bytes)
                    .sum()
            }
        };

        let root_port = topology.root_port_for_pci_path(&ctrl_real);
        let tb_attached = root_port.is_some();
        let tb_domain = root_port
            .as_ref()
            .and_then(|port| topology.root_ports.get(port).cloned());
        let tb_connected_names = tb_domain
            .as_deref()
            .map(tb_names_for_domain)
            .unwrap_or_default();

        devices.push(NvmeDevice {
            model: read_attr(&ctrl_dir, "model"),
            serial: read_attr(&ctrl_dir, "serial"),
            firmware: read_attr(&ctrl_dir, "firmware_rev"),
            state: read_attr(&ctrl_dir, "state"),
            transport: read_attr(&ctrl_dir, "transport"),
            controller,
            pci_bdf,
            size_bytes,
            blocks: out_blocks,
            mounts: mount_set.into_iter().collect(),
            swaps: swap_set.into_iter().collect(),
            holders: holder_names,
            tb_attached,
            tb_domain,
            tb_root_port: root_port,
            tb_connected_names,
        });
    }

    devices.sort_by(|left, right| {
        left.pci_bdf
            .cmp(&right.pci_bdf)
            .then_with(|| left.controller.cmp(&right.controller))
    });
    devices
}

#[derive(Clone, Debug, Default)]
pub struct TbPeripheral {
    pub sysfs_name: Option<String>,
    pub connected: bool,
    pub domain: String,
    pub uuid: String,
    pub name: String,
    pub vendor: String,
    pub kind: String,
    pub generation: String,
    pub authorized: Option<bool>,
    pub status: String,
    pub stored: bool,
    pub policy: String,
    pub deauthorization_supported: bool,
    pub security: String,
}

impl TbPeripheral {
    pub fn display_name(&self) -> String {
        let name = self.name.trim();
        let vendor = self.vendor.trim().trim_end_matches(',');
        match (vendor.is_empty(), name.is_empty()) {
            (false, false) => {
                if name
                    .to_ascii_lowercase()
                    .contains(&vendor.to_ascii_lowercase())
                {
                    name.to_owned()
                } else {
                    format!("{vendor} {name}")
                }
            }
            (false, true) => vendor.to_owned(),
            (true, false) => name.to_owned(),
            (true, true) => {
                if self.uuid.is_empty() {
                    "Thunderbolt device".to_owned()
                } else {
                    format!("Thunderbolt device {}", self.uuid)
                }
            }
        }
    }
}

#[derive(Clone, Debug, Default)]
struct BoltEntry {
    heading: String,
    uuid: String,
    name: String,
    vendor: String,
    kind: String,
    generation: String,
    status: String,
    policy: String,
}

fn parse_boltctl_list(text: &str) -> Vec<BoltEntry> {
    let mut entries = Vec::new();
    let mut current: Option<BoltEntry> = None;
    for raw in text.lines() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let heading = trimmed
            .strip_prefix("o ")
            .or_else(|| trimmed.strip_prefix("* "));
        if let Some(heading) = heading {
            if let Some(entry) = current.take() {
                if !entry.uuid.is_empty() {
                    entries.push(entry);
                }
            }
            current = Some(BoltEntry {
                heading: heading.trim().to_owned(),
                ..Default::default()
            });
            continue;
        }
        let Some(entry) = current.as_mut() else {
            continue;
        };
        let field = trimmed
            .strip_prefix("|- ")
            .or_else(|| trimmed.strip_prefix("`- "))
            .or_else(|| trimmed.strip_prefix("\\- "))
            .or_else(|| trimmed.strip_prefix("-- "));
        let Some(field) = field else {
            continue;
        };
        let Some((key, value)) = field.split_once(':') else {
            continue;
        };
        let value = value.trim().to_owned();
        match key.trim() {
            "uuid" => entry.uuid = value,
            "name" => entry.name = value,
            "vendor" => entry.vendor = value,
            "type" => entry.kind = value,
            "generation" => entry.generation = value,
            "status" => entry.status = value,
            "policy" => entry.policy = value,
            _ => {}
        }
    }
    if let Some(entry) = current {
        if !entry.uuid.is_empty() {
            entries.push(entry);
        }
    }
    entries
}

fn discover_tb_devices(
    topology: &TbTopology,
    bolt_text: Option<&str>,
) -> Vec<TbPeripheral> {
    let bolt_entries = bolt_text.map(parse_boltctl_list).unwrap_or_default();
    let mut matched = vec![false; bolt_entries.len()];
    let mut devices = Vec::new();

    let mut names: Vec<String> = fs::read_dir(TB_DEVICES)
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .filter(|name| is_tb_peripheral_sysfs_name(name))
                .collect()
        })
        .unwrap_or_default();
    names.sort();

    for name in names {
        let dir = Path::new(TB_DEVICES).join(&name);
        let authorized_path = dir.join("authorized");
        if !authorized_path.exists() {
            continue;
        }
        let authorized = read_trim(&authorized_path).map(|value| value == "1");
        let uuid_attr = read_attr(&dir, "uuid");
        let unique_id = read_attr(&dir, "unique_id");
        let lookup_uuid = if !uuid_attr.is_empty() {
            uuid_attr.clone()
        } else {
            unique_id.clone()
        };

        let bolt_index = bolt_entries.iter().enumerate().find_map(|(index, entry)| {
            if matched[index] || entry.uuid.is_empty() {
                return None;
            }
            let matches = entry.uuid.eq_ignore_ascii_case(&lookup_uuid)
                || (!unique_id.is_empty() && entry.uuid.eq_ignore_ascii_case(&unique_id))
                || (!uuid_attr.is_empty() && entry.uuid.eq_ignore_ascii_case(&uuid_attr));
            matches.then_some(index)
        });
        let bolt = bolt_index.map(|index| {
            matched[index] = true;
            bolt_entries[index].clone()
        });

        let domain_prefix = name.split('-').next().unwrap_or("0");
        let domain_name = format!("domain{domain_prefix}");
        let domain_info = topology.domains.iter().find(|domain| domain.name == domain_name);

        let sysfs_name = read_attr(&dir, "device_name");
        let sysfs_vendor = read_attr(&dir, "vendor_name");
        let sysfs_kind = read_attr(&dir, "type");
        let sysfs_generation = read_attr(&dir, "generation");

        let device_name = if !sysfs_name.is_empty() {
            sysfs_name
        } else {
            bolt.as_ref().map(|entry| entry.name.clone()).unwrap_or_default()
        };
        let vendor = if !sysfs_vendor.is_empty() {
            sysfs_vendor
        } else {
            bolt.as_ref().map(|entry| entry.vendor.clone()).unwrap_or_default()
        };
        let kind = if !sysfs_kind.is_empty() {
            sysfs_kind
        } else {
            bolt.as_ref()
                .map(|entry| entry.kind.clone())
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| "peripheral".to_owned())
        };
        let generation = if !sysfs_generation.is_empty() {
            sysfs_generation
        } else {
            bolt.as_ref()
                .map(|entry| entry.generation.clone())
                .unwrap_or_default()
        };
        let policy = bolt.as_ref().map(|entry| entry.policy.clone()).unwrap_or_default();
        let status = bolt.as_ref().map(|entry| entry.status.clone()).unwrap_or_default();
        let uuid = if !lookup_uuid.is_empty() {
            lookup_uuid
        } else {
            bolt.as_ref().map(|entry| entry.uuid.clone()).unwrap_or_default()
        };
        let stored = bolt_index.is_some() || !policy.is_empty();
        let status = if !status.is_empty() {
            status
        } else if authorized == Some(false) {
            "unauthorized".to_owned()
        } else {
            "connected".to_owned()
        };

        devices.push(TbPeripheral {
            sysfs_name: Some(name),
            connected: true,
            domain: domain_name,
            uuid,
            name: device_name,
            vendor,
            kind,
            generation,
            authorized,
            status,
            stored,
            policy,
            deauthorization_supported: domain_info
                .map(|domain| domain.deauthorization)
                .unwrap_or(false),
            security: domain_info
                .map(|domain| domain.security.clone())
                .unwrap_or_default(),
        });
    }

    for (index, entry) in bolt_entries.into_iter().enumerate() {
        if matched[index] || entry.uuid.is_empty() {
            continue;
        }
        if entry.kind.eq_ignore_ascii_case("domain") {
            continue;
        }
        let name = if !entry.name.is_empty() {
            entry.name
        } else {
            entry.heading
        };
        devices.push(TbPeripheral {
            sysfs_name: None,
            connected: false,
            domain: String::new(),
            uuid: entry.uuid,
            name,
            vendor: entry.vendor,
            kind: entry.kind,
            generation: entry.generation,
            authorized: None,
            status: if entry.status.is_empty() {
                "disconnected".to_owned()
            } else {
                entry.status
            },
            stored: true,
            policy: entry.policy,
            deauthorization_supported: false,
            security: String::new(),
        });
    }

    devices
}

#[derive(Clone, Debug, Default)]
pub struct PcieFunction {
    pub bdf: String,
    pub class: String,
    pub kind: String,
    pub driver: String,
}

#[derive(Clone, Debug, Default)]
pub struct DisplayConnector {
    pub name: String,
    pub status: String,
}

#[derive(Clone, Debug, Default)]
pub struct PcieDisplayDevice {
    pub pci_bdf: String,
    pub model: String,
    pub vendor: String,
    pub functions: Vec<PcieFunction>,
    pub tb_attached: bool,
    pub tb_domain: Option<String>,
    pub tb_root_port: Option<String>,
    pub cards: Vec<String>,
    pub render_nodes: Vec<String>,
    pub connectors: Vec<DisplayConnector>,
    pub performance_level: Option<String>,
}

impl NvmeDevice {
    pub fn display_name(&self) -> String {
        if self.model.trim().is_empty() {
            format!("NVMe {} ({})", self.controller, self.pci_bdf)
        } else {
            self.model.trim().to_owned()
        }
    }
}

impl PcieDisplayDevice {
    pub fn display_name(&self) -> String {
        let model = self.model.trim();
        if !model.is_empty() {
            model.to_owned()
        } else if !self.vendor.trim().is_empty() {
            format!("{} {}", self.vendor.trim(), self.pci_bdf)
        } else {
            format!("PCI display device {}", self.pci_bdf)
        }
    }

    pub fn connected_displays(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .connectors
            .iter()
            .filter(|connector| connector.status.eq_ignore_ascii_case("connected"))
            .map(|connector| connector.name.clone())
            .collect();
        names.sort();
        names
    }

    pub fn has_connected_display(&self) -> bool {
        !self.connected_displays().is_empty()
    }
}

fn pci_function_kind(class: &str) -> &'static str {
    let class = class.to_ascii_lowercase();
    if class.starts_with("0x03") {
        "GPU"
    } else if class == "0x040300" {
        "HDMI audio"
    } else if class.starts_with("0x04") {
        "Audio"
    } else if class.starts_with("0x06") {
        "PCI bridge"
    } else {
        "PCI function"
    }
}

fn discover_pcie_displays(topology: &TbTopology) -> Vec<PcieDisplayDevice> {
    let mut pci_entries: Vec<(String, String, PathBuf, PathBuf)> = Vec::new();
    if let Ok(entries) = fs::read_dir(PCI_DEVICES) {
        for entry in entries.flatten() {
            let bdf = entry.file_name().to_string_lossy().into_owned();
            if !is_bdf(&bdf) {
                continue;
            }
            let dir = entry.path();
            let real = fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
            let class = read_attr(&dir, "class");
            pci_entries.push((bdf, class, dir, real));
        }
    }
    pci_entries.sort_by(|left, right| left.0.cmp(&right.0));

    let mut slots: BTreeSet<String> = BTreeSet::new();
    for (bdf, class, _, _) in &pci_entries {
        if class.to_ascii_lowercase().starts_with("0x03") {
            if let Some((slot, _)) = bdf.rsplit_once('.') {
                slots.insert(slot.to_owned());
            }
        }
    }

    let drm_entries: Vec<(String, PathBuf)> = fs::read_dir("/sys/class/drm")
        .map(|entries| {
            entries
                .flatten()
                .filter_map(|entry| {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    let path = fs::canonicalize(entry.path()).ok()?;
                    Some((name, path))
                })
                .collect()
        })
        .unwrap_or_default();

    let mut devices = Vec::new();
    for slot in slots {
        let prefix = format!("{slot}.");
        let mut functions = Vec::new();
        let mut primary_bdf = None;
        let mut primary_real = None;
        for (bdf, class, dir, real) in &pci_entries {
            if !bdf.starts_with(&prefix) {
                continue;
            }
            let kind = pci_function_kind(class).to_owned();
            if primary_bdf.is_none() && class.to_ascii_lowercase().starts_with("0x03") {
                primary_bdf = Some(bdf.clone());
                primary_real = Some(real.clone());
            }
            functions.push(PcieFunction {
                bdf: bdf.clone(),
                class: class.clone(),
                kind,
                driver: pci_driver_name(dir),
            });
        }
        let Some(pci_bdf) = primary_bdf else {
            continue;
        };
        let Some(pci_real) = primary_real else {
            continue;
        };
        functions.sort_by(|left, right| left.bdf.cmp(&right.bdf));

        let model = {
            let value = udev_pci_model(&pci_bdf);
            if value.is_empty() {
                let vendor_id = read_attr(Path::new(PCI_DEVICES).join(&pci_bdf).as_path(), "vendor");
                let device_id = read_attr(Path::new(PCI_DEVICES).join(&pci_bdf).as_path(), "device");
                format!("{vendor_id}:{device_id}")
            } else {
                value
            }
        };
        let vendor = udev_pci_vendor(&pci_bdf);

        let mut cards = Vec::new();
        let mut render_nodes = Vec::new();
        for (name, path) in &drm_entries {
            if !path.starts_with(&pci_real) {
                continue;
            }
            if name.starts_with("renderD") {
                render_nodes.push(name.clone());
            } else if name.starts_with("card") && !name.contains('-') {
                cards.push(name.clone());
            }
        }
        cards.sort();
        render_nodes.sort();

        let mut performance_level = cards.iter().find_map(|card| {
            let path = Path::new("/sys/class/drm")
                .join(card)
                .join("device")
                .join("power_dpm_force_performance_level");
            if path.is_file() {
                Some(read_trim(&path).unwrap_or_default())
            } else {
                None
            }
        });
        if performance_level.is_none() {
            let path = Path::new(PCI_DEVICES)
                .join(&pci_bdf)
                .join("power_dpm_force_performance_level");
            if path.is_file() {
                performance_level = Some(read_trim(&path).unwrap_or_default());
            }
        }

        let mut connectors = Vec::new();
        for card in &cards {
            let connector_prefix = format!("{card}-");
            for (name, _) in &drm_entries {
                if let Some(connector_name) = name.strip_prefix(&connector_prefix) {
                    let status = read_trim(
                        &Path::new("/sys/class/drm").join(name).join("status"),
                    )
                    .unwrap_or_default();
                    connectors.push(DisplayConnector {
                        name: connector_name.to_owned(),
                        status,
                    });
                }
            }
        }
        connectors.sort_by(|left, right| left.name.cmp(&right.name));

        let root_port = topology.root_port_for_pci_path(&pci_real);
        let tb_attached = root_port.is_some();
        let tb_domain = root_port
            .as_ref()
            .and_then(|port| topology.root_ports.get(port).cloned());

        devices.push(PcieDisplayDevice {
            pci_bdf,
            model,
            vendor,
            functions,
            tb_attached,
            tb_domain,
            tb_root_port: root_port,
            cards,
            render_nodes,
            connectors,
            performance_level,
        });
    }

    devices.sort_by(|left, right| left.pci_bdf.cmp(&right.pci_bdf));
    devices
}

#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub nvme: Vec<NvmeDevice>,
    pub pcie_displays: Vec<PcieDisplayDevice>,
    pub tb_devices: Vec<TbPeripheral>,
    pub domains: Vec<TbDomain>,
}

pub fn discover_snapshot(bolt_text: Option<&str>) -> Snapshot {
    let topology = discover_topology();
    let blocks = all_blocks();
    let nvme = discover_nvme(&topology, &blocks);
    let pcie_displays = discover_pcie_displays(&topology);
    let tb_devices = discover_tb_devices(&topology, bolt_text);
    Snapshot {
        nvme,
        pcie_displays,
        tb_devices,
        domains: topology.domains,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bdf_and_names_validate() {
        assert!(is_bdf("0000:22:00.0"));
        assert!(is_bdf("0000:00:0d.2"));
        assert!(!is_bdf("0000:22:00"));
        assert!(is_tb_sysfs_name("0-1"));
        assert!(is_tb_sysfs_name("0-1.1"));
        assert!(!is_tb_sysfs_name("0-"));
        assert!(!is_tb_sysfs_name("domain0"));
        assert!(is_tb_peripheral_sysfs_name("0-1"));
        assert!(!is_tb_peripheral_sysfs_name("0-0"));
        assert!(is_uuid_like("13444c17-a017-105d-ffff-ffffffffffff"));
        assert!(!is_uuid_like("not-a-uuid"));
    }

    #[test]
    fn mountinfo_unescapes_octal() {
        assert_eq!(unescape_mountinfo("/mnt/my\\040drive"), "/mnt/my drive");
        assert_eq!(unescape_mountinfo("/mnt/a\\011b"), "/mnt/a\tb");
        assert_eq!(unescape_mountinfo("/mnt/plain"), "/mnt/plain");
    }

    #[test]
    fn boltctl_list_parses_stored_device() {
        let sample = r#"
 o ASMedia 246x
   |- type:          peripheral
   |- name:          246x
   |- vendor:        ASMedia
   |- uuid:          13444c17-a017-105d-ffff-ffffffffffff
   |- generation:    USB4
   |- status:        disconnected
   |- authorized:    Sat 19 Dec 2026 06:35:21 AM UTC
   |- connected:     Sat 19 Dec 2026 06:35:21 AM UTC
   `- stored:        Tue 15 Dec 2026 05:22:07 AM UTC
      |- policy:     iommu
      `- key:        no
"#;
        let entries = parse_boltctl_list(sample);
        assert_eq!(entries.len(), 1);
        let entry = &entries[0];
        assert_eq!(entry.name, "246x");
        assert_eq!(entry.vendor, "ASMedia");
        assert_eq!(entry.uuid, "13444c17-a017-105d-ffff-ffffffffffff");
        assert_eq!(entry.kind, "peripheral");
        assert_eq!(entry.generation, "USB4");
        assert_eq!(entry.status, "disconnected");
        assert_eq!(entry.policy, "iommu");
    }
}
