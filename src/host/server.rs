// --------------------------------------------------------------------
// Serviço do host: captura a tela, codifica para H.264 e transmite para
// um cliente conectado sobre o transporte UDP criptografado; recebe eventos
// de entrada e os injeta localmente. Exposto como um serviço gerável (spawnable)
// com um manipulador de controle e um canal de eventos para que qualquer frontend
// (GUI/CLI) possa operá-lo sem conhecer os detalhes internos.
// --------------------------------------------------------------------

use std::net::SocketAddr;
use std::sync::mpsc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;

use crate::core::codec::{rgb_to_yuv420, Openh264Encoder, VideoEncoder};
use crate::core::crypto::{derive_key, Cipher, DIR_CLIENT_TO_HOST, DIR_HOST_TO_CLIENT};
use crate::core::input::unpack_binary;
use crate::host::capture::FrameSource;
use crate::host::inject::InputSink;
use crate::protocol::packet::{PKT_CLOSE, PKT_CONNECT, PKT_INPUT, PKT_KEYFRAME_REQ};
use crate::protocol::transport::UdpSocket;

#[derive(Debug, Clone)]
pub struct HostConfig {
    pub password: String,
    pub port: u16,
    pub monitor: usize,
    pub fps: u32,
    pub bitrate: u32,
    pub debug_perf: bool,
    /// Se `Some((w, h))`, usa TestPatternSource (headless benchmark) em vez de X11.
    pub test_pattern_dims: Option<(usize, usize)>,
    /// FEC por XOR (default false = LAN, true para WAN/perda).
    pub fec: bool,
    /// Fator de downscale do RGB antes do encode (0.25–1.0, arredondado para dims pares).
    pub scale: f32,
    /// Intervalo de keyframe em quadros (0 = fps * 2).
    pub gop: u32,
}

impl Default for HostConfig {
    fn default() -> Self {
        Self {
            password: String::new(),
            port: 9999,
            monitor: 0,
            fps: 60,
            bitrate: 0,
            debug_perf: false,
            test_pattern_dims: None,
            fec: false,
            scale: 1.0,
            gop: 0,
        }
    }
}

#[derive(Debug, Clone)]
pub enum HostEvent {
    Listening(SocketAddr),
    ClientConnected(SocketAddr),
    Stats { fps: f32, kbps: f32, skipped: u32 },
    /// Timings de cada estágio do pipeline (ms), emitido a cada frame quando debug_perf=true.
    Debug {
        capture_ms: f32,
        convert_ms: f32,
        encode_ms: f32,
        send_ms: f32,
    },
    Stopped,
    Error(String),
}

/// Manipulador de controle para um serviço de host em execução.
pub struct HostHandle {
    stop: Arc<AtomicBool>,
    pub events: mpsc::Receiver<HostEvent>,
}

impl HostHandle {
    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

impl Drop for HostHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Inicia o serviço do host em uma thread dedicada do SO com seu próprio runtime
/// tokio. `source` e `sink` são injetados para fins de testabilidade.
pub fn spawn_host(
    cfg: HostConfig,
    source: Box<dyn FrameSource>,
    sink: Box<dyn InputSink>,
) -> HostHandle {
    let stop = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::channel();
    let stop_thread = stop.clone();

    std::thread::spawn(move || {
        let rt = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(rt) => rt,
            Err(e) => {
                let _ = tx.send(HostEvent::Error(format!("runtime: {e}")));
                return;
            }
        };
        if let Err(e) = rt.block_on(run_host(cfg, source, sink, stop_thread, &tx)) {
            let _ = tx.send(HostEvent::Error(e.to_string()));
        }
        let _ = tx.send(HostEvent::Stopped);
    });

    HostHandle { stop, events: rx }
}

