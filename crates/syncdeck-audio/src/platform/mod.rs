#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;

use crate::{AudioError, AudioTrackRouter};

/// Returns the selected OS audio routing backend identifier.
pub fn backend_name() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        windows::BACKEND_NAME
    }
    #[cfg(target_os = "macos")]
    {
        macos::BACKEND_NAME
    }
    #[cfg(target_os = "linux")]
    {
        linux::BACKEND_NAME
    }
}

/// Instantiates the OS-isolated audio track router.
pub fn create_router() -> Result<Box<dyn AudioTrackRouter>, AudioError> {
    #[cfg(target_os = "windows")]
    {
        windows::create_router()
    }
    #[cfg(target_os = "macos")]
    {
        macos::create_router()
    }
    #[cfg(target_os = "linux")]
    {
        linux::create_router()
    }
}
