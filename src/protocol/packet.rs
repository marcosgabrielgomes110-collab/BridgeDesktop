// --------------------------------------------------------------------
// Protocolo de transmissão: constantes de tipo de pacote, enquadramento,
// fragmentação com correção direta de erros (FEC) por XOR por quadro, e reassociação.
// Lógica pura (sem E/S) — totalmente testável por unidade.
//
// Quadro externo (antes de criptografar): [type 1B][len 4B(BE)][payload]
// Payload do fragmento de vídeo:
//   [frame_id 4B][frame_len 4B][flags 1B][frag_idx 2B][frag_total 2B][chunk]
//   flags: bit0 = keyframe, bit1 = fragmento de paridade FEC
// --------------------------------------------------------------------

use anyhow::{bail, Result};
use std::collections::HashMap;

// ---- constantes de tipo de pacote ----

pub const PKT_CONNECT: u8 = 0x01;
pub const PKT_VIDEO: u8 = 0x02;
pub const PKT_INPUT: u8 = 0x03;
pub const PKT_CLOSE: u8 = 0x04;
pub const PKT_FRAGMENT: u8 = 0x06;
pub const PKT_KEYFRAME_REQ: u8 = 0x07;

// ---- constantes de transmissão ----

pub const HEADER_SIZE: usize = 5; // type(1) + len(4)
pub const FRAG_HEADER_SIZE: usize = 13; // frame_id(4)+frame_len(4)+flags(1)+idx(2)+total(2)
pub const MAX_PAYLOAD: usize = 1350; // texto plano máximo antes de fragmentar
pub const MAX_UNFRAGMENTED: usize = 65535;
pub const MAX_CHUNK: usize = MAX_PAYLOAD - HEADER_SIZE - FRAG_HEADER_SIZE;

// ---- flags de fragmentação ----

pub const FLAG_KEYFRAME: u8 = 0x01;
pub const FLAG_FEC_PARITY: u8 = 0x02;

// ---- cabeçalho externo ----

/// Empacota o cabeçalho externo do pacote: [tipo 1B][len 4B big-endian].
pub fn pack_header(pkt_type: u8, payload_len: u32) -> [u8; HEADER_SIZE] {
    let mut h = [0u8; HEADER_SIZE];
    h[0] = pkt_type;
    h[1..5].copy_from_slice(&payload_len.to_be_bytes());
    h
}

/// Desempacota o cabeçalho externo, retornando (tipo, payload_len).
pub fn unpack_header(data: &[u8]) -> Result<(u8, u32)> {
    if data.len() < HEADER_SIZE {
        bail!("header too short: {} bytes", data.len());
    }
    let pkt_type = data[0];
    let len = u32::from_be_bytes([data[1], data[2], data[3], data[4]]);
    Ok((pkt_type, len))
}

// ---- cabeçalho do fragmento ----

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FragHeader {
    pub frame_id: u32,
    pub frame_len: u32,
    pub flags: u8,
    pub frag_idx: u16,
    pub frag_total: u16,
}

impl FragHeader {
    pub fn is_keyframe(&self) -> bool {
        self.flags & FLAG_KEYFRAME != 0
    }

    pub fn is_parity(&self) -> bool {
        self.flags & FLAG_FEC_PARITY != 0
    }

    fn pack_into(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.frame_id.to_be_bytes());
        out.extend_from_slice(&self.frame_len.to_be_bytes());
        out.push(self.flags);
        out.extend_from_slice(&self.frag_idx.to_be_bytes());
        out.extend_from_slice(&self.frag_total.to_be_bytes());
    }

    fn unpack(data: &[u8]) -> Result<(FragHeader, &[u8])> {
        if data.len() < FRAG_HEADER_SIZE {
            bail!("fragment header too short: {} bytes", data.len());
        }
        let frame_id = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
        let frame_len = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
        let flags = data[8];
        let frag_idx = u16::from_be_bytes([data[9], data[10]]);
        let frag_total = u16::from_be_bytes([data[11], data[12]]);
        Ok((
            FragHeader {
                frame_id,
                frame_len,
                flags,
                frag_idx,
                frag_total,
            },
            &data[FRAG_HEADER_SIZE..],
        ))
    }
}