/// Downscale RGB box-filter. Fast path quando sw%dw==0 e sh%dh==0 (ex.: scale 0.5).
fn downscale_rgb(src: &[u8], sw: usize, sh: usize, dw: usize, dh: usize) -> Vec<u8> {
    let mut dst = vec![0u8; dw * dh * 3];
    if sw % dw == 0 && sh % dh == 0 {
        // Caminho rápido: bloco uniforme x_ratio × y_ratio pixels fonte por pixel destino
        let xr = sw / dw;
        let yr = sh / dh;
        let n = (xr * yr) as u32;
        for oy in 0..dh {
            let sy0 = oy * yr;
            for ox in 0..dw {
                let sx0 = ox * xr;
                let mut r = 0u32;
                let mut g = 0u32;
                let mut b = 0u32;
                for dy in 0..yr {
                    let si = (sy0 + dy) * sw + sx0;
                    for dx in 0..xr {
                        let i = (si + dx) * 3;
                        r += src[i] as u32;
                        g += src[i + 1] as u32;
                        b += src[i + 2] as u32;
                    }
                }
                let d = (oy * dw + ox) * 3;
                // Divide por n, não desloca: `>> trailing_zeros()` só equivale a
                // dividir quando n é potência de 2. Com scale=0.2 em 1920x1080
                // (n=25) o shift zerava e a soma estourava o u8, corrompendo a cor.
                dst[d] = (r / n) as u8;
                dst[d + 1] = (g / n) as u8;
                dst[d + 2] = (b / n) as u8;
            }
        }
    } else {
        // Fallback: ranges precomputados (escalas não-exatas)
        let xr: Vec<(usize, usize)> = (0..dw)
            .map(|ox| (ox * sw / dw, (ox + 1) * sw / dw))
            .collect();
        for oy in 0..dh {
            let sy0 = oy * sh / dh;
            let sy1 = (oy + 1) * sh / dh;
            for (ox, &(sx0, sx1)) in xr.iter().enumerate() {
                let mut r = 0u32;
                let mut g = 0u32;
                let mut b = 0u32;
                let mut n = 0u32;
                for sy in sy0..sy1 {
                    for sx in sx0..sx1 {
                        let i = (sy * sw + sx) * 3;
                        r += src[i] as u32;
                        g += src[i + 1] as u32;
                        b += src[i + 2] as u32;
                        n += 1;
                    }
                }
                let d = (oy * dw + ox) * 3;
                dst[d] = (r / n) as u8;
                dst[d + 1] = (g / n) as u8;
                dst[d + 2] = (b / n) as u8;
            }
        }
    }
    dst
}

/// Mensagem que trafega da thread de captura para a thread de encode.
struct FrameMsg {
    seq: u64, // contador sequencial de captura
    yuv: Vec<u8>,
    capture_ms: f32,
    convert_ms: f32,
    skipped: u64, // total acumulado de frames descartados
}

/// Thread bloqueante de captura: pacing → grab → downscale → convert → push.
/// Sai quando `stop` é true ou o canal é fechado (Disconnected).
fn capture_loop(
    mut source: Box<dyn FrameSource>,
    sw: usize,
    sh: usize,
    dw: usize,
    dh: usize,
    fps: u32,
    scale: f32,
    stop: Arc<AtomicBool>,
    video_tx: mpsc::SyncSender<FrameMsg>,
    tx: mpsc::Sender<HostEvent>,
) {
    let frame_interval = Duration::from_secs_f64(1.0 / fps.max(1) as f64);
    let mut next_frame = Instant::now();
    let mut seq: u64 = 0;
    let mut skipped: u64 = 0;

    loop {
        if stop.load(Ordering::SeqCst) {
            break;
        }

        // Pacing
        let now = Instant::now();
        if now < next_frame {
            std::thread::sleep(next_frame - now);
        }
        next_frame += frame_interval;
        seq += 1;

        let t0 = Instant::now();
        let rgb = match source.grab_rgb() {
            Ok(f) => f,
            Err(e) => {
                let _ = tx.send(HostEvent::Error(format!("capture: {e}")));
                std::thread::sleep(Duration::from_millis(10));
                continue;
            }
        };
        let t1 = Instant::now();
        let capture_ms = (t1 - t0).as_secs_f32() * 1000.0;

        let rgb = if scale >= 0.99 {
            rgb
        } else {
            downscale_rgb(&rgb, sw, sh, dw, dh)
        };
        let yuv = match rgb_to_yuv420(&rgb, dw, dh) {
            Ok(y) => y,
            Err(e) => {
                let _ = tx.send(HostEvent::Error(format!("convert: {e}")));
                std::thread::sleep(Duration::from_millis(10));
                continue;
            }
        };
        let t2 = Instant::now();
        let convert_ms = (t2 - t1).as_secs_f32() * 1000.0;

        let msg = FrameMsg {
            seq,
            yuv,
            capture_ms,
            convert_ms,
            skipped,
        };
        match video_tx.try_send(msg) {
            Ok(()) => {}
            Err(mpsc::TrySendError::Full(_)) => {
                skipped += 1;
            }
            Err(mpsc::TrySendError::Disconnected(_)) => break,
        }
    }
}

