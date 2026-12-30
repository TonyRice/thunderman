use std::fs;
use std::path::Path;

pub const LID_CONFIG_PATH: &str = "/etc/systemd/logind.conf.d/99-lid.conf";
pub const LID_CONFIG_CONTENT: &str = concat!(
    "[Login]\n",
    "HandleLidSwitch=lock\n",
    "HandleLidSwitchExternalPower=lock\n",
    "HandleLidSwitchDocked=ignore\n"
);

pub fn is_enabled() -> bool {
    is_enabled_at(Path::new(LID_CONFIG_PATH))
}

pub fn is_enabled_at(path: &Path) -> bool {
    fs::read_to_string(path)
        .map(|content| content == LID_CONFIG_CONTENT)
        .unwrap_or(false)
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
            "thunderman-lid-{name}-{}-{nonce}",
            std::process::id()
        ))
    }

    #[test]
    fn config_content_matches_expected_logind_dropin() {
        assert_eq!(
            LID_CONFIG_CONTENT,
            "[Login]\nHandleLidSwitch=lock\nHandleLidSwitchExternalPower=lock\nHandleLidSwitchDocked=ignore\n"
        );
    }

    #[test]
    fn enabled_only_when_file_matches_managed_content() {
        let path = temp_path("enabled");
        assert!(!is_enabled_at(&path));

        fs::write(&path, LID_CONFIG_CONTENT).unwrap();
        assert!(is_enabled_at(&path));

        fs::write(&path, "[Login]\nHandleLidSwitch=suspend\n").unwrap();
        assert!(!is_enabled_at(&path));

        fs::remove_file(&path).unwrap();
        assert!(!is_enabled_at(&path));
    }
}