// ---- fragmentação ----

/// Divide um payload em fragmentos de vídeo. Quando `fec` for verdadeiro e houver
/// mais de um fragmento de dados, anexa um único fragmento de paridade XOR que
/// permite recuperar qualquer fragmento de dados perdido.
pub fn fragment_payload(
    payload: &[u8],
    frame_id: u32,
    is_keyframe: bool,
    fec: bool,
) -> Vec<Vec<u8>> {
    let frame_len = payload.len() as u32;
    let total = payload.len().div_ceil(MAX_CHUNK).max(1);
    let base_flags = if is_keyframe { FLAG_KEYFRAME } else { 0 };

    let mut frags = Vec::with_capacity(total + fec as usize);
    let mut parity = vec![0u8; MAX_CHUNK];

    for i in 0..total {
        let start = i * MAX_CHUNK;
        let end = (start + MAX_CHUNK).min(payload.len());
        let chunk = &payload[start..end];

        if fec && total > 1 {
            for (p, b) in parity.iter_mut().zip(chunk.iter()) {
                *p ^= *b;
            }
        }

        let hdr = FragHeader {
            frame_id,
            frame_len,
            flags: base_flags,
            frag_idx: i as u16,
            frag_total: total as u16,
        };
        let mut buf = Vec::with_capacity(FRAG_HEADER_SIZE + chunk.len());
        hdr.pack_into(&mut buf);
        buf.extend_from_slice(chunk);
        frags.push(buf);
    }

    if fec && total > 1 {
        let hdr = FragHeader {
            frame_id,
            frame_len,
            flags: base_flags | FLAG_FEC_PARITY,
            frag_idx: total as u16,
            frag_total: total as u16,
        };
        let mut buf = Vec::with_capacity(FRAG_HEADER_SIZE + MAX_CHUNK);
        hdr.pack_into(&mut buf);
        buf.extend_from_slice(&parity);
        frags.push(buf);
    }

    frags
}

// ---- reassociação ----

/// Resultado ao enviar um fragmento para o reassociador (reassembler).
#[derive(Debug, PartialEq, Eq)]
pub enum Reassembled {
    /// Um quadro completo está pronto.
    Complete(Vec<u8>),
    /// Fragmento armazenado; quadro ainda incompleto.
    Pending,
    /// O quadro não pode mais ser completado (>1 perda, sem FEC disponível): solicita um keyframe.
    NeedKeyframe,
}

struct FrameBuf {
    frame_len: u32,
    frag_total: u16,
    chunks: HashMap<u16, Vec<u8>>,
    parity: Option<Vec<u8>>,
    seq: u64,
}

pub struct Reassembler {
    frames: HashMap<u32, FrameBuf>,
    order: u64,
    max_frames: usize,
}

impl Default for Reassembler {
    fn default() -> Self {
        Self::new(8)
    }
}

impl Reassembler {
    /// `max_frames`: quantos quadros em trânsito manter antes de expulsar o mais antigo.
    pub fn new(max_frames: usize) -> Self {
        Self {
            frames: HashMap::new(),
            order: 0,
            max_frames: max_frames.max(1),
        }
    }