async fn run_host(
    cfg: HostConfig,
    source: Box<dyn FrameSource>,
    mut sink: Box<dyn InputSink>,
    stop: Arc<AtomicBool>,
    tx: &mpsc::Sender<HostEvent>,
) -> Result<()> {
    let key = derive_key(&cfg.password);
    let bind: SocketAddr = format!("0.0.0.0:{}", cfg.port).parse()?;
    let mut sock = UdpSocket::bind(
        bind,
        Cipher::new(&key, DIR_HOST_TO_CLIENT),
        Cipher::new(&key, DIR_CLIENT_TO_HOST),
    )
    .await?;
    let _ = tx.send(HostEvent::Listening(sock.local_addr()?));

    // Aguarda handshake do cliente.
    let client = loop {
        if stop.load(Ordering::SeqCst) {
            return Ok(());
        }
        if let Some(inc) = sock.recvfrom(Duration::from_millis(250)).await?
            && inc.pkt_type == PKT_CONNECT
        {
            break inc.addr;
        }
    };
    sock.connect(client);
    let _ = tx.send(HostEvent::ClientConnected(client));

    let (w, h) = source.dimensions();
    let scale = cfg.scale.clamp(0.125, 1.0);
    let (ew, eh) = if scale >= 0.99 {
        (w, h)
    } else {
        (((w as f32 * scale) as usize) & !1, ((h as f32 * scale) as usize) & !1)
    };
    let gop = if cfg.gop == 0 { cfg.fps * 2 } else { cfg.gop };
    let br = if cfg.bitrate == 0 {
        // Auto bitrate: escala com resolução × fps para que o encoder não estrangule pipeline.
        (w as u32 * h as u32 * cfg.fps / 6).max(1_000_000)
    } else {
        cfg.bitrate
    };
    let mut encoder = Openh264Encoder::new(ew, eh, cfg.fps, br, gop)?;
    encoder.request_keyframe();

    // Canal de captura → encode (depth 1: frame skip quando cheio).
    let (video_tx, video_rx) = mpsc::sync_channel::<FrameMsg>(1);
    let cap_stop = stop.clone();
    let cap_tx = tx.clone();
    let cap_handle = std::thread::spawn(move || {
        capture_loop(
            source, w, h, ew, eh, cfg.fps, scale, cap_stop, video_tx, cap_tx,
        );
    });

    // Loop de encode + send + inputs (nesta thread tokio).
    let fec = cfg.fec;
    let mut stat_timer = Instant::now();
    let mut frames = 0u32;
    let mut bytes = 0u64;
    let mut last_skipped = 0u64;

    'outer: loop {
        if stop.load(Ordering::SeqCst) {
            let _ = sock.sendto(client, PKT_CLOSE, b"").await;
            break;
        }

        // Drena inputs sem bloquear.
        while let Some(inc) = sock.recvfrom(Duration::from_millis(0)).await? {
            match inc.pkt_type {
                PKT_INPUT => {
                    if let Ok(ev) = unpack_binary(&inc.payload) {
                        let _ = sink.inject(&ev);
                    }
                }
                PKT_KEYFRAME_REQ => encoder.request_keyframe(),
                PKT_CLOSE => break 'outer,
                _ => {}
            }
        }

        // Aguarda proximo quadro da thread de captura.
        let msg = match video_rx.recv_timeout(Duration::from_millis(5)) {
            Ok(m) => m,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };

        // Encode + send.
        let t2 = Instant::now();
        if let Some(frame) = encoder.encode(&msg.yuv)? {
            let t3 = Instant::now();
            bytes += frame.data.len() as u64;
            frames += 1;
            sock.send_video(&frame.data, frame.is_keyframe, fec).await?;
            let t4 = Instant::now();

            if cfg.debug_perf {
                let _ = tx.send(HostEvent::Debug {
                    capture_ms: msg.capture_ms,
                    convert_ms: msg.convert_ms,
                    encode_ms: (t3 - t2).as_secs_f32() * 1000.0,
                    send_ms: (t4 - t3).as_secs_f32() * 1000.0,
                });
            }
        }

        // Stats a cada 1s.
        if stat_timer.elapsed() >= Duration::from_secs(1) {
            let dt = stat_timer.elapsed().as_secs_f32();
            let skip_delta = msg.skipped.saturating_sub(last_skipped);
            last_skipped = msg.skipped;
            let _ = tx.send(HostEvent::Stats {
                fps: frames as f32 / dt.max(0.001),
                kbps: (bytes as f32 / dt) / 1024.0,
                skipped: skip_delta as u32,
            });
            frames = 0;
            bytes = 0;
            stat_timer = Instant::now();
        }
    }

    let _ = cap_handle.join();
    Ok(())
}

