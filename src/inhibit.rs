use std::process::{Child, Command, Stdio};

pub fn should_inhibit(prevent_enabled: bool, tb_gpu_attached: bool) -> bool {
    prevent_enabled && tb_gpu_attached
}

pub struct LidSwitchInhibitor {
    child: Option<Child>,
}

impl LidSwitchInhibitor {
    pub fn new() -> Self {
        Self { child: None }
    }

    pub fn is_held(&self) -> bool {
        self.child.is_some()
    }

    pub fn sync(&mut self, should_hold: bool) -> Result<(), String> {
        if should_hold {
            if let Some(child) = &mut self.child {
                match child.try_wait() {
                    Ok(None) => return Ok(()),
                    Ok(Some(status)) => {
                        self.child = None;
                        return Err(format!(
                            "lid-switch inhibitor exited unexpectedly ({status})"
                        ));
                    }
                    Err(err) => {
                        self.child = None;
                        return Err(format!("checking lid-switch inhibitor failed: {err}"));
                    }
                }
            }
            let child = Command::new("systemd-inhibit")
                .args([
                    "--what=handle-lid-switch",
                    "--who=Thunderman",
                    "--why=Thunderbolt eGPU attached",
                    "--mode=block",
                    "sleep",
                    "infinity",
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|err| format!("starting systemd-inhibit failed: {err}"))?;
            self.child = Some(child);
            Ok(())
        } else {
            self.release();
            Ok(())
        }
    }

    pub fn release(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for LidSwitchInhibitor {
    fn drop(&mut self) {
        self.release();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inhibitor_is_only_held_for_enabled_and_attached_egpu() {
        assert!(should_inhibit(true, true));
        assert!(!should_inhibit(true, false));
        assert!(!should_inhibit(false, true));
        assert!(!should_inhibit(false, false));
    }
}
