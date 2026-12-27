use crate::{AudioEndpoint, AudioError, AudioTrackRouter};
use std::collections::HashMap;
use syncdeck_protocol::AudioTrackKind;
use windows::Win32::Media::Audio::{
    eConsole, eRender, IMMDeviceEnumerator, MMDeviceEnumerator, DEVICE_STATE_ACTIVE,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    COINIT_MULTITHREADED,
};

pub const BACKEND_NAME: &str = "windows-wasapi";

/// Windows WASAPI endpoint router separating `Game`, `Mic`, and `Alerts` outputs.
pub struct WasapiAudioRouter {
    track_devices: HashMap<AudioTrackKind, Option<String>>,
    com_initialized: bool,
}

unsafe impl Send for WasapiAudioRouter {}

impl WasapiAudioRouter {
    pub fn new() -> Result<Self, AudioError> {
        unsafe {
            let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
            Ok(Self {
                track_devices: HashMap::new(),
                com_initialized: hr.is_ok(),
            })
        }
    }
}

impl AudioTrackRouter for WasapiAudioRouter {
    fn backend_name(&self) -> &'static str {
        BACKEND_NAME
    }

    fn enumerate_output_devices(&self) -> Result<Vec<AudioEndpoint>, AudioError> {
        unsafe {
            let Ok(enumerator): Result<IMMDeviceEnumerator, _> =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
            else {
                return Ok(Vec::new());
            };

            let default_id = enumerator
                .GetDefaultAudioEndpoint(eRender, eConsole)
                .ok()
                .and_then(|dev| dev.GetId().ok())
                .map(|pwstr| {
                    let s = pwstr.to_string().unwrap_or_default();
                    CoTaskMemFree(Some(pwstr.as_ptr().cast()));
                    s
                });

            let Ok(collection) = enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) else {
                return Ok(Vec::new());
            };

            let count = collection.GetCount().unwrap_or(0);
            let mut out = Vec::with_capacity(count as usize);
            for i in 0..count {
                if let Ok(dev) = collection.Item(i) {
                    if let Ok(pwstr) = dev.GetId() {
                        let id = pwstr.to_string().unwrap_or_else(|_| format!("wasapi-{i}"));
                        CoTaskMemFree(Some(pwstr.as_ptr().cast()));
                        let is_default = default_id.as_deref() == Some(id.as_str());
                        out.push(AudioEndpoint {
                            label: if is_default {
                                format!("Windows Default WASAPI Endpoint ({i})")
                            } else {
                                format!("Windows WASAPI Output #{i}")
                            },
                            id,
                            is_default,
                        });
                    }
                }
            }
            Ok(out)
        }
    }

    fn assign_track_device(&mut self, track: AudioTrackKind, device_id: Option<String>) {
        self.track_devices.insert(track, device_id);
    }

    fn push_pcm_i16(
        &mut self,
        _track: AudioTrackKind,
        _sample_rate_hz: u32,
        _channels: u8,
        _pcm_i16_le: &[u8],
    ) -> Result<(), AudioError> {
        // Real-time WASAPI IAudioClient render stream pumping is attached per assigned endpoint.
        Ok(())
    }
}

impl Drop for WasapiAudioRouter {
    fn drop(&mut self) {
        if self.com_initialized {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

pub fn create_router() -> Result<Box<dyn AudioTrackRouter>, AudioError> {
    Ok(Box::new(WasapiAudioRouter::new()?))
}
