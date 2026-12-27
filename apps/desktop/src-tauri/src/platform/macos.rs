use super::{PlatformDiagnostics, SleepAssertion};
use std::process::{Child, Command};

pub const PLATFORM_NAME: &str = "macos";

struct CaffeinateGuard {
    child: Option<Child>,
}

impl SleepAssertion for CaffeinateGuard {
    fn is_active(&self) -> bool {
        self.child.is_some()
    }
}

impl Drop for CaffeinateGuard {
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
            "Allow incoming connections when prompted by macOS Application Firewall & Local Network privacy (TCP {tcp_port}, UDP {udp_port}/5353)."
        ),
    }
}

pub fn acquire_sleep_inhibit() -> Box<dyn SleepAssertion> {
    let pid = std::process::id().to_string();
    let child = Command::new("caffeinate")
        .args(["-d", "-i", "-w", &pid])
        .spawn()
        .ok();
    Box::new(CaffeinateGuard { child })
}