    /// Envia um payload de fragmento (os bytes após o cabeçalho externo).
    pub fn push(&mut self, data: &[u8]) -> Result<Reassembled> {
        let (hdr, chunk) = FragHeader::unpack(data)?;
        // O fragmento de paridade usa frag_idx == frag_total por construção,
        // então só os fragmentos de dados precisam de idx < total.
        if hdr.frag_total == 0 || (!hdr.is_parity() && hdr.frag_idx >= hdr.frag_total) {
            bail!(
                "invalid fragment header: idx={} total={}",
                hdr.frag_idx,
                hdr.frag_total
            );
        }
        self.order += 1;
        let seq = self.order;

        let entry = self.frames.entry(hdr.frame_id).or_insert_with(|| FrameBuf {
            frame_len: hdr.frame_len,
            frag_total: hdr.frag_total,
            chunks: HashMap::new(),
            parity: None,
            seq,
        });
        entry.seq = seq;

        if hdr.is_parity() {
            entry.parity = Some(chunk.to_vec());
        } else {
            entry.chunks.insert(hdr.frag_idx, chunk.to_vec());
        }

        let result = Self::try_complete(hdr.frame_id, self.frames.get_mut(&hdr.frame_id).unwrap());
        match &result {
            Reassembled::Complete(_) | Reassembled::NeedKeyframe => {
                self.frames.remove(&hdr.frame_id);
            }
            Reassembled::Pending => self.evict_if_needed(),
        }
        Ok(result)
    }

    fn try_complete(_frame_id: u32, buf: &FrameBuf) -> Reassembled {
        let total = buf.frag_total as usize;
        let have = buf.chunks.len();

        if have == total {
            return Reassembled::Complete(Self::assemble(buf));
        }

        // Exatamente um fragmento de dados ausente e paridade presente → recupera via XOR.
        if have + 1 == total && buf.parity.is_some() {
            return Reassembled::Complete(Self::recover_with_parity(buf));
        }

        // Mais de um ausente, mas se todos os fragmentos deste quadro não puderem chegar
        // não é cognoscível aqui; quem chama decide pelo timeout. Só escalamos para
        // NeedKeyframe quando a paridade existe mas >1 fragmento de dados ainda está ausente
        // E já temos a paridade em mãos (perda além da capacidade do FEC é possível).
        if buf.parity.is_some() && have + 1 < total {
            return Reassembled::NeedKeyframe;
        }

        Reassembled::Pending
    }

    fn chunk_len(buf: &FrameBuf, idx: usize) -> usize {
        let total = buf.frag_total as usize;
        if idx + 1 < total {
            MAX_CHUNK
        } else {
            (buf.frame_len as usize).saturating_sub((total - 1) * MAX_CHUNK)
        }
    }

    fn assemble(buf: &FrameBuf) -> Vec<u8> {
        let total = buf.frag_total as usize;
        let mut out = Vec::with_capacity(buf.frame_len as usize);
        for i in 0..total {
            out.extend_from_slice(&buf.chunks[&(i as u16)]);
        }
        out.truncate(buf.frame_len as usize);
        out
    }

    fn recover_with_parity(buf: &FrameBuf) -> Vec<u8> {
        let total = buf.frag_total as usize;
        let parity = buf.parity.as_ref().unwrap();

        // Encontra o índice ausente.
        let missing = (0..total as u16)
            .find(|i| !buf.chunks.contains_key(i))
            .expect("esperava-se exatamente um ausente");

        // XOR da paridade com todos os blocos presentes (preenchidos com zeros até MAX_CHUNK).
        let mut recovered = parity.clone();
        recovered.resize(MAX_CHUNK, 0);
        for i in 0..total as u16 {
            if i == missing {
                continue;
            }
            for (r, b) in recovered.iter_mut().zip(buf.chunks[&i].iter()) {
                *r ^= *b;
            }
        }
        recovered.truncate(Self::chunk_len(buf, missing as usize));

        let mut out = Vec::with_capacity(buf.frame_len as usize);
        for i in 0..total as u16 {
            if i == missing {
                out.extend_from_slice(&recovered);
            } else {
                out.extend_from_slice(&buf.chunks[&i]);
            }
        }
        out.truncate(buf.frame_len as usize);
        out
    }

