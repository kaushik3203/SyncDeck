use super::{PlatformDiagnostics, SleepAssertion};
use std::process::Command;
use windows::Win32::System::Power::{
    SetThreadExecutionState, ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED,
};

pub const PLATFORM_NAME: &str = "windows";
const RULE_NAME: &str = "SyncDeck LAN Receiver";

struct WindowsSleepGuard {
    active: bool,
}

impl SleepAssertion for WindowsSleepGuard {
    fn is_active(&self) -> bool {
        self.active
    }
}

impl Drop for WindowsSleepGuard {
    fn drop(&mut self) {
        if self.active {
            unsafe {
                let _ = SetThreadExecutionState(ES_CONTINUOUS);
            }
        }
    }
}

pub fn inspect_firewall(tcp_port: u16, udp_port: u16) -> PlatformDiagnostics {
    let rule_present = Command::new("netsh")
        .args([
            "advfirewall",
            "firewall",
            "show",
            "rule",
            &format!("name={RULE_NAME}"),
        ])
        .output()
        .ok()
        .map(|o| o.status.success());

    let hint = match rule_present {
        Some(true) => format!("Windows Firewall rule '{RULE_NAME}' is configured."),
        _ => format!(
            "Run in Admin PowerShell if phone cannot connect: netsh advfirewall firewall add rule name=\"{RULE_NAME}\" dir=in action=allow protocol=TCP localport={tcp_port}; netsh advfirewall firewall add rule name=\"{RULE_NAME} UDP\" dir=in action=allow protocol=UDP localport={udp_port},5353"
        ),
    };

    PlatformDiagnostics {
        firewall_rule_present: rule_present,
        firewall_hint: hint,
    }
}

pub fn acquire_sleep_inhibit() -> Box<dyn SleepAssertion> {
    let prev = unsafe {
        SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED)
    };
    Box::new(WindowsSleepGuard {
        active: prev.0 != 0,
    })
}
