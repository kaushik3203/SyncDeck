use super::{PlatformDiagnostics, SleepAssertion};
use std::process::{Child, Command};

pub const PLATFORM_NAME: &str = "linux";

struct SystemdInhibitGuard {
    child: Option<Child>,
}

impl SleepAssertion for SystemdInhibitGuard {
    fn is_active(&self) -> bool {
        self.child.is_some()
    }
}

impl Drop for SystemdInhibitGuard {
    fn drop(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

pub fn inspect_firewall(tcp_port: u16, udp_port: u16) -> PlatformDiagnostics {
    PlatformDiagnostics {
        firewall_rule_present: None,
        firewall_hint: format!(
            "If using UFW/firewalld, allow LAN subnet ports: sudo ufw allow {tcp_port}/tcp && sudo ufw allow {udp_port}/udp && sudo ufw allow 5353/udp"
        ),
    }
}

pub fn acquire_sleep_inhibit() -> Box<dyn SleepAssertion> {
    let child = Command::new("systemd-inhibit")
        .args([
            "--what=idle:sleep",
            "--who=SyncDeck",
            "--why=Active LAN Cast",
            "sleep",
            "infinity",
        ])
        .spawn()
        .ok();
    Box::new(SystemdInhibitGuard { child })
}