    fn evict_if_needed(&mut self) {
        while self.frames.len() > self.max_frames {
            if let Some((&oldest, _)) = self.frames.iter().min_by_key(|(_, b)| b.seq) {
                self.frames.remove(&oldest);
            } else {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_round_trip() {
        let h = pack_header(PKT_VIDEO, 12345);
        let (t, l) = unpack_header(&h).unwrap();
        assert_eq!(t, PKT_VIDEO);
        assert_eq!(l, 12345);
    }

    #[test]
    fn header_too_short() {
        assert!(unpack_header(&[0x02, 0x00]).is_err());
    }

    fn reassemble_all(frags: &[Vec<u8>]) -> Option<Vec<u8>> {
        let mut r = Reassembler::default();
        let mut out = None;
        for f in frags {
            if let Reassembled::Complete(v) = r.push(f).unwrap() {
                out = Some(v);
            }
        }
        out
    }

    #[test]
    fn small_payload_single_fragment() {
        let payload = vec![7u8; 100];
        let frags = fragment_payload(&payload, 1, true, true);
        assert_eq!(frags.len(), 1); // no parity when single fragment
        assert_eq!(reassemble_all(&frags), Some(payload));
    }

    #[test]
    fn large_payload_fragments_and_reassembles() {
        let payload: Vec<u8> = (0..5000u32).map(|i| i as u8).collect();
        let frags = fragment_payload(&payload, 42, false, false);
        assert!(frags.len() >= 4);
        assert_eq!(reassemble_all(&frags), Some(payload));
    }

    #[test]
    fn out_of_order_reassembles() {
        let payload: Vec<u8> = (0..5000u32).map(|i| (i * 3) as u8).collect();
        let mut frags = fragment_payload(&payload, 7, false, false);
        frags.reverse();
        assert_eq!(reassemble_all(&frags), Some(payload));
    }

    #[test]
    fn fec_recovers_one_lost_middle_fragment() {
        let payload: Vec<u8> = (0..5000u32).map(|i| i as u8).collect();
        let frags = fragment_payload(&payload, 9, false, true);
        // frags: N data + 1 parity. Drop a middle data fragment (idx 1).
        let mut r = Reassembler::default();
        let mut out = None;
        for (i, f) in frags.iter().enumerate() {
            if i == 1 {
                continue;
            }
            if let Reassembled::Complete(v) = r.push(f).unwrap() {
                out = Some(v);
            }
        }
        assert_eq!(out, Some(payload));
    }

    #[test]
    fn fec_recovers_lost_last_short_fragment() {
        // Force last chunk to be short.
        let payload: Vec<u8> = (0..(MAX_CHUNK + 10) as u32).map(|i| i as u8).collect();
        let frags = fragment_payload(&payload, 11, false, true);
        assert_eq!(frags.len(), 3); // 2 data + 1 parity
        let last_data = frags.len() - 2;
        let mut r = Reassembler::default();
        let mut out = None;
        for (i, f) in frags.iter().enumerate() {
            if i == last_data {
                continue;
            }
            if let Reassembled::Complete(v) = r.push(f).unwrap() {
                out = Some(v);
            }
        }
        assert_eq!(out, Some(payload));
    }

    #[test]
    fn two_losses_need_keyframe() {
        let payload: Vec<u8> = (0..6000u32).map(|i| i as u8).collect();
        let frags = fragment_payload(&payload, 13, false, true);
        // Drop two data fragments, keep parity.
        let mut r = Reassembler::default();
        let mut saw_need = false;
        for (i, f) in frags.iter().enumerate() {
            if i == 0 || i == 1 {
                continue;
            }
            if let Reassembled::NeedKeyframe = r.push(f).unwrap() {
                saw_need = true;
            }
        }
        assert!(saw_need);
    }

    #[test]
    fn eviction_drops_oldest() {
        let mut r = Reassembler::new(2);
        // Start 3 distinct incomplete frames (each needs 2+ frags).
        let payload: Vec<u8> = (0..5000u32).map(|i| i as u8).collect();
        for fid in 0..3u32 {
            let frags = fragment_payload(&payload, fid, false, false);
            r.push(&frags[0]).unwrap(); // only first fragment => pending
        }
        assert!(r.frames.len() <= 2);
    }
}
