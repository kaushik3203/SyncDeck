#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;

/// Snapshot of OS-specific firewall and sleep-prevention readiness.
#[derive(Debug, Clone)]
pub struct PlatformDiagnostics {
    pub firewall_rule_present: Option<bool>,
    pub firewall_hint: String,
}

/// Active sleep/display-off prevention handle. Dropping releases the assertion.
pub trait SleepAssertion: Send {
    fn is_active(&self) -> bool;
}

/// Returns the active desktop platform identifier.
pub fn platform_name() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        windows::PLATFORM_NAME
    }
    #[cfg(target_os = "macos")]
    {
        macos::PLATFORM_NAME
    }
    #[cfg(target_os = "linux")]
    {
        linux::PLATFORM_NAME
    }
}

/// Checks local firewall readiness and provides an OS-specific setup command if needed.
pub fn inspect_firewall(tcp_port: u16, udp_port: u16) -> PlatformDiagnostics {
    #[cfg(target_os = "windows")]
    {
        windows::inspect_firewall(tcp_port, udp_port)
    }
    #[cfg(target_os = "macos")]
    {
        macos::inspect_firewall(tcp_port, udp_port)
    }
    #[cfg(target_os = "linux")]
    {
        linux::inspect_firewall(tcp_port, udp_port)
    }
}

/// Prevents PC sleep and display dimming during an active cast session.
pub fn acquire_sleep_inhibit() -> Box<dyn SleepAssertion> {
    #[cfg(target_os = "windows")]
    {
        windows::acquire_sleep_inhibit()
    }
    #[cfg(target_os = "macos")]
    {
        macos::acquire_sleep_inhibit()
    }
    #[cfg(target_os = "linux")]
    {
        linux::acquire_sleep_inhibit()
    }
}
