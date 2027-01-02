use std::env;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

const UNIT_NAME: &str = "thunderman.service";

pub(crate) fn config_home() -> PathBuf {
    if let Some(value) = env::var_os("XDG_CONFIG_HOME").filter(|value| !value.is_empty()) {
        return PathBuf::from(value);
    }
    env::var_os("HOME")
        .map(|home| PathBuf::from(home).join(".config"))
        .unwrap_or_else(|| PathBuf::from(".config"))
}

pub fn xdg_autostart_path() -> PathBuf {
    config_home().join("autostart").join("thunderman.desktop")
}

pub fn systemd_unit_path() -> PathBuf {
    config_home()
        .join("systemd")
        .join("user")
        .join(UNIT_NAME)
}

fn systemd_user_dir() -> PathBuf {
    config_home().join("systemd").join("user")
}

fn systemd_available() -> bool {
    (Path::new("/usr/bin/systemctl").is_file() || Path::new("/bin/systemctl").is_file())
        && Path::new("/run/systemd/system").is_dir()
}

fn current_executable() -> String {
    env::current_exe()
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_else(|_| {
            env::var_os("HOME")
                .map(|home| {
                    PathBuf::from(home)
                        .join(".local/bin/thunderman")
                        .to_string_lossy()
                        .into_owned()
                })
                .unwrap_or_else(|| "thunderman".to_owned())
        })
}

fn quote_exec_path(path: &str) -> String {
    let safe = !path.is_empty()
        && path
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || "/._-+".contains(ch));
    if safe {
        path.to_owned()
    } else {
        format!(
            "\"{}\"",
            path.replace('\\', "\\\\")
                .replace('"', "\\\"")
                .replace('$', "\\$")
                .replace('`', "\\`")
        )
    }
}

fn quote_systemd_exec(path: &str) -> String {
    let safe = !path.is_empty()
        && path
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || "/._-+".contains(ch));
    if safe {
        path.to_owned()
    } else {
        format!(
            "\"{}\"",
            path.replace('\\', "\\\\")
                .replace('"', "\\\"")
                .replace('%', "%%")
        )
    }
}

pub fn xdg_autostart_entry(executable: &str) -> String {
    format!(
        "[Desktop Entry]\n\
Type=Application\n\
Name=Thunderman\n\
Comment=Manage Thunderbolt devices and safely eject external NVMe drives\n\
Exec={} --hidden\n\
Icon=com.local.thunderman\n\
Terminal=false\n\
Categories=Utility;\n\
Keywords=thunderbolt;usb4;nvme;eject;unmount;storage;pcie;\n\
NoDisplay=true\n\
X-GNOME-Autostart-enabled=true\n\
X-GNOME-Autostart-Delay=2\n",
        quote_exec_path(executable)
    )
}

pub fn systemd_unit_entry(executable: &str) -> String {
    format!(
        "[Unit]\n\
Description=Thunderman Thunderbolt device tray\n\
After=graphical-session.target\n\
PartOf=graphical-session.target\n\
\n\
[Service]\n\
Type=simple\n\
ExecStart={} --hidden\n\
Restart=on-failure\n\
RestartSec=3\n\
\n\
[Install]\n\
WantedBy=graphical-session.target\n",
        quote_systemd_exec(executable)
    )
}

fn systemd_enabled_link_exists() -> bool {
    let dir = systemd_user_dir();
    let Ok(entries) = fs::read_dir(&dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.ends_with(".wants") {
            let link = entry.path().join(UNIT_NAME);
            if fs::symlink_metadata(link).is_ok() {
                return true;
            }
        }
    }
    false
}

pub fn is_enabled() -> bool {
    if systemd_available() {
        systemd_enabled_link_exists()
    } else {
        xdg_autostart_path().is_file()
    }
}

fn run_systemctl(args: &[&str]) -> Result<(), String> {
    let output = Command::new("systemctl")
        .arg("--user")
        .args(args)
        .output()
        .map_err(|err| format!("running systemctl --user {}: {err}", args.join(" ")))?;
    if output.status.success() {
        Ok(())
    } else {
        let detail = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        let detail = if detail.is_empty() {
            String::from_utf8_lossy(&output.stdout).trim().to_owned()
        } else {
            detail
        };
        Err(format!(
            "systemctl --user {} failed: {}",
            args.join(" "),
            if detail.is_empty() {
                format!("exit status {:?}", output.status.code())
            } else {
                detail
            }
        ))
    }
}

fn remove_file_if_present(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(format!("removing {}: {err}", path.display())),
    }
}

fn set_enabled_systemd(enabled: bool) -> Result<(), String> {
    let xdg_path = xdg_autostart_path();
    if enabled {
        let unit_path = systemd_unit_path();
        if let Some(parent) = unit_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|err| format!("creating {}: {err}", parent.display()))?;
        }
        fs::write(&unit_path, systemd_unit_entry(&current_executable()))
            .map_err(|err| format!("writing {}: {err}", unit_path.display()))?;
        let _ = fs::set_permissions(&unit_path, fs::Permissions::from_mode(0o644));
        remove_file_if_present(&xdg_path)?;
        run_systemctl(&["daemon-reload"])?;
        run_systemctl(&["enable", UNIT_NAME])?;
        if !systemd_enabled_link_exists() {
            return Err(format!(
                "systemctl --user enable {UNIT_NAME} did not create an enablement link"
            ));
        }
        Ok(())
    } else {
        if systemd_enabled_link_exists() {
            run_systemctl(&["disable", UNIT_NAME])?;
        }
        remove_file_if_present(&xdg_path)?;
        Ok(())
    }
}

fn set_enabled_xdg(enabled: bool) -> Result<(), String> {
    let path = xdg_autostart_path();
    if enabled {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|err| format!("creating {}: {err}", parent.display()))?;
        }
        fs::write(&path, xdg_autostart_entry(&current_executable()))
            .map_err(|err| format!("writing {}: {err}", path.display()))?;
        let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o644));
    } else {
        remove_file_if_present(&path)?;
    }
    Ok(())
}

pub fn set_enabled(enabled: bool) -> Result<(), String> {
    if systemd_available() {
        set_enabled_systemd(enabled)
    } else {
        set_enabled_xdg(enabled)
    }
}

pub fn backend_label() -> &'static str {
    if systemd_available() {
        "systemd user service (thunderman.service)"
    } else {
        "XDG autostart (~/.config/autostart/thunderman.desktop)"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn systemd_unit_starts_hidden_at_graphical_session() {
        let entry = systemd_unit_entry("/usr/local/bin/thunderman");
        assert!(entry.contains("ExecStart=/usr/local/bin/thunderman --hidden\n"));
        assert!(entry.contains("After=graphical-session.target\n"));
        assert!(entry.contains("WantedBy=graphical-session.target\n"));
        assert!(entry.contains("Restart=on-failure\n"));
    }

    #[test]
    fn systemd_unit_quotes_paths_with_spaces() {
        let entry = systemd_unit_entry("/tmp/My Apps/thunderman");
        assert!(entry.contains("ExecStart=\"/tmp/My Apps/thunderman\" --hidden\n"));
    }

    #[test]
    fn xdg_fallback_entry_starts_hidden_via_autostart() {
        let entry = xdg_autostart_entry("/usr/local/bin/thunderman");
        assert!(entry.contains("Exec=/usr/local/bin/thunderman --hidden\n"));
        assert!(entry.contains("Icon=com.local.thunderman\n"));
        assert!(entry.contains("X-GNOME-Autostart-enabled=true\n"));
        assert!(entry.contains("X-GNOME-Autostart-Delay=2\n"));
    }
}
