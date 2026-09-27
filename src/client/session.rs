// --------------------------------------------------------------------
// Sessão do cliente: conecta a um host, recebe a transmissão H.264
// criptografada, decodifica os quadros e encaminha eventos de entrada. Exposta
// como um serviço gerável (spawnable) com um manipulador de controle, um canal
// de eventos e um slot compartilhado para o "último quadro" (o último vence,
// sem buffering para baixa latência) permitindo renderização na GUI sem back-pressure.
// --------------------------------------------------------------------

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;

use crate::core::codec::{DecodedFrame, Openh264Decoder, VideoDecoder};
use crate::core::crypto::{derive_key, Cipher, DIR_CLIENT_TO_HOST, DIR_HOST_TO_CLIENT};
use crate::core::input::{pack_binary, InputEvent};
use crate::protocol::packet::{PKT_CLOSE, PKT_CONNECT, PKT_VIDEO};
use crate::protocol::transport::UdpSocket;

#[derive(Debug, Clone)]
pub struct ClientConfig {
    pub addr: SocketAddr,
    pub password: String,
}

#[derive(Debug, Clone)]
pub enum ClientEvent {
    Connected,
    Stats { fps: f32, kbps: f32, jitter_ms: f32 },
    Disconnected,
    Error(String),
}

/// Slot compartilhado para o último quadro decodificado (sobrescrito a cada vez; leitores pegam o mais novo).
pub type FrameSlot = Arc<Mutex<Option<DecodedFrame>>>;

pub struct ClientHandle {
    stop: Arc<AtomicBool>,
    input_tx: mpsc::Sender<InputEvent>,
    pub events: mpsc::Receiver<ClientEvent>,
    pub frame: FrameSlot,
}

impl ClientHandle {
    pub fn send_input(&self, event: InputEvent) {
        let _ = self.input_tx.send(event);
    }

    pub fn disconnect(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }

    /// Consome o último quadro decodificado se houver um novo disponível.
    pub fn take_frame(&self) -> Option<DecodedFrame> {
        self.frame.lock().unwrap().take()
    }
}

impl Drop for ClientHandle {
    fn drop(&mut self) {
        self.disconnect();
    }
}

pub fn spawn_client(cfg: ClientConfig) -> ClientHandle {
    let stop = Arc::new(AtomicBool::new(false));
    let (evt_tx, evt_rx) = mpsc::channel();
    let (input_tx, input_rx) = mpsc::channel();
    let frame: FrameSlot = Arc::new(Mutex::new(None));

    let stop_t = stop.clone();
    let frame_t = frame.clone();

    std::thread::spawn(move || {
        let rt = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(rt) => rt,
            Err(e) => {
                let _ = evt_tx.send(ClientEvent::Error(format!("runtime: {e}")));
                return;
            }
        };
        if let Err(e) = rt.block_on(run_client(cfg, stop_t, &evt_tx, input_rx, frame_t)) {
            let _ = evt_tx.send(ClientEvent::Error(e.to_string()));
        }
        let _ = evt_tx.send(ClientEvent::Disconnected);
    });

    ClientHandle {
        stop,
        input_tx,
        events: evt_rx,
        frame,
    }
}

async fn run_client(
    cfg: ClientConfig,
    stop: Arc<AtomicBool>,
    evt_tx: &mpsc::Sender<ClientEvent>,
    input_rx: mpsc::Receiver<InputEvent>,
    frame_slot: FrameSlot,
) -> Result<()> {
    let key = derive_key(&cfg.password);
    let bind: SocketAddr = "0.0.0.0:0".parse()?;
    let mut sock = UdpSocket::bind(
        bind,
        Cipher::new(&key, DIR_CLIENT_TO_HOST),
        Cipher::new(&key, DIR_HOST_TO_CLIENT),
    )
    .await?;
    sock.connect(cfg.addr);
    sock.sendto(cfg.addr, PKT_CONNECT, b"connect").await?;

    let mut decoder = Openh264Decoder::new()?;
    let mut connected = false;
    let mut stat_timer = Instant::now();
    let mut frames = 0u32;
    let mut bytes = 0u64;
    let mut last_frame: Option<Instant> = None;
    let mut avg_interval: f32 = 0.0; // EMA do intervalo entre quadros (ms)

    loop {
        if stop.load(Ordering::SeqCst) {
            let _ = sock.sendto(cfg.addr, PKT_CLOSE, b"").await;
            return Ok(());
        }

        // Encaminha quaisquer eventos de entrada enfileirados.
        while let Ok(ev) = input_rx.try_recv() {
            let _ = sock.send_input(&pack_binary(&ev)).await;
        }

        let Some(inc) = sock.recvfrom(Duration::from_millis(5)).await? else {
            continue;
        };

        if inc.need_keyframe {
            let _ = sock.request_keyframe().await;
            continue;
        }
        if inc.pkt_type != PKT_VIDEO || inc.payload.is_empty() {
            continue;
        }

        if !connected {
            connected = true;
            let _ = evt_tx.send(ClientEvent::Connected);
        }

        let now = Instant::now();
        bytes += inc.payload.len() as u64;
        frames += 1;

        // Jitter entre chegadas de quadros de vídeo
        if let Some(prev) = last_frame {
            let interval = (now - prev).as_secs_f32() * 1000.0;
            avg_interval = if avg_interval == 0.0 {
                interval
            } else {
                avg_interval * 0.9 + interval * 0.1
            };
        }
        last_frame = Some(now);

        if let Some(frame) = decoder.decode(&inc.payload)? {
            *frame_slot.lock().unwrap() = Some(frame);
        }

        if stat_timer.elapsed() >= Duration::from_secs(1) {
            let dt = stat_timer.elapsed().as_secs_f32();
            let jitter = last_frame
                .zip(Some(now))
                .map(|(prev, cur)| ((cur - prev).as_secs_f32() * 1000.0 - avg_interval).abs())
                .unwrap_or(0.0);
            let _ = evt_tx.send(ClientEvent::Stats {
                fps: frames as f32 / dt,
                kbps: (bytes as f32 / dt) / 1024.0,
                jitter_ms: jitter,
            });
            frames = 0;
            bytes = 0;
            stat_timer = Instant::now();
        }
    }
}
