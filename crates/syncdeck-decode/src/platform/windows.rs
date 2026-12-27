use crate::{extract_h264_sps, DecodeError, DecodedFrame, HardwareVideoDecoder, PixelFormat};
use std::ptr;
use syncdeck_protocol::VideoCodec;
use windows::Win32::Media::MediaFoundation::{
    CLSID_MSH264DecoderMFT, IMFMediaType, IMFSample, IMFTransform, MFCreateMediaType,
    MFCreateMemoryBuffer, MFCreateSample, MFMediaType_Video, MFShutdown, MFStartup,
    MFVideoFormat_H264, MFVideoFormat_NV12, MFSTARTUP_NOSOCKET, MFT_MESSAGE_COMMAND_FLUSH,
    MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_OUTPUT_DATA_BUFFER,
    MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE, MF_LOW_LATENCY, MF_MT_MAJOR_TYPE,
    MF_MT_SUBTYPE, MF_VERSION,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};

pub const BACKEND_NAME: &str = "windows-d3d11-mediafoundation";

struct ComMfGuard {
    com_initialized: bool,
    mf_started: bool,
}

impl Drop for ComMfGuard {
    fn drop(&mut self) {
        unsafe {
            if self.mf_started {
                let _ = MFShutdown();
            }
            if self.com_initialized {
                CoUninitialize();
            }
        }
    }
}

/// Windows MediaFoundation hardware-assisted H.264 decoder outputting NV12 frames.
pub struct WindowsMediaFoundationDecoder {
    transform: IMFTransform,
    width: u32,
    height: u32,
    last_sps: Option<Vec<u8>>,
    _guard: ComMfGuard,
}

// MediaFoundation MFT pointers are only accessed sequentially via `&mut self`.
unsafe impl Send for WindowsMediaFoundationDecoder {}

impl WindowsMediaFoundationDecoder {
    pub fn new(codec: VideoCodec) -> Result<Self, DecodeError> {
        if codec != VideoCodec::H264 {
            return Err(DecodeError::UnsupportedCodec(codec));
        }

        unsafe {
            let hr_com = CoInitializeEx(None, COINIT_MULTITHREADED);
            let mut guard = ComMfGuard {
                com_initialized: hr_com.is_ok(),
                mf_started: false,
            };

            MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET)
                .map_err(|e| DecodeError::BackendInit(format!("MFStartup: {e}")))?;
            guard.mf_started = true;

            let transform = Self::create_h264_transform()?;

            Ok(Self {
                transform,
                width: 1920,
                height: 1080,
                last_sps: None,
                _guard: guard,
            })
        }
    }

    unsafe fn create_h264_transform() -> Result<IMFTransform, DecodeError> {
        let transform: IMFTransform =
            CoCreateInstance(&CLSID_MSH264DecoderMFT, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| DecodeError::BackendInit(format!("CoCreateInstance H264 MFT: {e}")))?;

        // Disable multi-frame reorder buffering so frames decode with minimal latency.
        if let Ok(attrs) = transform.GetAttributes() {
            let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);
        }

        let input_type: IMFMediaType = MFCreateMediaType()
            .map_err(|e| DecodeError::BackendInit(format!("MFCreateMediaType input: {e}")))?;
        input_type
            .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
            .map_err(|e| DecodeError::BackendInit(e.to_string()))?;
        input_type
            .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)
            .map_err(|e| DecodeError::BackendInit(e.to_string()))?;
        transform
            .SetInputType(0, &input_type, 0)
            .map_err(|e| DecodeError::BackendInit(format!("SetInputType: {e}")))?;

        Self::configure_nv12_output(&transform)?;

        transform
            .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
            .map_err(|e| DecodeError::BackendInit(format!("BEGIN_STREAMING: {e}")))?;
        transform
            .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
            .map_err(|e| DecodeError::BackendInit(format!("START_OF_STREAM: {e}")))?;

        Ok(transform)
    }

    fn recreate_transform(&mut self) -> Result<(), DecodeError> {
        unsafe {
            self.transform = Self::create_h264_transform()?;
            Ok(())
        }
    }

    unsafe fn configure_nv12_output(transform: &IMFTransform) -> Result<(), DecodeError> {
        let mut index = 0u32;
        while let Ok(avail) = transform.GetOutputAvailableType(0, index) {
            if let Ok(subtype) = avail.GetGUID(&MF_MT_SUBTYPE) {
                if subtype == MFVideoFormat_NV12 {
                    transform.SetOutputType(0, &avail, 0).map_err(|e| {
                        DecodeError::BackendInit(format!("SetOutputType NV12: {e}"))
                    })?;
                    return Ok(());
                }
            }
            index += 1;
        }
        Err(DecodeError::BackendInit(
            "no NV12 output media type offered by H.264 MFT".to_string(),
        ))
    }

    unsafe fn read_frame_dimensions(&mut self) {
        if let Ok(out_type) = self.transform.GetOutputCurrentType(0) {
            if let Ok(packed) =
                out_type.GetUINT64(&windows::Win32::Media::MediaFoundation::MF_MT_FRAME_SIZE)
            {
                let w = (packed >> 32) as u32;
                let h = (packed & 0xFFFF_FFFF) as u32;
                if w > 0 && h > 0 {
                    self.width = w;
                    self.height = h;
                }
            }
        }
    }
}

