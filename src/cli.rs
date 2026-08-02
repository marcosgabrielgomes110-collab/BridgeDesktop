// --------------------------------------------------------------------
// Interface de linha de comando. Subcomandos:
//   (nenhum)/gui Abre o inicializador gráfico (host + cliente)
//   host         Inicia o host de streaming (captura de tela + injeção de entrada)
//   connect      Conecta a um host como cliente de terminal (apenas estatísticas)
// --------------------------------------------------------------------

use std::net::SocketAddr;
use std::time::Duration;

use anyhow::{anyhow, Result};
use clap::{Parser, Subcommand};

use crate::client::session::{spawn_client, ClientConfig, ClientEvent};
use crate::host::server::{default_backends, spawn_host, HostConfig, HostEvent};

#[derive(Parser)]
#[command(name = "bridgedesktop", version, about = "Lightweight P2P remote desktop")]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Subcommand)]
pub enum Command {
    /// Abre o inicializador gráfico (padrão quando nenhum subcomando é fornecido)
    Gui,
    /// Inicia o host de streaming
    Host {
        /// Senha de conexão (uma aleatória é gerada se omitida)
        #[arg(long, short)]
        password: Option<String>,
        #[arg(long, default_value_t = 9999)]
        port: u16,
        #[arg(long, default_value_t = 0)]
        monitor: usize,
        #[arg(long, default_value_t = 60)]
        fps: u32,
        #[arg(long, default_value_t = 0)]
        bitrate: u32,
        /// Emite timings de cada estágio do pipeline (captura, conversão, encode, envio)
        #[arg(long)]
        debug_perf: bool,
        /// Usa TestPatternSource headless WxH (ex: 1280x720) em vez de X11
        #[arg(long, value_name = "WxH")]
        test_pattern: Option<String>,
        /// Ativa correção FEC por XOR (desativado por padrão — recomendado LAN)
        #[arg(long)]
        fec: bool,
        /// Fator de downscale do RGB antes do encode (ex: 0.5 reduz pixels em 75%)
        #[arg(long, default_value_t = 1.0)]
        scale: f32,
        /// Intervalo de keyframe em quadros (0 = fps * 2)
        #[arg(long, default_value_t = 0)]
        gop: u32,
    },
    /// Conecta a um host (cliente de terminal, exibe estatísticas)
    Connect {
        /// Endereço do host no formato ip:porta
        address: String,
        #[arg(long, short)]
        password: String,
    },
}

fn parse_wxh(s: &str) -> Option<(usize, usize)> {
    let (w, h) = s.split_once('x')?;
    Some((w.parse().ok()?, h.parse().ok()?))
}

/// Gera uma senha aleatória legível (4 grupos alfanuméricos em minúsculas).
pub fn generate_password() -> String {
    const CHARS: &[u8] = b"abcdefghijkmnpqrstuvwxyz23456789";
    let mut s = String::new();
    for g in 0..4 {
        if g > 0 {
            s.push('-');
        }
        for _ in 0..4 {
            let idx = rand::random_range(0..CHARS.len());
            s.push(CHARS[idx] as char);
        }
    }
    s
}

pub fn run(cli: Cli) -> Result<()> {
    match cli.command {
        None | Some(Command::Gui) => run_gui(),
        Some(Command::Host {
            password,
            port,
            monitor,
            fps,
            bitrate,
            debug_perf,
            test_pattern,
            fec,
            scale,
            gop,
        }) => {
            let password = password.unwrap_or_else(|| {
                let p = generate_password();
                println!("Generated password: {p}");
                p
            });
            let test_pattern_dims = test_pattern.as_deref().and_then(parse_wxh);
            // Clamp scale: 0.125 .. 1.0
            let scale = scale.clamp(0.125, 1.0);
            run_host_cli(HostConfig {
                password,
                port,
                monitor,
                fps,
                bitrate,
                debug_perf,
                test_pattern_dims,
                fec,
                scale,
                gop,
            })
        }
        Some(Command::Connect { address, password }) => {
            let addr: SocketAddr = address
                .parse()
                .map_err(|_| anyhow!("invalid address '{address}', expected ip:port"))?;
            run_connect_cli(ClientConfig { addr, password })
        }
    }
}

#[cfg(feature = "gui")]
fn run_gui() -> Result<()> {
    crate::gui::run()
}

#[cfg(not(feature = "gui"))]
fn run_gui() -> Result<()> {
    Err(anyhow!(
        "this build has no GUI (compiled with --no-default-features). \
         Use `bridgedesktop host` or `bridgedesktop connect`."
    ))
}

fn run_host_cli(cfg: HostConfig) -> Result<()> {
    let (source, sink) = default_backends(&cfg)?;
    let handle = spawn_host(cfg, source, sink);
    println!("Host starting. Press Ctrl+C to stop.");
    loop {
        match handle.events.recv() {
            Ok(HostEvent::Listening(addr)) => println!("Listening on {addr}"),
            Ok(HostEvent::ClientConnected(addr)) => println!("Client connected: {addr}"),
                Ok(HostEvent::Stats {
                    fps,
                    kbps,
                    skipped,
                }) => {
                    println!(
                        "  {fps:.1} fps | {kbps:.0} KB/s | skip={skipped}"
                    )
                }
                Ok(HostEvent::Debug {
                    capture_ms,
                    convert_ms,
                    encode_ms,
                    send_ms,
                }) => {
                    println!(
                        "  perf: cap={capture_ms:.1}ms conv={convert_ms:.1}ms enc={encode_ms:.1}ms send={send_ms:.1}ms"
                    )
                }
                Ok(HostEvent::Error(e)) => eprintln!("error: {e}"),
                Ok(HostEvent::Stopped) | Err(_) => break,
        }
    }
    Ok(())
}

fn run_connect_cli(cfg: ClientConfig) -> Result<()> {
    let handle = spawn_client(cfg);
    println!("Connecting... Press Ctrl+C to stop.");
    loop {
        match handle.events.recv_timeout(Duration::from_secs(30)) {
            Ok(ClientEvent::Connected) => println!("Connected. Receiving stream."),
            Ok(ClientEvent::Stats {
                fps,
                kbps,
                jitter_ms,
            }) => {
                println!("  {fps:.1} fps | {kbps:.0} KB/s | jitter={jitter_ms:.1}ms")
            }
            Ok(ClientEvent::Error(e)) => eprintln!("error: {e}"),
            Ok(ClientEvent::Disconnected) => {
                println!("Disconnected.");
                break;
            }
            Err(_) => break,
        }
    }
    Ok(())
}
