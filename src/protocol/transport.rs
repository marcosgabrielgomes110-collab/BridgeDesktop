// --------------------------------------------------------------------
// Transporte UDP criptografado construído sobre o tokio. Envolve um UdpSocket + Cipher,
// aplica ajuste (tuning) de buffer de socket via socket2, enquadra/criptografa pacotes,
// autofragmenta payloads de vídeo grandes (com FEC opcional) e
// reassocia os fragmentos recebidos.
// --------------------------------------------------------------------

use std::net::SocketAddr;
use std::time::Duration;

use anyhow::{anyhow, Result};
use socket2::{Domain, Protocol, Socket, Type};
use tokio::net::UdpSocket as TokioUdp;
use tokio::time::timeout;

use crate::core::crypto::Cipher;
use crate::protocol::packet::{
    fragment_payload, pack_header, unpack_header, Reassembled, Reassembler, HEADER_SIZE,
    MAX_PAYLOAD, MAX_UNFRAGMENTED, PKT_FRAGMENT, PKT_INPUT, PKT_KEYFRAME_REQ, PKT_VIDEO,
};

const SOCKET_BUF_SIZE: usize = 4 * 1024 * 1024; // buffers de envio/recepção de 4 MiB

pub struct UdpSocket {
    sock: TokioUdp,
    enc: Cipher,
    dec: Cipher,
    peer: Option<SocketAddr>,
    reassembler: Reassembler,
    frame_id: u32,
    recv_buf: Vec<u8>,
}

/// Um pacote recebido, decifrado e reassociado.
pub struct Incoming {
    pub addr: SocketAddr,
    pub pkt_type: u8,
    pub payload: Vec<u8>,
    /// Definido quando um quadro de vídeo não pôde ser recuperado e um keyframe é necessário.
    pub need_keyframe: bool,
}

impl UdpSocket {
    /// Vincula (bind) um socket UDP configurado e não bloqueante. `enc`/`dec` são instâncias
    /// independentes de cifras compartilhando a mesma chave (contadores nonce separados).
    pub async fn bind(bind_addr: SocketAddr, enc: Cipher, dec: Cipher) -> Result<Self> {
        let domain = if bind_addr.is_ipv4() {
            Domain::IPV4
        } else {
            Domain::IPV6
        };
        let sock = Socket::new(domain, Type::DGRAM, Some(Protocol::UDP))?;
        sock.set_reuse_address(true)?;
        let _ = sock.set_send_buffer_size(SOCKET_BUF_SIZE);
        let _ = sock.set_recv_buffer_size(SOCKET_BUF_SIZE);
        sock.set_nonblocking(true)?;
        sock.bind(&bind_addr.into())?;

        let std_sock: std::net::UdpSocket = sock.into();
        let sock = TokioUdp::from_std(std_sock)?;

        Ok(Self {
            sock,
            enc,
            dec,
            peer: None,
            reassembler: Reassembler::default(),
            frame_id: 0,
            recv_buf: vec![0u8; 65536],
        })
    }

    pub fn local_addr(&self) -> Result<SocketAddr> {
        Ok(self.sock.local_addr()?)
    }

    /// Armazena o endereço do par para send_video/send_input/request_keyframe.
    pub fn connect(&mut self, addr: SocketAddr) {
        self.peer = Some(addr);
    }

    fn peer(&self) -> Result<SocketAddr> {
        self.peer.ok_or_else(|| anyhow!("not connected: call connect() first"))
    }

    /// Criptografa e envia um único pacote (já pequeno).
    async fn send_one(&mut self, addr: SocketAddr, pkt_type: u8, payload: &[u8]) -> Result<()> {
        let mut plaintext = Vec::with_capacity(HEADER_SIZE + payload.len());
        plaintext.extend_from_slice(&pack_header(pkt_type, payload.len() as u32));
        plaintext.extend_from_slice(payload);
        let wire = self.enc.encrypt(&plaintext)?;
        self.sock.send_to(&wire, addr).await?;
        Ok(())
    }

    /// Envia um pacote, autofragmentando payloads de vídeo que excedam o MTU.
    pub async fn sendto(&mut self, addr: SocketAddr, pkt_type: u8, payload: &[u8]) -> Result<()> {
        let needs_frag =
            payload.len() > MAX_UNFRAGMENTED || payload.len() + HEADER_SIZE > MAX_PAYLOAD;
        if needs_frag {
            self.send_fragmented(addr, payload, false, false).await
        } else {
            self.send_one(addr, pkt_type, payload).await
        }
    }

    /// Envia uma unidade NAL de vídeo ao par conectado, fragmentando conforme `fec`.
    pub async fn send_video(&mut self, nal_unit: &[u8], is_keyframe: bool, fec: bool) -> Result<()> {
        let peer = self.peer()?;
        let needs_frag =
            nal_unit.len() > MAX_UNFRAGMENTED || nal_unit.len() + HEADER_SIZE > MAX_PAYLOAD;
        if needs_frag {
            self.send_fragmented(peer, nal_unit, is_keyframe, fec).await
        } else {
            self.send_one(peer, PKT_VIDEO, nal_unit).await
        }
    }

    async fn send_fragmented(
        &mut self,
        addr: SocketAddr,
        payload: &[u8],
        is_keyframe: bool,
        fec: bool,
    ) -> Result<()> {
        let fid = self.frame_id;
        self.frame_id = self.frame_id.wrapping_add(1);
        let frags = fragment_payload(payload, fid, is_keyframe, fec);
        for frag in frags {
            self.send_one(addr, PKT_FRAGMENT, &frag).await?;
        }
        Ok(())
    }

