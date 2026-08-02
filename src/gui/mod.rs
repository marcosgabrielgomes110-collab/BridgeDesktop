// --------------------------------------------------------------------
// Launcher gráfico baseado em Slint: inicia um host e/ou conecta um cliente
// a partir de uma janela. Renderizado por software (sem dependência de GPU).
// Conecta os callbacks de UI com os serviços de host/cliente e envia os quadros
// decodificados para uma imagem Slint a ~60 Hz via um timer.
// --------------------------------------------------------------------

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use anyhow::{anyhow, Result};
use slint::{Image, Rgb8Pixel, SharedPixelBuffer, Timer, TimerMode};

use crate::cli::generate_password;
use crate::client::mapping::Letterbox;
use crate::client::session::{spawn_client, ClientConfig, ClientEvent, ClientHandle};
use crate::core::input::{InputEvent, MouseButton};
use crate::host::server::{default_backends, spawn_host, HostConfig, HostEvent, HostHandle};

slint::include_modules!();

#[derive(Default)]
struct AppState {
    host: Option<HostHandle>,
    client: Option<ClientHandle>,
    host_w: u32,
    host_h: u32,
    last_x: i32,
    last_y: i32,
    resized: bool, // janela já ajustada para resolução do vídeo
}

pub fn run() -> Result<()> {
    let ui = AppWindow::new().map_err(|e| anyhow!("failed to create window: {e}"))?;
    let state = Rc::new(RefCell::new(AppState::default()));

    // ---- Controles do Host ----
    {
        let ui_weak = ui.as_weak();
        let state = state.clone();
        ui.on_start_host(move || {
            let ui = ui_weak.unwrap();
            let port = ui.get_host_port().parse().unwrap_or(9999);
            let monitor = ui.get_host_monitor().parse().unwrap_or(0);
            let fps = ui.get_host_fps().parse().unwrap_or(60);
            let password = generate_password();
            ui.set_host_password(password.clone().into());

            let cfg = HostConfig {
                password,
                port,
                monitor,
                fps,
                bitrate: 0,
                debug_perf: false,
                test_pattern_dims: None,
                fec: false,
                scale: 1.0,
                gop: 0,
            };
            match default_backends(&cfg) {
                Ok((source, sink)) => {
                    let handle = spawn_host(cfg, source, sink);
                    state.borrow_mut().host = Some(handle);
                    ui.set_host_running(true);
                    ui.set_host_status("Starting...".into());
                }
                Err(e) => ui.set_host_status(format!("Error: {e}").into()),
            }
        });
    }
    {
        let ui_weak = ui.as_weak();
        let state = state.clone();
        ui.on_stop_host(move || {
            state.borrow_mut().host = None; // Drop interrompe o serviço.
            let ui = ui_weak.unwrap();
            ui.set_host_running(false);
            ui.set_host_status("Stopped".into());
        });
    }

    // ---- Controles do Client ----
    {
        let ui_weak = ui.as_weak();
        let state = state.clone();
        ui.on_connect_client(move || {
            let ui = ui_weak.unwrap();
            let addr = match ui.get_client_address().parse() {
                Ok(a) => a,
                Err(_) => {
                    ui.set_client_status("Invalid address (use ip:port)".into());
                    return;
                }
            };
            let cfg = ClientConfig {
                addr,
                password: ui.get_client_password().to_string(),
            };
            let handle = spawn_client(cfg);
            state.borrow_mut().client = Some(handle);
            ui.set_client_connected(true);
            ui.set_client_status("Connecting...".into());
        });
    }
    {
        let ui_weak = ui.as_weak();
        let state = state.clone();
        ui.on_disconnect_client(move || {
            state.borrow_mut().client = None;
            let ui = ui_weak.unwrap();
            ui.set_client_connected(false);
            ui.set_client_status("Disconnected".into());
        });
    }

    // ---- Encaminhamento de entrada ----
    {
        let state = state.clone();
        ui.on_mouse_moved(move |mx, my, aw, ah| {
            let mut st = state.borrow_mut();
            let (hw, hh) = (st.host_w, st.host_h);
            if hw == 0 || hh == 0 {
                return;
            }
            let lb = Letterbox::compute(hw, hh, aw, ah);
            if let Some((x, y)) = lb.to_host(mx, my) {
                st.last_x = x;
                st.last_y = y;
                if let Some(c) = &st.client {
                    c.send_input(InputEvent::MouseMove { x, y });
                }
            }
        });
    }
    {
        let state = state.clone();
        ui.on_mouse_button(move |button, pressed| {
            let st = state.borrow();
            if let Some(c) = &st.client {
                let b = match button {
                    1 => MouseButton::Right,
                    2 => MouseButton::Middle,
                    _ => MouseButton::Left,
                };
                c.send_input(InputEvent::MouseButton { button: b, pressed });
            }
        });
    }
    {
        let state = state.clone();
        ui.on_mouse_scroll(move |dx, dy| {
            let st = state.borrow();
            if let Some(c) = &st.client {
                // O Slint entrega deltas de rolagem em pixels (~60 px por entalhe/notch).
                // Converte para um pequeno número inteiro sinalizado de "linhas" de rolagem e
                // inverte a vertical para que a direção da roda do mouse pareça natural.
                let dx_lines = pixels_to_lines(dx);
                let dy_lines = -pixels_to_lines(dy);
                if dx_lines != 0 || dy_lines != 0 {
                    c.send_input(InputEvent::MouseScroll {
                        dx: dx_lines,
                        dy: dy_lines,
                    });
                }
            }
        });
    }
    {
        let state = state.clone();
        ui.on_key_event(move |text, pressed| {
            let st = state.borrow();
            if let Some(c) = &st.client
                && let Some(keysym) = slint_text_to_keysym(text.as_str())
            {
                c.send_input(InputEvent::Key { key: keysym, pressed });
            }        });
    }

    // ---- Bombeamento periódico: eventos + quadro de vídeo (~60 Hz) ----
    let timer = Timer::default();
    {
        let ui_weak = ui.as_weak();
        let state = state.clone();
        timer.start(TimerMode::Repeated, Duration::from_millis(16), move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let mut st = state.borrow_mut();

            // Consome eventos do host.
            if let Some(h) = &st.host {
                while let Ok(ev) = h.events.try_recv() {
                    match ev {
                        HostEvent::Listening(a) => ui.set_host_status(format!("Listening on {a}").into()),
                        HostEvent::ClientConnected(a) => ui.set_host_status(format!("Client: {a}").into()),
                        HostEvent::Stats {
                            fps,
                            kbps,
                            skipped: _,
                        } => {
                            ui.set_host_status(
                                format!("Streaming  {fps:.0} fps | {kbps:.0} KB/s").into(),
                            )
                        }
                        HostEvent::Debug {
                            capture_ms,
                            convert_ms,
                            encode_ms,
                            send_ms,
                        } => {
                            ui.set_host_status(
                                format!("perf: cap={capture_ms:.1} conv={convert_ms:.1} enc={encode_ms:.1} snd={send_ms:.1}ms")
                                    .into(),
                            )
                        }
                        HostEvent::Error(e) => ui.set_host_status(format!("Error: {e}").into()),
                        HostEvent::Stopped => ui.set_host_status("Stopped".into()),
                    }
                }
            }

            // Consome eventos do cliente + quadro mais recente.
            if let Some(c) = &st.client {
                while let Ok(ev) = c.events.try_recv() {
                    match ev {
                        ClientEvent::Connected => ui.set_client_status("Connected".into()),
                        ClientEvent::Stats {
                            fps,
                            kbps,
                            jitter_ms,
                        } => {
                            ui.set_client_status(
                                format!("{fps:.0} fps | {kbps:.0} KB/s | jitter={jitter_ms:.1}ms")
                                    .into(),
                            )
                        }
                        ClientEvent::Error(e) => ui.set_client_status(format!("Error: {e}").into()),
                        ClientEvent::Disconnected => ui.set_client_status("Disconnected".into()),
                    }
                }
                if let Some(frame) = c.take_frame() {
                    st.host_w = frame.width as u32;
                    st.host_h = frame.height as u32;
                    // Ajusta janela para resolução nativa do vídeo (escala 1:1, sem scaling)
                    if !st.resized && frame.width > 0 && frame.height > 0 {
                        // ~80px de chrome (abas + barra de endereço)
                        let _ = ui.window().set_size(
                            slint::LogicalSize::new(
                                frame.width as f32,
                                frame.height as f32 + 80.0,
                            ),
                        );
                        st.resized = true;
                    }
                    let mut buf =
                        SharedPixelBuffer::<Rgb8Pixel>::new(frame.width as u32, frame.height as u32);
                    buf.make_mut_bytes().copy_from_slice(&frame.rgb);
                    ui.set_video_frame(Image::from_rgb8(buf));
                }
            }
        });
    }

    ui.run().map_err(|e| anyhow!("event loop error: {e}"))?;
    Ok(())
}

