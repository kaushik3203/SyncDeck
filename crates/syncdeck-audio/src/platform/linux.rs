use crate::{AudioEndpoint, AudioError, AudioTrackRouter};
use syncdeck_protocol::AudioTrackKind;

pub const BACKEND_NAME: &str = "linux-pipewire-pulse";

pub struct PipeWireRouter;

impl AudioTrackRouter for PipeWireRouter {
    fn backend_name(&self) -> &'static str {
        BACKEND_NAME
    }

    fn enumerate_output_devices(&self) -> Result<Vec<AudioEndpoint>, AudioError> {
        Ok(vec![
            AudioEndpoint {
                id: "syncdeck-game".to_string(),
                label: "PipeWire Virtual Sink (SyncDeck Game)".to_string(),
                is_default: true,
            },
            AudioEndpoint {
                id: "syncdeck-mic".to_string(),
                label: "PipeWire Virtual Sink (SyncDeck Mic)".to_string(),
                is_default: false,
            },
            AudioEndpoint {
                id: "syncdeck-alerts".to_string(),
                label: "PipeWire Virtual Sink (SyncDeck Alerts)".to_string(),
                is_default: false,
            },
        ])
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
    Ok(Box::new(PipeWireRouter))
}