    /// Envia um evento de entrada serializado ao par conectado.
    pub async fn send_input(&mut self, event_bytes: &[u8]) -> Result<()> {
        let peer = self.peer()?;
        self.send_one(peer, PKT_INPUT, event_bytes).await
    }

    /// Solicita que o host emita um keyframe (recuperação de perda).
    pub async fn request_keyframe(&mut self) -> Result<()> {
        let peer = self.peer()?;
        self.send_one(peer, PKT_KEYFRAME_REQ, b"").await
    }

    /// Recebe, decifra e reassocia um pacote lógico.
    /// Retorna `None` em caso de timeout ou se for um pacote indecifrável/parcial.
    pub async fn recvfrom(&mut self, wait: Duration) -> Result<Option<Incoming>> {
        let recv = timeout(wait, self.sock.recv_from(&mut self.recv_buf)).await;
        let (n, addr) = match recv {
            Err(_) => return Ok(None),      // timeout (tempo esgotado)
            Ok(Err(e)) => return Err(e.into()),
            Ok(Ok(v)) => v,
        };

        let plaintext = match self.dec.decrypt(&self.recv_buf[..n]) {
            Ok(p) => p,
            Err(_) => return Ok(None), // chave incorreta / corrompido
        };

        let (pkt_type, len) = match unpack_header(&plaintext) {
            Ok(h) => h,
            Err(_) => return Ok(None),
        };
        let end = HEADER_SIZE + len as usize;
        if plaintext.len() < end {
            return Ok(None);
        }
        let payload = &plaintext[HEADER_SIZE..end];

        if pkt_type == PKT_FRAGMENT {
            match self.reassembler.push(payload)? {
                Reassembled::Complete(frame) => Ok(Some(Incoming {
                    addr,
                    pkt_type: PKT_VIDEO,
                    payload: frame,
                    need_keyframe: false,
                })),
                Reassembled::Pending => Ok(None),
                Reassembled::NeedKeyframe => Ok(Some(Incoming {
                    addr,
                    pkt_type: PKT_VIDEO,
                    payload: Vec::new(),
                    need_keyframe: true,
                })),
            }
        } else {
            Ok(Some(Incoming {
                addr,
                pkt_type,
                payload: payload.to_vec(),
                need_keyframe: false,
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::crypto::{derive_key, DIR_CLIENT_TO_HOST, DIR_HOST_TO_CLIENT};

    /// Cifras de uma ponta: (enc da direção que ela envia, dec da que ela recebe).
    /// As direções precisam ser opostas entre a e b — é o que impede reutilização
    /// de nonce entre os dois lados, que compartilham a mesma chave.
    fn ciphers(password: &str, enc_dir: u32, dec_dir: u32) -> (Cipher, Cipher) {
        let key = derive_key(password);
        (Cipher::new(&key, enc_dir), Cipher::new(&key, dec_dir))
    }

    async fn connected_pair(pw: &str) -> (UdpSocket, UdpSocket) {
        let addr: SocketAddr = "127.0.0.1:0".parse().unwrap();
        let (a_enc, a_dec) = ciphers(pw, DIR_HOST_TO_CLIENT, DIR_CLIENT_TO_HOST);
        let (b_enc, b_dec) = ciphers(pw, DIR_CLIENT_TO_HOST, DIR_HOST_TO_CLIENT);
        let mut a = UdpSocket::bind(addr, a_enc, a_dec).await.unwrap();
        let mut b = UdpSocket::bind(addr, b_enc, b_dec).await.unwrap();
        let a_addr = a.local_addr().unwrap();
        let b_addr = b.local_addr().unwrap();
        a.connect(b_addr);
        b.connect(a_addr);
        (a, b)
    }

    #[tokio::test]
    async fn input_round_trip() {
        let (mut a, mut b) = connected_pair("pw").await;
        a.send_input(b"hello-event").await.unwrap();
        let got = b.recvfrom(Duration::from_secs(1)).await.unwrap().unwrap();
        assert_eq!(got.pkt_type, PKT_INPUT);
        assert_eq!(got.payload, b"hello-event");
    }

    #[tokio::test]
    async fn large_video_fragments_and_reassembles() {
        let (mut a, mut b) = connected_pair("pw").await;
        let frame: Vec<u8> = (0..20000u32).map(|i| i as u8).collect();
        a.send_video(&frame, true, true).await.unwrap();

        let mut assembled = None;
        for _ in 0..64 {
            if let Some(inc) = b.recvfrom(Duration::from_millis(200)).await.unwrap()
                && inc.pkt_type == PKT_VIDEO && !inc.need_keyframe {
                    assembled = Some(inc.payload);
                    break;
                }
        }
        assert_eq!(assembled, Some(frame));
    }

    #[tokio::test]
    async fn timeout_returns_none() {
        let (mut a, _b) = connected_pair("pw").await;
        let got = a.recvfrom(Duration::from_millis(50)).await.unwrap();
        assert!(got.is_none());
    }

    #[tokio::test]
    async fn wrong_password_is_dropped() {
        let addr: SocketAddr = "127.0.0.1:0".parse().unwrap();
        let (a_enc, a_dec) = ciphers("right", DIR_HOST_TO_CLIENT, DIR_CLIENT_TO_HOST);
        let (b_enc, b_dec) = ciphers("wrong", DIR_CLIENT_TO_HOST, DIR_HOST_TO_CLIENT);
        let mut a = UdpSocket::bind(addr, a_enc, a_dec).await.unwrap();
        let mut b = UdpSocket::bind(addr, b_enc, b_dec).await.unwrap();
        let b_addr = b.local_addr().unwrap();
        a.connect(b_addr);
        a.send_input(b"secret").await.unwrap();
        let got = b.recvfrom(Duration::from_millis(200)).await.unwrap();
        assert!(got.is_none());
    }
}
