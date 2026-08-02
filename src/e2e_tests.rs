//! Testes ponta a ponta (end-to-end) em loopback: um host (alimentado pelo
//! `TestPatternSource`, com entrada capturada por um sink simulado) e uma sessão de
//! cliente real, ambos no localhost. Valida handshake, streaming/decodificação de
//! vídeo e entrega de entrada sem qualquer tela ou hardware real.
#![cfg(test)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::client::session::{spawn_client, ClientConfig, ClientEvent};
use crate::core::input::{InputEvent, MouseButton};
use crate::host::capture::TestPatternSource;
use crate::host::inject::InputSink;
use crate::host::server::{spawn_host, HostConfig, HostEvent};

struct MockSink {
    count: Arc<AtomicUsize>,
    last: Arc<Mutex<Option<InputEvent>>>,
}

impl InputSink for MockSink {
    fn inject(&mut self, event: &InputEvent) -> anyhow::Result<()> {
        self.count.fetch_add(1, Ordering::SeqCst);
        *self.last.lock().unwrap() = Some(event.clone());
        Ok(())
    }
}

fn wait_listening(rx: &mpsc::Receiver<HostEvent>) -> u16 {
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(HostEvent::Listening(addr)) => return addr.port(),
            Ok(HostEvent::Error(e)) => panic!("host error before listening: {e}"),
            Ok(_) => {}
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => panic!("host thread ended before listening"),
        }
    }
    panic!("host did not report Listening in time");
}

#[test]
fn e2e_video_and_input_over_loopback() {
    let injected = Arc::new(AtomicUsize::new(0));
    let last = Arc::new(Mutex::new(None));
    let sink = MockSink {
        count: injected.clone(),
        last: last.clone(),
    };

    let host_cfg = HostConfig {
        password: "s3cret".into(),
        port: 0,
        monitor: 0,
        fps: 30,
        bitrate: 0,
        debug_perf: false,
        test_pattern_dims: None,
        fec: false,
        scale: 1.0,
        gop: 0,
    };
    let source = Box::new(TestPatternSource::new(320, 240));
    let host = spawn_host(host_cfg, source, Box::new(sink));

    let port = wait_listening(&host.events);
    let addr = format!("127.0.0.1:{port}").parse().unwrap();

    let client = spawn_client(ClientConfig {
        addr,
        password: "s3cret".into(),
    });

    // Aguarda o cliente relatar Connected (o primeiro vídeo decodificado chega).
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut connected = false;
    while Instant::now() < deadline && !connected {
        if let Ok(ev) = client.events.recv_timeout(Duration::from_millis(200)) {
            match ev {
                ClientEvent::Connected => connected = true,
                ClientEvent::Error(e) => panic!("client error: {e}"),
                _ => {}
            }
        }
    }
    assert!(connected, "client never connected / received video");

    // Um quadro decodificado deve eventualmente estar disponível.
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut got_frame = false;
    while Instant::now() < deadline && !got_frame {
        if let Some(f) = client.take_frame() {
            assert_eq!(f.width, 320);
            assert_eq!(f.height, 240);
            assert_eq!(f.rgb.len(), 320 * 240 * 3);
            got_frame = true;
        } else {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    assert!(got_frame, "no decoded frame received");

    // Envia entrada a partir do cliente -> o host deve injetá-la.
    client.send_input(InputEvent::MouseMove { x: 42, y: 24 });
    client.send_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
    });

    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && injected.load(Ordering::SeqCst) < 2 {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        injected.load(Ordering::SeqCst) >= 2,
        "host did not inject forwarded input events"
    );

    client.disconnect();
    host.stop();
}

#[test]
fn e2e_debug_perf_emits_timings() {
    let injected = Arc::new(AtomicUsize::new(0));
    let last = Arc::new(Mutex::new(None));
    let sink = MockSink {
        count: injected,
        last,
    };

    let host_cfg = HostConfig {
        password: "perf".into(),
        port: 0,
        monitor: 0,
        fps: 60,
        bitrate: 0,
        debug_perf: true,
        test_pattern_dims: Some((320, 240)),
        fec: false,
        scale: 1.0,
        gop: 0,
    };
    let source = Box::new(TestPatternSource::new(320, 240));
    let host = spawn_host(host_cfg, source, Box::new(sink));

    let port = wait_listening(&host.events);
    let addr = format!("127.0.0.1:{port}").parse().unwrap();
    let client = spawn_client(ClientConfig {
        addr,
        password: "perf".into(),
    });

    // Aguarda cliente conectar
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut connected = false;
    while Instant::now() < deadline && !connected {
        if let Ok(ev) = client.events.recv_timeout(Duration::from_millis(200)) {
            connected = matches!(ev, ClientEvent::Connected);
        }
    }
    assert!(connected);

    // Drena eventos do host e coleta ao menos 1 HostEvent::Debug
    let mut got_debug = false;
    let mut got_stats = false;
    let mut got_jitter = false;
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && (!got_debug || !got_stats || !got_jitter) {
        // Host
        if let Ok(ev) = host.events.try_recv() {
            if matches!(ev, HostEvent::Debug { .. }) {
                got_debug = true;
            }
            if matches!(ev, HostEvent::Stats { .. }) {
                got_stats = true;
            }
        }
        // Cliente
        if let Ok(ev) = client.events.try_recv() {
            if let ClientEvent::Stats { jitter_ms, .. } = ev {
                if jitter_ms > 0.0 {
                    got_jitter = true;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    client.disconnect();
    host.stop();

    assert!(got_debug, "host deve emitir HostEvent::Debug com debug_perf=true");
    assert!(got_stats, "host deve emitir HostEvent::Stats com debug_perf=true");
    assert!(got_jitter, "cliente deve reportar jitter > 0");
}
