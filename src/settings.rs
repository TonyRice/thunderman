use crate::startup;
use serde::{Deserialize, Serialize};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Settings {
    #[serde(default)]
    pub show_internal_devices: bool,
    #[serde(default)]
    pub login_startup_initialized: bool,
    #[serde(default = "default_true")]
    pub pause_lid_suspend_with_egpu: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            show_internal_devices: false,
            login_startup_initialized: false,
            pause_lid_suspend_with_egpu: true,
        }
    }
}

pub fn settings_path() -> PathBuf {
    startup::config_home().join("thunderman").join("settings.json")
}

pub fn load() -> Settings {
    fs::read_to_string(settings_path())
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

pub fn save(settings: &Settings) -> Result<(), String> {
    let path = settings_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|err| format!("creating {}: {err}", parent.display()))?;
    }
    let json = serde_json::to_string_pretty(settings)
        .map_err(|err| format!("serializing settings: {err}"))?;
    fs::write(&path, format!("{json}\n"))
        .map_err(|err| format!("writing {}: {err}", path.display()))?;
    let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o644));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_hide_internal_devices_and_require_startup_init() {
        let settings = Settings::default();
        assert!(!settings.show_internal_devices);
        assert!(!settings.login_startup_initialized);
        assert!(settings.pause_lid_suspend_with_egpu);
    }

    #[test]
    fn settings_round_trip_json() {
        let settings = Settings {
            show_internal_devices: true,
            login_startup_initialized: true,
            pause_lid_suspend_with_egpu: false,
        };
        let json = serde_json::to_string(&settings).unwrap();
        let parsed: Settings = serde_json::from_str(&json).unwrap();
        assert!(parsed.show_internal_devices);
        assert!(parsed.login_startup_initialized);
        assert!(!parsed.pause_lid_suspend_with_egpu);
    }

    #[test]
    fn old_settings_files_enable_egpu_lid_pause_by_default() {
        let parsed: Settings =
            serde_json::from_str(r#"{"show_internal_devices":false,"login_startup_initialized":true}"#)
                .unwrap();
        assert!(parsed.pause_lid_suspend_with_egpu);
    }
}
