use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

pub const HELPER_PATH: &str = "/usr/local/libexec/thunderman-sleep-helper";
pub const DROPIN_PATH: &str =
    "/etc/systemd/system/systemd-suspend.service.d/50-thunderman-egpu.conf";
pub const ERROR_PATH: &str = "/run/thunderman-sleep-error";
pub const DROPIN_CONTENT: &str = concat!(
    "[Service]\n",
    "ExecStartPre=/usr/local/libexec/thunderman-sleep-helper --sleep-prepare\n"
);

pub fn is_installed() -> bool {
    is_installed_at(Path::new(DROPIN_PATH), Path::new(HELPER_PATH))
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

pub fn is_installed_at(dropin: &Path, helper: &Path) -> bool {
    let has_dropin = fs::read_to_string(dropin)
        .map(|content| content == DROPIN_CONTENT)
        .unwrap_or(false);
    let has_helper = fs::metadata(helper)
        .map(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
        .unwrap_or(false);
    has_dropin && has_helper
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_path(name: &str) -> std::path::PathBuf {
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
    fn dropin_runs_the_pre_suspend_helper() {
        assert_eq!(
            DROPIN_CONTENT,
            "[Service]\nExecStartPre=/usr/local/libexec/thunderman-sleep-helper --sleep-prepare\n"
        );
    }

    #[test]
    fn parses_recorded_sleep_refusal() {
        let parsed = parse_error("1700000000\nSuspend refused because GPU is in use.\n").unwrap();
        assert_eq!(parsed.0, 1700000000);
        assert_eq!(parsed.1, "Suspend refused because GPU is in use.");
        assert!(parse_error("bad\nmessage").is_none());
        assert!(parse_error("1700000000\n   \n").is_none());
    }

    #[test]
    fn installed_requires_exact_dropin_and_executable_helper() {
        let dropin = temp_path("dropin");
        let helper = temp_path("helper");
        assert!(!is_installed_at(&dropin, &helper));

        fs::write(&dropin, DROPIN_CONTENT).unwrap();
        assert!(!is_installed_at(&dropin, &helper));

        fs::write(&helper, b"helper").unwrap();
        fs::set_permissions(&helper, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(!is_installed_at(&dropin, &helper));

        fs::set_permissions(&helper, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(is_installed_at(&dropin, &helper));

        fs::write(&dropin, "[Service]\nExecStartPre=/bin/true\n").unwrap();
        assert!(!is_installed_at(&dropin, &helper));

        fs::remove_file(&dropin).unwrap();
        fs::remove_file(&helper).unwrap();
        assert!(!is_installed_at(&dropin, &helper));
    }
}