/// Conveniência: constrói a captura real X11 + injetor enigo para `cfg`,
/// ou TestPatternSource quando test_pattern_dims está setado.
#[cfg(target_os = "linux")]
pub fn default_backends(cfg: &HostConfig) -> Result<(Box<dyn FrameSource>, Box<dyn InputSink>)> {
    use crate::host::capture::{TestPatternSource, X11Capture};
    use crate::host::inject::EnigoInjector;
    let source: Box<dyn FrameSource> = if let Some((w, h)) = cfg.test_pattern_dims {
        Box::new(TestPatternSource::new(w, h))
    } else {
        Box::new(X11Capture::new(cfg.monitor)?)
    };
    let sink: Box<dyn InputSink> = Box::new(EnigoInjector::new()?);
    Ok((source, sink))
}

#[cfg(target_os = "windows")]
pub fn default_backends(cfg: &HostConfig) -> Result<(Box<dyn FrameSource>, Box<dyn InputSink>)> {
    use crate::host::capture::{TestPatternSource, XcapCapture};
    use crate::host::inject::EnigoInjector;
    let source: Box<dyn FrameSource> = if let Some((w, h)) = cfg.test_pattern_dims {
        Box::new(TestPatternSource::new(w, h))
    } else {
        Box::new(XcapCapture::new(cfg.monitor)?)
    };
    let sink: Box<dyn InputSink> = Box::new(EnigoInjector::new()?);
    Ok((source, sink))
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
pub fn default_backends(_cfg: &HostConfig) -> Result<(Box<dyn FrameSource>, Box<dyn InputSink>)> {
    Err(anyhow::anyhow!("host backends not yet implemented on this platform"))
}

#[cfg(test)]
mod tests {
    use super::downscale_rgb;

    /// Regressão: o caminho rápido dividia com `>> trailing_zeros()`, que só
    /// equivale a dividir quando xr*yr é potência de 2. Com 6x6 -> 2x2 o fator
    /// é 9, o deslocamento zerava e a soma (2295) estourava o u8 — branco virava
    /// 247. Este teste falha no código antigo.
    #[test]
    fn downscale_handles_non_power_of_two_factor() {
        let src = vec![255u8; 6 * 6 * 3];
        let out = downscale_rgb(&src, 6, 6, 2, 2);
        assert_eq!(out.len(), 2 * 2 * 3);
        assert!(
            out.iter().all(|&v| v == 255),
            "branco uniforme tem que continuar branco, veio {out:?}"
        );
    }

    /// O caso comum (scale 0.5 → fator 4, potência de 2) continua correto.
    #[test]
    fn downscale_power_of_two_factor_averages() {
        let src = vec![100u8; 2 * 2 * 3];
        let out = downscale_rgb(&src, 2, 2, 1, 1);
        assert_eq!(out, vec![100, 100, 100]);
    }
}
