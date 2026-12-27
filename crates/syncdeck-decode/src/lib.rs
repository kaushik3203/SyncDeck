//! OS-isolated hardware video decoding pipeline (D3D11VA/MediaFoundation, VideoToolbox, VA-API/NVDEC).

pub mod platform;

use std::fmt;
use syncdeck_protocol::VideoCodec;

/// Pixel layout produced by hardware video decoders.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelFormat {
    Rgba8,
    Nv12,
}

/// Decoded video frame ready for GPU texture upload in `syncdeck-obs-output`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedFrame {
    pub width: u32,
    pub height: u32,
    pub pts_us: u64,
    pub format: PixelFormat,
    pub data: Vec<u8>,
}

impl DecodedFrame {
    /// Converts `Nv12` (or returns cloned `Rgba8`) into tightly packed RGBA8 bytes.
    pub fn to_rgba8(&self) -> Vec<u8> {
        match self.format {
            PixelFormat::Rgba8 => self.data.clone(),
            PixelFormat::Nv12 => nv12_to_rgba8(self.width, self.height, &self.data),
        }
    }
}

/// Errors emitted by hardware or Annex-B video decoding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodeError {
    EmptyInput,
    UnsupportedCodec(VideoCodec),
    BackendInit(String),
    DecodeFailed(String),
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyInput => write!(f, "cannot decode empty video frame"),
            Self::UnsupportedCodec(codec) => write!(f, "unsupported codec: {codec:?}"),
            Self::BackendInit(msg) => write!(f, "decoder init failed: {msg}"),
            Self::DecodeFailed(msg) => write!(f, "decoder process failed: {msg}"),
        }
    }
}

impl std::error::Error for DecodeError {}

/// Common interface implemented by OS-specific hardware decoders (`windows`, `macos`, `linux`).
pub trait HardwareVideoDecoder: Send {
    fn backend_name(&self) -> &'static str;
    fn decode(
        &mut self,
        annex_b_bytes: &[u8],
        pts_us: u64,
        codec: VideoCodec,
    ) -> Result<Option<DecodedFrame>, DecodeError>;
    fn flush(&mut self);
}

/// Returns the active hardware decoder backend name for the current OS.
pub fn active_backend_name() -> &'static str {
    platform::backend_name()
}

/// Creates the default OS hardware video decoder for `codec`.
pub fn create_hardware_decoder(
    codec: VideoCodec,
) -> Result<Box<dyn HardwareVideoDecoder>, DecodeError> {
    platform::create_decoder(codec)
}

/// Extracts the first H.264 SPS NAL unit bytes (if present) for dynamic resolution-change detection.
pub fn extract_h264_sps(data: &[u8]) -> Option<Vec<u8>> {
    let mut i = 0usize;
    let mut sps_start: Option<usize> = None;
    while i + 3 < data.len() {
        let start_len = if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            3
        } else if i + 4 < data.len()
            && data[i] == 0
            && data[i + 1] == 0
            && data[i + 2] == 0
            && data[i + 3] == 1
        {
            4
        } else {
            i += 1;
            continue;
        };

        if let Some(start) = sps_start {
            return Some(data[start..i].to_vec());
        }
        if (data[i + start_len] & 0x1F) == 7 {
            sps_start = Some(i + start_len);
        }
        i += start_len + 1;
    }
    sps_start.map(|s| data[s..].to_vec())
}

/// Summary of Annex-B NAL units present in an encoded frame.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct AnnexBInspection {
    pub nal_count: usize,
    pub has_h264_sps: bool,
    pub has_h264_pps: bool,
    pub has_h264_idr: bool,
}

/// Scans an H.264 Annex-B byte buffer for start codes and key NAL unit types.
pub fn inspect_h264_annex_b(data: &[u8]) -> AnnexBInspection {
    let mut info = AnnexBInspection::default();
    let mut i = 0usize;
    while i + 3 < data.len() {
        let start_len = if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            3
        } else if i + 4 < data.len()
            && data[i] == 0
            && data[i + 1] == 0
            && data[i + 2] == 0
            && data[i + 3] == 1
        {
            4
        } else {
            i += 1;
            continue;
        };

        let nal_header = data[i + start_len];
        let nal_type = nal_header & 0x1F;
        info.nal_count += 1;
        match nal_type {
            7 => info.has_h264_sps = true,
            8 => info.has_h264_pps = true,
            5 => info.has_h264_idr = true,
            _ => {}
        }
        i += start_len + 1;
    }
    info
}

/// Converts NV12 (`Y` plane followed by interleaved `UV` plane) to RGBA8 using BT.709 coefficients.
pub fn nv12_to_rgba8(width: u32, height: u32, nv12: &[u8]) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    let y_len = w * h;
    let expected = y_len + (w * h) / 2;
    let mut rgba = vec![0u8; w * h * 4];
    if nv12.len() < expected || w == 0 || h == 0 {
        return rgba;
    }

    let y_plane = &nv12[..y_len];
    let uv_plane = &nv12[y_len..];

    for row in 0..h {
        for col in 0..w {
            let y = f32::from(y_plane[row * w + col]);
            let uv_idx = (row / 2) * w + (col & !1);
            let u = f32::from(uv_plane[uv_idx]) - 128.0;
            let v = f32::from(uv_plane[uv_idx + 1]) - 128.0;

            let r = (y + 1.5748 * v).clamp(0.0, 255.0) as u8;
            let g = (y - 0.1873 * u - 0.4681 * v).clamp(0.0, 255.0) as u8;
            let b = (y + 1.8556 * u).clamp(0.0, 255.0) as u8;

            let dst = (row * w + col) * 4;
            rgba[dst] = r;
            rgba[dst + 1] = g;
            rgba[dst + 2] = b;
            rgba[dst + 3] = 255;
        }
    }
    rgba
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inspects_h264_annex_b_sps_pps_idr() {
        let sample = [
            0x00, 0x00, 0x00, 0x01, 0x67, 0x42, // SPS (type 7)
            0x00, 0x00, 0x00, 0x01, 0x68, 0xCE, // PPS (type 8)
            0x00, 0x00, 0x01, 0x65, 0x88, // IDR (type 5)
        ];
        let parsed = inspect_h264_annex_b(&sample);
        assert_eq!(parsed.nal_count, 3);
        assert!(parsed.has_h264_sps);
        assert!(parsed.has_h264_pps);
        assert!(parsed.has_h264_idr);
        assert_eq!(extract_h264_sps(&sample), Some(vec![0x67, 0x42]));
    }

    #[test]
    fn converts_nv12_to_rgba8_cleanly() {
        // 2x2 neutral gray frame (Y=128, U=128, V=128)
        let nv12 = vec![128, 128, 128, 128, 128, 128];
        let rgba = nv12_to_rgba8(2, 2, &nv12);
        assert_eq!(rgba.len(), 16);
        assert_eq!(&rgba[0..4], &[128, 128, 128, 255]);
    }
}