/// Converte um delta de rolagem em pixels do Slint (~60 px por entalhe/notch da roda) em um pequeno
/// número sinalizado de linhas de rolagem, limitado (clamped) para evitar inundações de deltas de
/// alta resolução (touchpad). Qualquer delta diferente de zero produz pelo menos uma linha.
fn pixels_to_lines(delta: f32) -> i32 {
    const SCROLL_STEP: f32 = 60.0; // corresponde ao fator LineDelta * 60 do Slint
    const MAX_LINES: i32 = 10;
    if delta == 0.0 {
        return 0;
    }
    let lines = (delta / SCROLL_STEP).round() as i32;
    let lines = if lines == 0 {
        delta.signum() as i32
    } else {
        lines
    };
    lines.clamp(-MAX_LINES, MAX_LINES)
}

/// Traduz o `text` da tecla do Slint (que usa caracteres de controle para teclas
/// especiais) nos keysyms estilo Tkinter que nosso injetor entende.
fn slint_text_to_keysym(text: &str) -> Option<String> {
    let mut chars = text.chars();
    let c = chars.next()?;
    let name = match c {
        '\n' | '\r' => "Return",
        '\u{8}' => "BackSpace",
        '\t' => "Tab",
        '\u{1b}' => "Escape",
        ' ' => "space",
        '\u{7f}' => "Delete",
        _ => {
            // Caractere imprimível comum.
            return Some(c.to_string());
        }
    };
    Some(name.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_notch_is_one_line() {
        // Slint relata ~60 px por entalhe/notch da roda.
        assert_eq!(pixels_to_lines(60.0), 1);
        assert_eq!(pixels_to_lines(-60.0), -1);
    }

    #[test]
    fn zero_is_zero() {
        assert_eq!(pixels_to_lines(0.0), 0);
    }

    #[test]
    fn small_highres_delta_still_scrolls_one() {
        assert_eq!(pixels_to_lines(5.0), 1);
        assert_eq!(pixels_to_lines(-5.0), -1);
    }

    #[test]
    fn large_delta_is_clamped() {
        assert_eq!(pixels_to_lines(100000.0), 10);
        assert_eq!(pixels_to_lines(-100000.0), -10);
    }
}
