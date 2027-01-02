use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const HELPER_PATH: &str = "/usr/local/libexec/thunderman-sleep-helper";
pub const ERROR_PATH: &str = "/run/thunderman-sleep-error";
pub const DROPIN_FILENAME: &str = "50-thunderman-egpu.conf";
pub const SLEEP_HOOK_PATH: &str = "/etc/systemd/system-sleep/50-thunderman-egpu";
pub const DROPIN_SERVICES: [&str; 4] = [
    "systemd-suspend.service",
    "systemd-hibernate.service",
    "systemd-hybrid-sleep.service",
    "systemd-suspend-then-hibernate.service",
];
pub const DROPIN_CONTENT: &str = concat!(
    "[Service]\n",
    "ExecStartPre=/usr/local/libexec/thunderman-sleep-helper --sleep-prepare\n"
);
pub const SLEEP_HOOK_CONTENT: &str = concat!(
    "#!/bin/sh\n",
    "set -eu\n",
    "# Direct suspend/hibernate/hybrid-sleep are handled by ExecStartPre drop-ins.\n",
    "# systemd-sleep reuses the same process for suspend-then-hibernate, so catch\n",
    "# its later hibernate stage here after the system briefly resumes.\n",
    "[ \"${1:-}\" = \"pre\" ] || exit 0\n",
    "[ \"${2:-}\" = \"suspend-then-hibernate\" ] || exit 0\n",
    "case \"${SYSTEMD_SLEEP_ACTION:-}\" in\n",
    "  hibernate|suspend-after-failed-hibernate) ;;\n",
    "  *) exit 0 ;;\n",
    "esac\n",
    "exec /usr/local/libexec/thunderman-sleep-helper --sleep-prepare\n",
);

pub fn dropin_paths() -> Vec<PathBuf> {
    DROPIN_SERVICES
        .iter()
        .map(|service| {
            PathBuf::from(format!(
                "/etc/systemd/system/{service}.d/{DROPIN_FILENAME}"
            ))
        })
        .collect()
}

pub fn is_installed() -> bool {
    is_installed_in(
        &dropin_paths(),
        Path::new(SLEEP_HOOK_PATH),
        Path::new(HELPER_PATH),
    )
}

pub fn clear_error() {
    let _ = fs::remove_file(ERROR_PATH);
}

pub fn write_error(message: &str) -> Result<(), String> {
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    fs::write(ERROR_PATH, format!("{timestamp}\n{}\n", message.trim()))
        .map_err(|err| format!("writing {ERROR_PATH}: {err}"))?;
    let _ = fs::set_permissions(ERROR_PATH, fs::Permissions::from_mode(0o644));
    Ok(())
}

pub fn read_error() -> Option<(u64, String)> {
    let content = fs::read_to_string(ERROR_PATH).ok()?;
    parse_error(&content)
}

fn parse_error(content: &str) -> Option<(u64, String)> {
    let (timestamp, message) = content.split_once('\n')?;
    let timestamp = timestamp.trim().parse().ok()?;
    let message = message.trim();
    if message.is_empty() {
        None
    } else {
        Some((timestamp, message.to_owned()))
    }
}

fn is_installed_in(dropins: &[PathBuf], hook: &Path, helper: &Path) -> bool {
    let has_dropins = dropins.iter().all(|dropin| {
        fs::read_to_string(dropin)
            .map(|content| content == DROPIN_CONTENT)
            .unwrap_or(false)
    });
    let has_hook = fs::read_to_string(hook)
        .map(|content| content == SLEEP_HOOK_CONTENT)
        .unwrap_or(false)
        && fs::metadata(hook)
            .map(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
            .unwrap_or(false);
    let has_helper = fs::metadata(helper)
        .map(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
        .unwrap_or(false);
    has_dropins && has_hook && has_helper
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_path(name: &str) -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!(
            "thunderman-sleep-hook-{name}-{}-{nonce}",
            std::process::id()
        ))
    }

    #[test]
    fn dropins_cover_all_sleep_services() {
        let paths = dropin_paths();
        assert_eq!(paths.len(), DROPIN_SERVICES.len());
        assert!(paths
            .iter()
            .any(|path| path.ends_with("systemd-suspend.service.d/50-thunderman-egpu.conf")));
        assert!(paths.iter().any(|path| {
            path.ends_with("systemd-hibernate.service.d/50-thunderman-egpu.conf")
        }));
        assert!(paths.iter().any(|path| {
            path.ends_with("systemd-hybrid-sleep.service.d/50-thunderman-egpu.conf")
        }));
        assert!(paths.iter().any(|path| {
            path.ends_with("systemd-suspend-then-hibernate.service.d/50-thunderman-egpu.conf")
        }));
        assert_eq!(
            DROPIN_CONTENT,
            "[Service]\nExecStartPre=/usr/local/libexec/thunderman-sleep-helper --sleep-prepare\n"
        );
    }

    #[test]
    fn sleep_hook_handles_only_suspend_then_hibernate_stages() {
        assert!(SLEEP_HOOK_CONTENT.starts_with("#!/bin/sh\n"));
        assert!(SLEEP_HOOK_CONTENT.contains("suspend-then-hibernate"));
        assert!(SLEEP_HOOK_CONTENT.contains("SYSTEMD_SLEEP_ACTION"));
        assert!(SLEEP_HOOK_CONTENT
            .contains("exec /usr/local/libexec/thunderman-sleep-helper --sleep-prepare\n"));
    }

    #[test]
    fn parses_recorded_sleep_refusal() {
        let parsed = parse_error("1700000000\nSleep refused because GPU is in use.\n").unwrap();
        assert_eq!(parsed.0, 1700000000);
        assert_eq!(parsed.1, "Sleep refused because GPU is in use.");
        assert!(parse_error("bad\nmessage").is_none());
        assert!(parse_error("1700000000\n   \n").is_none());
    }

    #[test]
    fn installed_requires_all_dropins_hook_and_executable_helper() {
        let root = temp_path("root");
        fs::create_dir_all(&root).unwrap();
        let dropins: Vec<PathBuf> = DROPIN_SERVICES
            .iter()
            .map(|service| root.join(format!("{service}.conf")))
            .collect();
        let hook = root.join("system-sleep-hook");
        let helper = root.join("helper");
        assert!(!is_installed_in(&dropins, &hook, &helper));

        for dropin in &dropins {
            fs::write(dropin, DROPIN_CONTENT).unwrap();
        }
        fs::write(&hook, SLEEP_HOOK_CONTENT).unwrap();
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!is_installed_in(&dropins, &hook, &helper));

        fs::write(&helper, b"helper").unwrap();
        fs::set_permissions(&helper, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(!is_installed_in(&dropins, &hook, &helper));

        fs::set_permissions(&helper, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(is_installed_in(&dropins, &hook, &helper));

        fs::write(&dropins[1], "[Service]\nExecStartPre=/bin/true\n").unwrap();
        assert!(!is_installed_in(&dropins, &hook, &helper));

        fs::write(&dropins[1], DROPIN_CONTENT).unwrap();
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(!is_installed_in(&dropins, &hook, &helper));

        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(is_installed_in(&dropins, &hook, &helper));

        fs::remove_dir_all(&root).unwrap();
        assert!(!is_installed_in(&dropins, &hook, &helper));
    }
}
