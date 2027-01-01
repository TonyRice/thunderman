use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

pub const HELPER_PATH: &str = "/usr/local/libexec/thunderman-sleep-helper";
pub const DROPIN_PATH: &str =
    "/etc/systemd/system/systemd-suspend.service.d/50-thunderman-egpu.conf";
pub const DROPIN_CONTENT: &str = concat!(
    "[Service]\n",
    "ExecStartPre=/usr/local/libexec/thunderman-sleep-helper --sleep-prepare\n"
);

pub fn is_installed() -> bool {
    is_installed_at(Path::new(DROPIN_PATH), Path::new(HELPER_PATH))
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
