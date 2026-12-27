use crate::{DecodeError, DecodedFrame, HardwareVideoDecoder};
use syncdeck_protocol::VideoCodec;

pub const BACKEND_NAME: &str = "linux-vaapi-nvdec";

pub struct LinuxHardwareDecoder;

impl HardwareVideoDecoder for LinuxHardwareDecoder {
    fn backend_name(&self) -> &'static str {
        BACKEND_NAME
    }

    fn decode(
        &mut self,
        annex_b_bytes: &[u8],
        _pts_us: u64,
        _codec: VideoCodec,
    ) -> Result<Option<DecodedFrame>, DecodeError> {
        if annex_b_bytes.is_empty() {
            return Err(DecodeError::EmptyInput);
        }
        Ok(None)
    }

    fn flush(&mut self) {}
}

pub fn create_decoder(_codec: VideoCodec) -> Result<Box<dyn HardwareVideoDecoder>, DecodeError> {
    Ok(Box::new(LinuxHardwareDecoder))
}
