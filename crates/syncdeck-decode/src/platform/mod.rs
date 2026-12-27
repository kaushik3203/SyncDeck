#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;

use crate::{DecodeError, HardwareVideoDecoder};
use syncdeck_protocol::VideoCodec;

/// Returns the selected OS hardware decoder backend identifier.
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

/// Instantiates the OS-native hardware video decoder.
pub fn create_decoder(codec: VideoCodec) -> Result<Box<dyn HardwareVideoDecoder>, DecodeError> {
    #[cfg(target_os = "windows")]
    {
        windows::create_decoder(codec)
    }
    #[cfg(target_os = "macos")]
    {
        macos::create_decoder(codec)
    }
    #[cfg(target_os = "linux")]
    {
        linux::create_decoder(codec)
    }
}
