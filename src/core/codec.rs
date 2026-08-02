// --------------------------------------------------------------------
// Codec de vídeo: conversão RGB->YUV420p (BT.601) mais codificador e
// decodificador H.264 baseados em openh264 (Cisco), sob uma trait independente
// de backend permitindo substituição futura (ex.: ffmpeg/VAAPI).
//
// Nota de design: diferente do protótipo Python (que fazia a viagem de ida e volta
// via PNG), convertemos RGB bruto diretamente para YUV420p para reduzir a latência
// por quadro. Melhorias de desempenho são portáveis em tempo de build: instale
// `nasm` para utilizar instruções assembly SIMD (embutidas no binário, escolhidas em runtime pela CPU).
// --------------------------------------------------------------------

use anyhow::{anyhow, Result};
use openh264::decoder::Decoder;
use openh264::encoder::{
    BitRate, Encoder, EncoderConfig, FrameRate, FrameType, IntraFramePeriod, Profile, UsageType,
};
use openh264::formats::{YUVBuffer, YUVSource};
use openh264::OpenH264API;

// ---- traits independentes de backend ----

/// Uma unidade de acesso H.264 codificada para um quadro de entrada.
pub struct EncodedFrame {
    pub data: Vec<u8>,
    pub is_keyframe: bool,
}

/// Um quadro decodificado como RGB8 empacotado (3 bytes por pixel).
pub struct DecodedFrame {
    pub width: usize,
    pub height: usize,
    pub rgb: Vec<u8>,
}

pub trait VideoEncoder {
    /// Codifica um quadro YUV420p. Retorna `None` quando o codificador o descarta.
    fn encode(&mut self, yuv420: &[u8]) -> Result<Option<EncodedFrame>>;
    /// Força o próximo quadro codificado a ser um keyframe IDR (recuperação de perdas).
    fn request_keyframe(&mut self);
}

pub trait VideoDecoder {
    /// Decodifica uma unidade NAL/acesso. Retorna `None` se nenhum quadro estiver pronto ainda.
    fn decode(&mut self, nal: &[u8]) -> Result<Option<DecodedFrame>>;
}

// ---- RGB -> YUV420p (BT.601, alcance total) ----

// Transformação Y: BT.601 full-range com precisão 16-bit, auto-vetorizável.
const YR: i32 = 19595;
const YG: i32 = 38470;
const YB: i32 = 7471;
const UR: i32 = -11057;
const UG: i32 = -21708;
const UB: i32 = 32765; // ajustado para soma zero (gray → 128)
const VR: i32 = 32768;
const VG: i32 = -27437;
const VB: i32 = -5331; // ajustado para soma zero (gray → 128)

/// Converte RGB8 empacotado para YUV420p planar usando aritmética inteira
/// (precisão 16-bit fixed-point, auto-vetorizável). Substitui a versão f32.
pub fn rgb_to_yuv420(rgb: &[u8], width: usize, height: usize) -> Result<Vec<u8>> {
    if !width.is_multiple_of(2) || !height.is_multiple_of(2) {
        return Err(anyhow!("dimensions must be even: {width}x{height}"));
    }
    let expected = width * height * 3;
    if rgb.len() != expected {
        return Err(anyhow!(
            "rgb buffer size mismatch: got {}, expected {expected}",
            rgb.len()
        ));
    }

    let y_size = width * height;
    let c_size = (width / 2) * (height / 2);
    let mut out = vec![0u8; y_size + 2 * c_size];
    let (y_plane, uv) = out.split_at_mut(y_size);
    let (u_plane, v_plane) = uv.split_at_mut(c_size);

    // Y — resolução total
    for i in 0..y_size {
        let r = rgb[i * 3] as i32;
        let g = rgb[i * 3 + 1] as i32;
        let b = rgb[i * 3 + 2] as i32;
        y_plane[i] = (((YR * r + YG * g + YB * b) >> 16).clamp(0, 255)) as u8;
    }

    // U/V subamostrados (média 2×2 → chroma)
    let cw = width / 2;
    for by in 0..(height / 2) {
        for bx in 0..cw {
            let mut sr = 0i32;
            let mut sg = 0i32;
            let mut sb = 0i32;
            for dy in 0..2 {
                for dx in 0..2 {
                    let px = (by * 2 + dy) * width + (bx * 2 + dx);
                    sr += rgb[px * 3] as i32;
                    sg += rgb[px * 3 + 1] as i32;
                    sb += rgb[px * 3 + 2] as i32;
                }
            }
            let r = sr / 4;
            let g = sg / 4;
            let b = sb / 4;
            let idx = by * cw + bx;
            u_plane[idx] = (((UR * r + UG * g + UB * b) >> 16) + 128).clamp(0, 255) as u8;
            v_plane[idx] = (((VR * r + VG * g + VB * b) >> 16) + 128).clamp(0, 255) as u8;
        }
    }

    Ok(out)
}

