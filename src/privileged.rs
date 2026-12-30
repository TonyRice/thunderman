use crate::exec::{run_process, run_spec, CmdResult, CmdSpec};
use crate::lid;
use crate::sysfs;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs;
use std::io::Read;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

const HELPER_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum HelperRequest {
    EjectNvme {
        pci_bdf: String,
    },
    EjectGpu {
        pci_bdf: String,
    },
    SetGpuPerformance {
        pci_bdf: String,
        level: String,
    },
    SetTbAuthorized {
        sysfs_name: String,
        authorized: bool,
    },
    ForgetTb {
        uuid: String,
    },
    SetLidLock {
        enabled: bool,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct HelperResponse {
    pub ok: bool,
    pub message: String,
    pub logs: Vec<CmdResult>,
}

pub fn helper_main() -> i32 {
    std::env::set_var("PATH", HELPER_PATH);

    let mut input = String::new();
    if std::io::stdin().read_to_string(&mut input).is_err() {
        print_json(&HelperResponse {
            ok: false,
            message: "Could not read helper request from stdin.".to_owned(),
            logs: Vec::new(),
        });
        return 1;
    }
    let request: HelperRequest = match serde_json::from_str(&input) {
        Ok(request) => request,
        Err(err) => {
            print_json(&HelperResponse {
                ok: false,
                message: format!("Invalid helper request: {err}"),
                logs: Vec::new(),
            });
            return 1;
        }
    };

    let response = execute(request);
    print_json(&response);
    0
}

fn print_json(response: &HelperResponse) {
    match serde_json::to_string(response) {
        Ok(json) => println!("{json}"),
        Err(err) => println!(
            "{{\"ok\":false,\"message\":\"serializing helper response: {err}\",\"logs\":[]}}"
        ),
    }
}

pub fn call_helper(request: &HelperRequest) -> anyhow::Result<HelperResponse> {
    let exe = std::env::current_exe()?;
    let payload = serde_json::to_string(request)?;
    let result = run_process(
        "pkexec",
        &[exe.display().to_string(), "--helper".to_owned()],
        &[],
        None,
        Some(&payload),
        Duration::from_secs(360),
        &[],
    );
    if !result.ok() {
        let reason = if !result.stderr.trim().is_empty() {
            result.stderr.trim().to_owned()
        } else if let Some(err) = &result.error {
            err.clone()
        } else if result.timed_out {
            "privileged operation timed out".to_owned()
        } else {
            format!("pkexec exited with status {:?}", result.status)
        };
        anyhow::bail!("{reason}");
    }
    let response: HelperResponse = serde_json::from_str(result.stdout.trim())
        .map_err(|err| anyhow::anyhow!("invalid helper response: {err}"))?;
    Ok(response)
}

pub fn execute(request: HelperRequest) -> HelperResponse {
    let mut logs = Vec::new();
    let result = match request {
        HelperRequest::EjectNvme { pci_bdf } => safe_eject_nvme(&pci_bdf, &mut logs),
        HelperRequest::EjectGpu { pci_bdf } => safe_disconnect_gpu(&pci_bdf, &mut logs),
        HelperRequest::SetGpuPerformance { pci_bdf, level } => {
            set_gpu_performance(&pci_bdf, &level, &mut logs)
        }
        HelperRequest::SetTbAuthorized {
            sysfs_name,
            authorized,
        } => set_tb_authorized(&sysfs_name, authorized, &mut logs),
        HelperRequest::ForgetTb { uuid } => forget_tb(&uuid, &mut logs),
        HelperRequest::SetLidLock { enabled } => set_lid_lock(enabled, &mut logs),
    };
    let (ok, message) = match result {
        Ok(message) => (true, message),
        Err(message) => (false, message),
    };
    HelperResponse { ok, message, logs }
}

fn run(logs: &mut Vec<CmdResult>, spec: &CmdSpec) -> CmdResult {
    let result = run_spec(spec);
    logs.push(result.clone());
    result
}

fn note(command: &str, output: &str, ok: bool) -> CmdResult {
    CmdResult {
        command: command.to_owned(),
        status: Some(if ok { 0 } else { 1 }),
        stdout: if ok { output.to_owned() } else { String::new() },
        stderr: if ok { String::new() } else { output.to_owned() },
        timed_out: false,
        duration_ms: 0,
        error: None,
    }
}

fn failure_detail(result: &CmdResult) -> String {
    let mut parts = Vec::new();
    if !result.stderr.trim().is_empty() {
        parts.push(result.stderr.trim().to_owned());
    }
    if !result.stdout.trim().is_empty() {
        parts.push(result.stdout.trim().to_owned());
    }
    if parts.is_empty() {
        if let Some(error) = &result.error {
            parts.push(error.clone());
        }
    }
    if result.timed_out {
        parts.push("timed out".to_owned());
    }
    if parts.is_empty() {
        parts.push(format!("exit status {:?}", result.status));
    }
    parts.join(" ")
}

fn target_block_closure(base: &[String]) -> BTreeSet<String> {
    let blocks = sysfs::all_blocks();
    sysfs::collect_device_blocks(&blocks, base)
}

fn current_target_mounts(names: &BTreeSet<String>) -> Vec<String> {
    let mounts = sysfs::mounts_by_block();
    let mut result = Vec::new();
    for name in names {
        if let Some(mountpoints) = mounts.get(name) {
            result.extend(mountpoints.iter().cloned());
        }
    }
    result
}

fn sort_deepest_first(mountpoints: &mut [String]) {
    mountpoints.sort_by_key(|mountpoint| {
        std::cmp::Reverse((mountpoint.matches('/').count(), mountpoint.len()))
    });
}

fn swap_on_target(
    swap: &sysfs::SwapEntry,
    names: &BTreeSet<String>,
    mountpoints: &[String],
) -> bool {
    if let Some(block) = &swap.block {
        if names.contains(block) {
            return true;
        }
    }
    if swap.is_file && !swap.path.is_empty() {
        let swap_path = Path::new(&swap.path);
        return mountpoints
            .iter()
            .any(|mountpoint| mountpoint != "/" && swap_path.starts_with(mountpoint.as_str()));
    }
    false
}

fn holder_closure(base: &[String]) -> BTreeSet<String> {
    let mut holders = BTreeSet::new();
    let mut queue: std::collections::VecDeque<String> = base.iter().cloned().collect();
    while let Some(current) = queue.pop_front() {
        for holder in sysfs::holders_of(&current) {
            if holders.insert(holder.clone()) {
                queue.push_back(holder);
            }
        }
    }
    holders
}

fn close_holders(base: &[String], logs: &mut Vec<CmdResult>) -> Result<(), String> {
    for _ in 0..32 {
        let holders = holder_closure(base);
        if holders.is_empty() {
            return Ok(());
        }
        let holder_names: Vec<String> = holders.into_iter().collect();
        let leaf = holder_names
            .iter()
            .rev()
            .find(|holder| sysfs::holders_of(holder).is_empty())
            .cloned();
        let Some(holder) = leaf else {
            return Err(format!(
                "Could not find a removable leaf holder among: {}.",
                holder_names.join(", ")
            ));
        };

        if !holder.starts_with("dm-") {
            return Err(format!(
                "Refusing to remove unsupported block holder {holder}. Tear it down manually and retry."
            ));
        }

        let dm_name = sysfs::dm_name_of(&holder)
            .filter(|name| !name.is_empty())
            .ok_or_else(|| format!("Could not read the device-mapper name for {holder}."))?;
        let cryptsetup_available = Path::new("/usr/sbin/cryptsetup").is_file()
            || Path::new("/sbin/cryptsetup").is_file()
            || Path::new("/usr/bin/cryptsetup").is_file();
        let spec = if sysfs::dm_is_crypt(&holder) && cryptsetup_available {
            CmdSpec::new(
                "cryptsetup",
                vec!["close".to_owned(), dm_name.clone()],
            )
        } else {
            CmdSpec::new("dmsetup", vec!["remove".to_owned(), dm_name.clone()])
        }
        .timeout(60);
        let result = run(logs, &spec);
        if !result.ok() {
            return Err(format!(
                "Could not close device-mapper holder {holder} ({dm_name}): {}. Close it manually and retry.",
                failure_detail(&result)
            ));
        }
        thread::sleep(Duration::from_millis(150));
        if holder_closure(base).contains(&holder) {
            return Err(format!(
                "Device-mapper holder {holder} ({dm_name}) did not disappear after closing."
            ));
        }
    }
    Err("Too many nested block holders to tear down safely.".to_owned())
}

fn safe_eject_nvme(pci_bdf: &str, logs: &mut Vec<CmdResult>) -> Result<String, String> {
    if !sysfs::is_bdf(pci_bdf) {
        return Err("Invalid PCI address.".to_owned());
    }
    let pci_dir = PathBuf::from(sysfs::PCI_DEVICES).join(pci_bdf);
    if !pci_dir.exists() {
        return Err(format!("PCI device {pci_bdf} is no longer present."));
    }
    let pci_real = fs::canonicalize(&pci_dir).unwrap_or_else(|_| pci_dir.clone());

    let topology = sysfs::discover_topology();
    if !topology.is_tb_pci_path(&pci_real) {
        return Err(format!(
            "Refusing to remove {pci_bdf}: it is not behind a Thunderbolt PCIe root port."
        ));
    }

    let snapshot = sysfs::discover_snapshot(None);
    let Some(device) = snapshot.nvme.iter().find(|device| device.pci_bdf == pci_bdf) else {
        return Err(format!(
            "No NVMe controller found at PCI address {pci_bdf}. It may already have been removed."
        ));
    };
    let model = if device.model.is_empty() {
        device.controller.clone()
    } else {
        device.model.clone()
    };

    let base_names: Vec<String> = device
        .blocks
        .iter()
        .filter(|block| block.base)
        .map(|block| block.name.clone())
        .collect();
    if base_names.is_empty() {
        return Err(format!(
            "No block devices found for NVMe controller {} at {pci_bdf}.",
            device.controller
        ));
    }

    let flush_names: Vec<String> = device
        .blocks
        .iter()
        .filter(|block| block.base && !block.is_partition())
        .map(|block| block.name.clone())
        .collect();

    let all_names = target_block_closure(&base_names);
    let mountpoints_snapshot = current_target_mounts(&all_names);

    // Disable swap first: swapoff can be needed before a filesystem can be
    // unmounted (swap partitions and swap files on the target filesystem).
    for swap in sysfs::active_swaps() {
        if !swap_on_target(&swap, &all_names, &mountpoints_snapshot) {
            continue;
        }
        let result = run(
            logs,
            &CmdSpec::new("swapoff", vec![swap.path.clone()]).timeout(60),
        );
        if !result.ok() {
            return Err(format!(
                "Could not disable swap {}: {}",
                swap.path,
                failure_detail(&result)
            ));
        }
    }

    let mut mountpoints = current_target_mounts(&all_names);
    sort_deepest_first(&mut mountpoints);
    for mountpoint in &mountpoints {
        if mountpoint.is_empty() {
            continue;
        }
        let result = run(
            logs,
            &CmdSpec::new("umount", vec![mountpoint.clone()]).timeout(45),
        );
        if !result.ok() {
            return Err(format!(
                "Could not unmount {mountpoint}: {}. Close programs using it and retry.",
                failure_detail(&result)
            ));
        }
    }

    let remaining_mounts = current_target_mounts(&all_names);
    if !remaining_mounts.is_empty() {
        return Err(format!(
            "Filesystems are still mounted: {}.",
            remaining_mounts.join(", ")
        ));
    }
    for swap in sysfs::active_swaps() {
        if swap_on_target(&swap, &all_names, &mountpoints_snapshot) {
            return Err(format!("Swap {} is still active on the target device.", swap.path));
        }
    }

    close_holders(&base_names, logs)?;

    let remaining_holders: Vec<String> = holder_closure(&base_names).into_iter().collect();
    if !remaining_holders.is_empty() {
        return Err(format!(
            "Block holders are still present: {}.",
            remaining_holders.join(", ")
        ));
    }

    let remaining_after_holders = current_target_mounts(&target_block_closure(&base_names));
    if !remaining_after_holders.is_empty() {
        return Err(format!(
            "A filesystem was mounted again while preparing to eject: {}.",
            remaining_after_holders.join(", ")
        ));
    }
    for swap in sysfs::active_swaps() {
        if swap_on_target(&swap, &all_names, &mountpoints_snapshot) {
            return Err(format!(
                "Swap {} became active again while preparing to eject.",
                swap.path
            ));
        }
    }

    for name in &base_names {
        let dev_path = format!("/dev/{name}");
        if !Path::new(&dev_path).exists() {
            continue;
        }
        let result = run(
            logs,
            &CmdSpec::new("fuser", vec![dev_path.clone()]).timeout(15),
        );
        match result.status {
            Some(0) => {
                let users = [result.stdout.trim(), result.stderr.trim()]
                    .into_iter()
                    .filter(|text| !text.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ");
                return Err(format!(
                    "{dev_path} is still in use by: {}. Close those programs and retry.",
                    if users.is_empty() {
                        "unknown process"
                    } else {
                        users.as_str()
                    }
                ));
            }
            Some(1) => {}
            _ => {
                return Err(format!(
                    "Could not verify open handles on {dev_path} with fuser: {}",
                    failure_detail(&result)
                ));
            }
        }
    }

    let sync_result = run(logs, &CmdSpec::new("sync", Vec::new()).timeout(60));
    if !sync_result.ok() {
        return Err(format!(
            "Could not sync filesystems: {}",
            failure_detail(&sync_result)
        ));
    }

    let flush_targets = if flush_names.is_empty() {
        base_names.clone()
    } else {
        flush_names
    };
    for name in flush_targets {
        let dev_path = format!("/dev/{name}");
        if !Path::new(&dev_path).exists() {
            continue;
        }
        let result = run(
            logs,
            &CmdSpec::new(
                "blockdev",
                vec!["--flushbufs".to_owned(), dev_path.clone()],
            )
            .timeout(60),
        );
        if !result.ok() {
            return Err(format!(
                "Could not flush caches for {dev_path}: {}",
                failure_detail(&result)
            ));
        }
    }

    let remove_path = pci_dir.join("remove");
    let remove_command = format!("echo 1 > /sys/bus/pci/devices/{pci_bdf}/remove");
    match fs::write(&remove_path, "1\n") {
        Ok(()) => {
            logs.push(note(
                &remove_command,
                "NVMe controller removed from the PCI bus",
                true,
            ));
        }
        Err(err) => {
            logs.push(note(&remove_command, &err.to_string(), false));
            return Err(format!("Could not remove PCI device {pci_bdf}: {err}"));
        }
    }

    Ok(format!(
        "Safely ejected {model} ({} at {pci_bdf}). Filesystems were unmounted, caches were flushed, and the NVMe controller was removed from the PCI bus. You can unplug it now.",
        device.controller
    ))
}

fn process_uid(pid: &str) -> Option<u32> {
    fs::metadata(format!("/proc/{pid}"))
        .ok()
        .map(|metadata| metadata.uid())
}

fn process_label(pid: &str) -> String {
    let comm = fs::read_to_string(format!("/proc/{pid}/comm"))
        .map(|text| text.trim().to_owned())
        .unwrap_or_default();
    if comm.is_empty() {
        format!("PID {pid}")
    } else {
        format!("{comm} (PID {pid})")
    }
}

fn is_compositor_process(pid: &str) -> bool {
    const COMPOSITORS: [&str; 14] = [
        "gnome-shell",
        "mutter",
        "Xwayland",
        "Xorg",
        "X",
        "gdm",
        "gdm-wayland-ses",
        "gdm-x-session",
        "kwin_wayland",
        "kwin_x11",
        "sway",
        "weston",
        "sddm",
        "lightdm",
    ];
    let comm = fs::read_to_string(format!("/proc/{pid}/comm"))
        .map(|text| text.trim().to_owned())
        .unwrap_or_default();
    COMPOSITORS.contains(&comm.as_str())
}

fn gpu_open_users(display: &sysfs::PcieDisplayDevice) -> Vec<String> {
    let mut findings = BTreeSet::new();
    let Ok(processes) = fs::read_dir("/proc") else {
        return Vec::new();
    };
    for process in processes.flatten() {
        let pid = process.file_name().to_string_lossy().into_owned();
        if !pid.chars().all(|ch| ch.is_ascii_digit()) {
            continue;
        }
        let Ok(fds) = fs::read_dir(format!("/proc/{pid}/fd")) else {
            continue;
        };
        let label = process_label(&pid);
        for fd in fds.flatten() {
            let Ok(target) = fs::read_link(fd.path()) else {
                continue;
            };
            let target_text = target.to_string_lossy();
            let Some(basename) = target.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if target_text == "/dev/kfd" {
                findings.insert(format!("{label} uses /dev/kfd (AMD compute)"));
                continue;
            }
            if !target_text.starts_with("/dev/dri/") {
                continue;
            }
            if display
                .render_nodes
                .iter()
                .any(|node| node == basename)
            {
                findings.insert(format!("{label} uses {}", target_text));
            } else if display.cards.iter().any(|card| card == basename)
                && !is_compositor_process(&pid)
                && process_uid(&pid) != Some(0)
            {
                // Root seat/DRM services (systemd PID 1, systemd-logind,
                // seatd, ...) keep card-node descriptors for device
                // management; desktop compositors probe the card node for
                // connector state. Neither is a GPU render/display client.
                // Render-node and /dev/kfd opens above are still enforced
                // for every process, including root and compositors.
                findings.insert(format!("{label} uses {}", target_text));
            }
        }
    }
    findings.into_iter().collect()
}

const GPU_PERFORMANCE_LEVELS: [&str; 8] = [
    "auto",
    "low",
    "high",
    "manual",
    "profile_standard",
    "profile_min_sclk",
    "profile_min_mclk",
    "profile_peak",
];

fn set_gpu_performance(
    pci_bdf: &str,
    level: &str,
    logs: &mut Vec<CmdResult>,
) -> Result<String, String> {
    if !sysfs::is_bdf(pci_bdf) {
        return Err("Invalid PCI address.".to_owned());
    }
    if !GPU_PERFORMANCE_LEVELS.contains(&level) {
        return Err(format!(
            "Unsupported GPU performance level “{level}”. Allowed: {}.",
            GPU_PERFORMANCE_LEVELS.join(", ")
        ));
    }
    let pci_dir = PathBuf::from(sysfs::PCI_DEVICES).join(pci_bdf);
    if !pci_dir.exists() {
        return Err(format!("PCI device {pci_bdf} is no longer present."));
    }
    let pci_real = fs::canonicalize(&pci_dir).unwrap_or_else(|_| pci_dir.clone());
    let snapshot = sysfs::discover_snapshot(None);
    let Some(display) = snapshot
        .pcie_displays
        .iter()
        .find(|display| display.pci_bdf == pci_bdf)
    else {
        return Err(format!(
            "No GPU/display controller found at PCI address {pci_bdf}."
        ));
    };

    let mut wrote = false;
    for card in &display.cards {
        let card_dir = Path::new("/sys/class/drm").join(card);
        let device_link = card_dir.join("device");
        let Ok(device_real) = fs::canonicalize(&device_link) else {
            continue;
        };
        if device_real != pci_real {
            continue;
        }
        let attr = device_link.join("power_dpm_force_performance_level");
        if !attr.is_file() {
            continue;
        }
        let command = format!(
            "echo {level} > /sys/class/drm/{card}/device/power_dpm_force_performance_level"
        );
        match fs::write(&attr, format!("{level}\n")) {
            Ok(()) => {
                logs.push(note(
                    &command,
                    &format!("GPU performance level set to {level}"),
                    true,
                ));
                wrote = true;
            }
            Err(err) => {
                logs.push(note(&command, &err.to_string(), false));
                return Err(format!(
                    "Could not set GPU performance level to {level}: {err}"
                ));
            }
        }
    }

    if !wrote {
        let attr = pci_dir.join("power_dpm_force_performance_level");
        if attr.is_file() {
            let command = format!(
                "echo {level} > /sys/bus/pci/devices/{pci_bdf}/power_dpm_force_performance_level"
            );
            match fs::write(&attr, format!("{level}\n")) {
                Ok(()) => {
                    logs.push(note(
                        &command,
                        &format!("GPU performance level set to {level}"),
                        true,
                    ));
                    wrote = true;
                }
                Err(err) => {
                    logs.push(note(&command, &err.to_string(), false));
                    return Err(format!(
                        "Could not set GPU performance level to {level}: {err}"
                    ));
                }
            }
        }
    }

    if !wrote {
        return Err(format!(
            "GPU {pci_bdf} does not expose power_dpm_force_performance_level; it may not be an amdgpu device."
        ));
    }

    Ok(format!("GPU performance level set to {level}."))
}

fn safe_disconnect_gpu(pci_bdf: &str, logs: &mut Vec<CmdResult>) -> Result<String, String> {
    if !sysfs::is_bdf(pci_bdf) {
        return Err("Invalid PCI address.".to_owned());
    }
    let pci_dir = PathBuf::from(sysfs::PCI_DEVICES).join(pci_bdf);
    if !pci_dir.exists() {
        return Err(format!("PCI device {pci_bdf} is no longer present."));
    }
    let pci_real = fs::canonicalize(&pci_dir).unwrap_or_else(|_| pci_dir.clone());
    let topology = sysfs::discover_topology();
    if !topology.is_tb_pci_path(&pci_real) {
        return Err(format!(
            "Refusing to disconnect {pci_bdf}: it is not behind a Thunderbolt PCIe root port."
        ));
    }

    let snapshot = sysfs::discover_snapshot(None);
    let Some(display) = snapshot
        .pcie_displays
        .iter()
        .find(|display| display.pci_bdf == pci_bdf)
    else {
        return Err(format!(
            "No GPU/display controller found at PCI address {pci_bdf}."
        ));
    };
    if !display.tb_attached {
        return Err(format!(
            "Refusing to disconnect {}: it is not a Thunderbolt-attached display controller.",
            display.display_name()
        ));
    }

    let connected = display.connected_displays();
    if !connected.is_empty() {
        return Err(format!(
            "Refusing to disconnect {}: display output(s) still connected: {}. Move the display cable to the internal GPU or unplug it first.",
            display.display_name(),
            connected.join(", ")
        ));
    }

    for function in &display.functions {
        let class = function.class.to_ascii_lowercase();
        if !class.starts_with("0x03") && !class.starts_with("0x04") {
            return Err(format!(
                "Refusing to disconnect {}: PCI function {} has unexpected class {} ({}).",
                display.display_name(),
                function.bdf,
                function.class,
                function.kind
            ));
        }
    }

    let users = gpu_open_users(display);
    if !users.is_empty() {
        return Err(format!(
            "Refusing to disconnect {}: GPU is still in use: {}. Close those programs and retry.",
            display.display_name(),
            users.join("; ")
        ));
    }

    let mut functions = display.functions.clone();
    functions.sort_by_key(|function| {
        (
            if function.bdf == display.pci_bdf { 1 } else { 0 },
            function.bdf.clone(),
        )
    });

    let mut removed = 0usize;
    for function in &functions {
        let function_dir = PathBuf::from(sysfs::PCI_DEVICES).join(&function.bdf);
        if !function_dir.exists() {
            continue;
        }
        let remove_path = function_dir.join("remove");
        let command = format!(
            "echo 1 > /sys/bus/pci/devices/{}/remove",
            function.bdf
        );
        match fs::write(&remove_path, "1\n") {
            Ok(()) => {
                removed += 1;
                let driver = if function.driver.is_empty() {
                    "unbound"
                } else {
                    function.driver.as_str()
                };
                logs.push(note(
                    &command,
                    &format!(
                        "Removed PCI function {} ({}, driver {})",
                        function.bdf, function.kind, driver
                    ),
                    true,
                ));
            }
            Err(err) => {
                logs.push(note(&command, &err.to_string(), false));
                return Err(format!(
                    "Could not remove PCI function {}: {err}",
                    function.bdf
                ));
            }
        }
    }

    let mut gone = false;
    for _ in 0..30 {
        if !pci_dir.exists() {
            gone = true;
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
    if !gone {
        return Err(format!(
            "Removal was requested for {pci_bdf}, but the PCI device is still present. Check Diagnostics and dmesg before unplugging."
        ));
    }

    Ok(format!(
        "Safely disconnected {} ({}; removed {removed} PCI function(s)). The Thunderbolt controller remains authorized; you can unplug the enclosure now.",
        display.display_name(),
        display.pci_bdf
    ))
}

fn set_tb_authorized(
    name: &str,
    authorized: bool,
    logs: &mut Vec<CmdResult>,
) -> Result<String, String> {
    if !sysfs::is_tb_peripheral_sysfs_name(name) {
        return Err("Invalid Thunderbolt device name.".to_owned());
    }
    let dir = PathBuf::from(sysfs::TB_DEVICES).join(name);
    if !dir.exists() {
        return Err(format!("Thunderbolt device {name} is not connected."));
    }
    let authorized_path = dir.join("authorized");
    if !authorized_path.exists() {
        return Err(format!(
            "Thunderbolt device {name} does not expose an authorized attribute."
        ));
    }
    let currently = fs::read_to_string(&authorized_path)
        .ok()
        .map(|value| value.trim() == "1");

    if authorized {
        if currently == Some(true) {
            return Ok(format!("Thunderbolt device {name} is already authorized."));
        }
        if let Err(err) = fs::write(&authorized_path, "1\n") {
            return Err(format!("Could not authorize Thunderbolt device {name}: {err}"));
        }
        logs.push(note(
            &format!("echo 1 > /sys/bus/thunderbolt/devices/{name}/authorized"),
            "Thunderbolt device authorized; PCIe tunnels are being created",
            true,
        ));
        return Ok(format!(
            "Authorized Thunderbolt device {name}. PCIe tunnels are being created."
        ));
    }

    if currently == Some(false) {
        return Ok(format!("Thunderbolt device {name} is already deauthorized."));
    }

    let real = fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
    let domain_name = real
        .components()
        .find_map(|component| {
            let text = component.as_os_str().to_string_lossy();
            let rest = text.strip_prefix("domain")?;
            if !rest.is_empty() && rest.chars().all(|ch| ch.is_ascii_digit()) {
                Some(text.into_owned())
            } else {
                None
            }
        })
        .ok_or_else(|| "Could not determine the Thunderbolt domain for this device.".to_owned())?;

    let topology = sysfs::discover_topology();
    let Some(domain) = topology.domains.iter().find(|domain| domain.name == domain_name) else {
        return Err(format!("Thunderbolt domain {domain_name} was not found."));
    };
    if !domain.deauthorization {
        return Err(format!(
            "Deauthorization is not supported by {} on this host controller (deauthorization=0). Safely eject NVMe devices instead.",
            domain.name
        ));
    }
    if domain.root_ports.is_empty() {
        return Err(format!(
            "Cannot verify storage behind {} because its Thunderbolt PCIe root port could not be identified; refusing to deauthorize.",
            domain.name
        ));
    }

    let snapshot = sysfs::discover_snapshot(None);
    for device in snapshot
        .nvme
        .iter()
        .filter(|device| device.tb_attached && device.tb_domain.as_deref() == Some(domain_name.as_str()))
    {
        safe_eject_nvme(&device.pci_bdf, logs)?;
    }

    let blocks = sysfs::all_blocks();
    let root_ports: BTreeSet<&str> = domain.root_ports.iter().map(String::as_str).collect();
    let mut remaining_blocks = Vec::new();
    for block in blocks.values() {
        let under_domain = block.real_path.components().any(|component| {
            let text = component.as_os_str().to_string_lossy();
            root_ports.contains(text.as_ref())
        });
        if under_domain {
            remaining_blocks.push(block.name.clone());
        }
    }
    if !remaining_blocks.is_empty() {
        return Err(format!(
            "Refusing to deauthorize {name}: block devices are still attached behind {} ({}). Unmount and eject them first.",
            domain.name,
            remaining_blocks.join(", ")
        ));
    }

    if let Err(err) = fs::write(&authorized_path, "0\n") {
        return Err(format!(
            "Could not deauthorize Thunderbolt device {name}: {err}"
        ));
    }
    logs.push(note(
        &format!("echo 0 > /sys/bus/thunderbolt/devices/{name}/authorized"),
        "Thunderbolt device deauthorized; PCIe tunnels torn down",
        true,
    ));
    Ok(format!(
        "Deauthorized Thunderbolt device {name}. PCIe tunnels were torn down; you can unplug it now."
    ))
}

fn forget_tb(uuid: &str, logs: &mut Vec<CmdResult>) -> Result<String, String> {
    if !sysfs::is_uuid_like(uuid) {
        return Err("Invalid Thunderbolt UUID.".to_owned());
    }
    let result = run(
        logs,
        &CmdSpec::new("boltctl", vec!["forget".to_owned(), uuid.to_owned()]).timeout(30),
    );
    if result.ok() {
        Ok(format!(
            "Removed stored Thunderbolt device {uuid} from the bolt database."
        ))
    } else {
        Err(format!(
            "boltctl forget failed: {}",
            failure_detail(&result)
        ))
    }
}

fn set_lid_lock(enabled: bool, logs: &mut Vec<CmdResult>) -> Result<String, String> {
    let path = Path::new(lid::LID_CONFIG_PATH);
    if enabled {
        if let Some(parent) = path.parent() {
            if let Err(err) = fs::create_dir_all(parent) {
                let command = format!("mkdir -p {}", parent.display());
                logs.push(note(&command, &err.to_string(), false));
                return Err(format!(
                    "Could not create {}: {err}",
                    parent.display()
                ));
            }
        }
        let command = format!("write {} (mode 0644)", lid::LID_CONFIG_PATH);
        if let Err(err) = fs::write(path, lid::LID_CONFIG_CONTENT) {
            logs.push(note(&command, &err.to_string(), false));
            return Err(format!(
                "Could not write {}: {err}",
                lid::LID_CONFIG_PATH
            ));
        }
        if let Err(err) = fs::set_permissions(path, fs::Permissions::from_mode(0o644)) {
            logs.push(note(&command, &err.to_string(), false));
            return Err(format!(
                "Could not set permissions on {}: {err}",
                lid::LID_CONFIG_PATH
            ));
        }
        logs.push(note(
            &command,
            &format!(
                "Wrote lid close configuration:\n{}",
                lid::LID_CONFIG_CONTENT.trim_end()
            ),
            true,
        ));
    } else {
        let command = format!("rm -f {}", lid::LID_CONFIG_PATH);
        match fs::remove_file(path) {
            Ok(()) => logs.push(note(&command, "Removed lid close configuration", true)),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => logs.push(note(
                &command,
                "Lid close configuration was already absent",
                true,
            )),
            Err(err) => {
                logs.push(note(&command, &err.to_string(), false));
                return Err(format!(
                    "Could not remove {}: {err}",
                    lid::LID_CONFIG_PATH
                ));
            }
        }
    }

    let reload = run(
        logs,
        &CmdSpec::new(
            "systemctl",
            vec!["reload".to_owned(), "systemd-logind".to_owned()],
        )
        .timeout(30),
    );
    if !reload.ok() {
        let action = if enabled { "written" } else { "removed" };
        return Err(format!(
            "{} was {action}, but reloading systemd-logind failed: {}. The change will apply after a reboot.",
            lid::LID_CONFIG_PATH,
            failure_detail(&reload)
        ));
    }

    Ok(if enabled {
        format!(
            "Lid close now locks the screen instead of suspending (including on external power; ignored when docked). Wrote {} and reloaded systemd-logind.",
            lid::LID_CONFIG_PATH
        )
    } else {
        format!(
            "Removed {} and reloaded systemd-logind. Lid close behavior has returned to the system default.",
            lid::LID_CONFIG_PATH
        )
    })
}
