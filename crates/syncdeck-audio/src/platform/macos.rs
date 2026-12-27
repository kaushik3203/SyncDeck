use crate::{AudioEndpoint, AudioError, AudioTrackRouter};
use syncdeck_protocol::AudioTrackKind;

pub const BACKEND_NAME: &str = "macos-coreaudio";

pub struct CoreAudioRouter;

impl AudioTrackRouter for CoreAudioRouter {
    fn backend_name(&self) -> &'static str {
        BACKEND_NAME
    }

    fn enumerate_output_devices(&self) -> Result<Vec<AudioEndpoint>, AudioError> {
        Ok(vec![AudioEndpoint {
            id: "default".to_string(),
            label: "macOS Default Output".to_string(),
            is_default: true,
        }])
    }

    fn assign_track_device(&mut self, _track: AudioTrackKind, _device_id: Option<String>) {}

    fn push_pcm_i16(
        &mut self,
        _track: AudioTrackKind,
        _sample_rate_hz: u32,
        _channels: u8,
        _pcm_i16_le: &[u8],
    ) -> Result<(), AudioError> {
        Ok(())
    }
}

pub fn create_router() -> Result<Box<dyn AudioTrackRouter>, AudioError> {
    Ok(Box::new(CoreAudioRouter))
}