impl HardwareVideoDecoder for WindowsMediaFoundationDecoder {
    fn backend_name(&self) -> &'static str {
        BACKEND_NAME
    }

    fn decode(
        &mut self,
        annex_b_bytes: &[u8],
        pts_us: u64,
        codec: VideoCodec,
    ) -> Result<Option<DecodedFrame>, DecodeError> {
        if annex_b_bytes.is_empty() {
            return Err(DecodeError::EmptyInput);
        }
        if codec != VideoCodec::H264 {
            return Err(DecodeError::UnsupportedCodec(codec));
        }

        // Recreate MediaFoundation MFT when SPS changes (e.g., portrait <-> landscape rotation)
        // so the output NV12 dimensions and stride update immediately without stuck aspect ratio.
        if let Some(sps) = extract_h264_sps(annex_b_bytes) {
            if self.last_sps.as_ref().is_some_and(|prev| prev != &sps) {
                let _ = self.recreate_transform();
            }
            self.last_sps = Some(sps);
        }

        unsafe {
            let buffer = MFCreateMemoryBuffer(annex_b_bytes.len() as u32)
                .map_err(|e| DecodeError::DecodeFailed(e.to_string()))?;
            let mut dst_ptr = ptr::null_mut();
            buffer
                .Lock(&mut dst_ptr, None, None)
                .map_err(|e| DecodeError::DecodeFailed(e.to_string()))?;
            ptr::copy_nonoverlapping(annex_b_bytes.as_ptr(), dst_ptr, annex_b_bytes.len());
            buffer
                .Unlock()
                .map_err(|e| DecodeError::DecodeFailed(e.to_string()))?;
            buffer
                .SetCurrentLength(annex_b_bytes.len() as u32)
                .map_err(|e| DecodeError::DecodeFailed(e.to_string()))?;

            let sample: IMFSample =
                MFCreateSample().map_err(|e| DecodeError::DecodeFailed(e.to_string()))?;
            sample
                .AddBuffer(&buffer)
                .map_err(|e| DecodeError::DecodeFailed(e.to_string()))?;
            // MediaFoundation uses 100-nanosecond units.
            sample
                .SetSampleTime((pts_us * 10) as i64)
                .map_err(|e| DecodeError::DecodeFailed(e.to_string()))?;

            self.transform
                .ProcessInput(0, &sample, 0)
                .map_err(|e| DecodeError::DecodeFailed(format!("ProcessInput: {e}")))?;

            let mut latest_frame: Option<DecodedFrame> = None;

            loop {
                let info = self
                    .transform
                    .GetOutputStreamInfo(0)
                    .map_err(|e| DecodeError::DecodeFailed(e.to_string()))?;
                let out_sample: IMFSample =
                    MFCreateSample().map_err(|e| DecodeError::DecodeFailed(e.to_string()))?;
                let out_buf = MFCreateMemoryBuffer(info.cbSize.max(1920 * 1080 * 3 / 2))
                    .map_err(|e| DecodeError::DecodeFailed(e.to_string()))?;
                out_sample
                    .AddBuffer(&out_buf)
                    .map_err(|e| DecodeError::DecodeFailed(e.to_string()))?;

                let mut buffers = [MFT_OUTPUT_DATA_BUFFER {
                    dwStreamID: 0,
                    pSample: std::mem::ManuallyDrop::new(Some(out_sample.clone())),
                    dwStatus: 0,
                    pEvents: std::mem::ManuallyDrop::new(None),
                }];
                let mut status = 0u32;
                let res = self.transform.ProcessOutput(0, &mut buffers, &mut status);
                std::mem::ManuallyDrop::drop(&mut buffers[0].pSample);
                std::mem::ManuallyDrop::drop(&mut buffers[0].pEvents);

                match res {
                    Ok(()) => {
                        self.read_frame_dimensions();
                        let flat = out_sample
                            .ConvertToContiguousBuffer()
                            .map_err(|e| DecodeError::DecodeFailed(e.to_string()))?;
                        let mut ptr_out = ptr::null_mut();
                        let mut cur_len = 0u32;
                        flat.Lock(&mut ptr_out, None, Some(&mut cur_len))
                            .map_err(|e| DecodeError::DecodeFailed(e.to_string()))?;
                        let bytes = std::slice::from_raw_parts(ptr_out, cur_len as usize).to_vec();
                        let _ = flat.Unlock();

                        latest_frame = Some(DecodedFrame {
                            width: self.width,
                            height: self.height,
                            pts_us,
                            format: PixelFormat::Nv12,
                            data: bytes,
                        });
                    }
                    Err(err) if err.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                        Self::configure_nv12_output(&self.transform)?;
                        self.read_frame_dimensions();
                        continue;
                    }
                    Err(err) if err.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => {
                        return Ok(latest_frame);
                    }
                    Err(err) => {
                        return Err(DecodeError::DecodeFailed(format!("ProcessOutput: {err}")));
                    }
                }
            }
        }
    }

    fn flush(&mut self) {
        unsafe {
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
        }
    }
}

pub fn create_decoder(codec: VideoCodec) -> Result<Box<dyn HardwareVideoDecoder>, DecodeError> {
    Ok(Box::new(WindowsMediaFoundationDecoder::new(codec)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_foundation_h264_mft_initializes_on_windows() {
        let mut dec = WindowsMediaFoundationDecoder::new(VideoCodec::H264)
            .expect("Windows MediaFoundation H264 MFT must initialize");
        assert_eq!(dec.backend_name(), BACKEND_NAME);
        dec.flush();
    }
}