// ---- codificador openh264 ----

pub struct Openh264Encoder {
    encoder: Encoder,
    width: usize,
    height: usize,
    force_keyframe: bool,
}

impl Openh264Encoder {
    /// Cria um codificador H.264 baseline em tempo real de baixa latência.
    /// `gop` = período intra (keyframe) em quadros; 0 desabilita keyframes periódicos.
    pub fn new(width: usize, height: usize, fps: u32, bitrate: u32, gop: u32) -> Result<Self> {
        let bps = if bitrate == 0 {
            (width as u32 * height as u32 * 4).max(1_000_000)
        } else {
            bitrate
        };
        let config = EncoderConfig::new()
            .profile(Profile::Baseline)
            .usage_type(UsageType::ScreenContentRealTime)
            .max_frame_rate(FrameRate::from_hz(fps as f32))
            .bitrate(BitRate::from_bps(bps))
            .intra_frame_period(IntraFramePeriod::from_num_frames(gop))
            .adaptive_quantization(false)
            .background_detection(false)
            .num_threads(1);

        let encoder = Encoder::with_api_config(OpenH264API::from_source(), config)
            .map_err(|e| anyhow!("openh264 encoder init failed: {e}"))?;

        Ok(Self {
            encoder,
            width,
            height,
            force_keyframe: false,
        })
    }
}

impl VideoEncoder for Openh264Encoder {
    fn encode(&mut self, yuv420: &[u8]) -> Result<Option<EncodedFrame>> {
        let expected = self.width * self.height * 3 / 2;
        if yuv420.len() != expected {
            return Err(anyhow!(
                "yuv buffer size mismatch: got {}, expected {}",
                yuv420.len(),
                expected
            ));
        }

        if self.force_keyframe {
            self.encoder.force_intra_frame();
            self.force_keyframe = false;
        }

        let buffer = YUVBuffer::from_vec(yuv420.to_vec(), self.width, self.height);
        let bitstream = self
            .encoder
            .encode(&buffer)
            .map_err(|e| anyhow!("openh264 encode failed: {e}"))?;

        match bitstream.frame_type() {
            FrameType::Skip | FrameType::Invalid => Ok(None),
            ft => {
                let data = bitstream.to_vec();
                if data.is_empty() {
                    return Ok(None);
                }
                Ok(Some(EncodedFrame {
                    data,
                    is_keyframe: matches!(ft, FrameType::IDR | FrameType::I),
                }))
            }
        }
    }

    fn request_keyframe(&mut self) {
        self.force_keyframe = true;
    }
}

// ---- decodificador openh264 ----

pub struct Openh264Decoder {
    decoder: Decoder,
    buf: Vec<u8>, // reusado entre quadros (resize + write_rgb8, sem alloc extra)
}

impl Openh264Decoder {
    pub fn new() -> Result<Self> {
        let decoder = Decoder::new().map_err(|e| anyhow!("openh264 decoder init failed: {e}"))?;
        Ok(Self {
            decoder,
            buf: Vec::new(),
        })
    }
}

impl VideoDecoder for Openh264Decoder {
    fn decode(&mut self, nal: &[u8]) -> Result<Option<DecodedFrame>> {
        let maybe = self
            .decoder
            .decode(nal)
            .map_err(|e| anyhow!("openh264 decode failed: {e}"))?;
        let Some(yuv) = maybe else {
            return Ok(None);
        };
        let (width, height) = yuv.dimensions();
        let len = width * height * 3;
        // resize só realoca se len crescer; write_rgb8 sobrescreve todo o buffer.
        self.buf.resize(len, 0);
        yuv.write_rgb8(&mut self.buf);
        let rgb = self.buf.clone();
        Ok(Some(DecodedFrame { width, height, rgb }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yuv_size_is_correct() {
        let rgb = vec![0u8; 64 * 48 * 3];
        let yuv = rgb_to_yuv420(&rgb, 64, 48).unwrap();
        assert_eq!(yuv.len(), 64 * 48 * 3 / 2);
    }

    #[test]
    fn black_frame_maps_to_y0_u128_v128() {
        let rgb = vec![0u8; 4 * 4 * 3];
        let yuv = rgb_to_yuv420(&rgb, 4, 4).unwrap();
        let y_size = 4 * 4;
        let c_size = 2 * 2;
        assert!(yuv[..y_size].iter().all(|&v| v == 0));
        assert!(yuv[y_size..y_size + c_size].iter().all(|&v| v == 128));
        assert!(yuv[y_size + c_size..].iter().all(|&v| v == 128));
    }

    #[test]
    fn white_frame_maps_to_y255_u128_v128() {
        let rgb = vec![255u8; 4 * 4 * 3];
        let yuv = rgb_to_yuv420(&rgb, 4, 4).unwrap();
        let y_size = 4 * 4;
        let c_size = 2 * 2;
        assert!(yuv[..y_size].iter().all(|&v| v == 255));
        assert!(yuv[y_size..y_size + c_size].iter().all(|&v| v == 128));
        assert!(yuv[y_size + c_size..].iter().all(|&v| v == 128));
    }

    #[test]
    fn odd_dimensions_error() {
        assert!(rgb_to_yuv420(&[0; 9], 3, 3).is_err());
    }

    #[test]
    fn wrong_buffer_size_error() {
        assert!(rgb_to_yuv420(&[0; 10], 4, 4).is_err());
    }

    fn solid_rgb(width: usize, height: usize, color: [u8; 3]) -> Vec<u8> {
        let mut v = Vec::with_capacity(width * height * 3);
        for _ in 0..width * height {
            v.extend_from_slice(&color);
        }
        v
    }

    #[test]
    fn first_frame_is_keyframe_second_is_pframe() {
        let (w, h) = (64usize, 64usize);
        let mut enc = Openh264Encoder::new(w, h, 30, 0, 300).unwrap();

        let yuv1 = rgb_to_yuv420(&solid_rgb(w, h, [30, 60, 90]), w, h).unwrap();
        let f1 = enc.encode(&yuv1).unwrap().expect("frame 1");
        assert!(f1.is_keyframe, "first frame must be IDR");
        assert!(!f1.data.is_empty());

        let yuv2 = rgb_to_yuv420(&solid_rgb(w, h, [31, 61, 91]), w, h).unwrap();
        let f2 = enc.encode(&yuv2).unwrap().expect("frame 2");
        assert!(!f2.is_keyframe, "second frame should be a P-frame");
    }

    #[test]
    fn request_keyframe_forces_idr() {
        let (w, h) = (64usize, 64usize);
        let mut enc = Openh264Encoder::new(w, h, 30, 0, 300).unwrap();
        let yuv = rgb_to_yuv420(&solid_rgb(w, h, [10, 20, 30]), w, h).unwrap();
        enc.encode(&yuv).unwrap().unwrap(); // IDR
        enc.encode(&yuv).unwrap().unwrap(); // P
        enc.request_keyframe();
        let f = enc.encode(&yuv).unwrap().expect("forced frame");
        assert!(f.is_keyframe, "request_keyframe should force an IDR");
    }

    #[test]
    fn encode_decode_round_trip() {
        let (w, h) = (64usize, 64usize);
        let mut enc = Openh264Encoder::new(w, h, 30, 0, 300).unwrap();
        let mut dec = Openh264Decoder::new().unwrap();

        let rgb = solid_rgb(w, h, [120, 130, 140]);
        let yuv = rgb_to_yuv420(&rgb, w, h).unwrap();

        let mut decoded = None;
        for _ in 0..5 {
            let frame = enc.encode(&yuv).unwrap().expect("encoded frame");
            if let Some(d) = dec.decode(&frame.data).unwrap() {
                decoded = Some(d);
                break;
            }
        }

        let d = decoded.expect("decoder should produce a frame");
        assert_eq!(d.width, w);
        assert_eq!(d.height, h);
        assert_eq!(d.rgb.len(), w * h * 3);
    }

    #[test]
    fn yuv_size_mismatch_on_encode_errors() {
        let mut enc = Openh264Encoder::new(64, 64, 30, 0, 300).unwrap();
        assert!(enc.encode(&[0u8; 10]).is_err());
    }
}
