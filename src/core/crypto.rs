// --------------------------------------------------------------------
// Criptografia de chave simétrica para pacotes UDP.
// Derivação de chave: PBKDF2-HMAC-SHA256 a partir de senha.
// Cifra AEAD: ChaCha20-Poly1305 com nonce incremental de 12 bytes.
// Formato de transmissão: nonce(12B) + texto cifrado + tag_poly1305(16B).
// Portado de prototipo-funcional/reomotedesk/core/crypto.py
// --------------------------------------------------------------------

use anyhow::{anyhow, Result};
use chacha20poly1305::aead::Aead;
use chacha20poly1305::{ChaCha20Poly1305, KeyInit, Nonce};
use sha2::Sha256;

// ---- parâmetros de criptografia ----

pub const NONCE_SIZE: usize = 12;
pub const KEY_SIZE: usize = 32;
pub const TAG_SIZE: usize = 16;
const PBKDF2_ITERATIONS: u32 = 100_000;
const DEFAULT_SALT: &[u8] = b"reomotedesk-v1";

/// Identificador de direção embutido nos 4 primeiros bytes do nonce.
///
/// Host e cliente derivam a MESMA chave da mesma senha. Sem separar a direção,
/// os dois começam o contador em 0 e cifram o primeiro pacote com o mesmo par
/// (chave, nonce) — reutilização de nonce em AEAD, que vaza o XOR dos textos
/// claros e permite forjar pacotes com tag válida.
pub const DIR_HOST_TO_CLIENT: u32 = 1;
pub const DIR_CLIENT_TO_HOST: u32 = 2;

// ---- derivação de chave ----

/// Deriva uma chave ChaCha20 de 32 bytes a partir de uma senha via PBKDF2-HMAC-SHA256.
pub fn derive_key(password: &str) -> [u8; KEY_SIZE] {
    let mut key = [0u8; KEY_SIZE];
    pbkdf2::pbkdf2_hmac::<Sha256>(
        password.as_bytes(),
        DEFAULT_SALT,
        PBKDF2_ITERATIONS,
        &mut key,
    );
    key
}

// ---- cifra simétrica ----

pub struct Cipher {
    aead: ChaCha20Poly1305,
    dir: u32,
    encrypt_counter: u64,
    replay: ReplayWindow,
}

impl Cipher {
    /// `dir` identifica a direção do fluxo e é embutido no nonce (ver
    /// `DIR_HOST_TO_CLIENT` / `DIR_CLIENT_TO_HOST`). Precisa ser diferente em cada
    /// ponta, senão as duas geram a mesma sequência de nonces sob a mesma chave.
    pub fn new(key: &[u8; KEY_SIZE], dir: u32) -> Self {
        let aead = ChaCha20Poly1305::new(key.into());
        Self {
            aead,
            dir,
            encrypt_counter: 0,
            replay: ReplayWindow::new(),
        }
    }

    /// Criptografa o texto plano. Retorna bytes de transmissão: nonce(12) + texto cifrado + tag(16).
    pub fn encrypt(&mut self, plaintext: &[u8]) -> Result<Vec<u8>> {
        let nonce_bytes = counter_to_nonce(self.dir, self.encrypt_counter);
        self.encrypt_counter += 1;
        let nonce = Nonce::from(nonce_bytes);
        let ct = self
            .aead
            .encrypt(&nonce, plaintext)
            .map_err(|e| anyhow!("encrypt failed: {e}"))?;
        let mut wire = Vec::with_capacity(NONCE_SIZE + ct.len());
        wire.extend_from_slice(&nonce_bytes);
        wire.extend_from_slice(&ct);
        Ok(wire)
    }

    /// Decriptografa os bytes de transmissão. Retorna erro se a autenticação falhar
    /// ou se o nonce já tiver sido visto (replay).
    pub fn decrypt(&mut self, wire: &[u8]) -> Result<Vec<u8>> {
        if wire.len() < NONCE_SIZE + TAG_SIZE {
            return Err(anyhow!(
                "packet too short: {} bytes (need at least {})",
                wire.len(),
                NONCE_SIZE + TAG_SIZE
            ));
        }
        let mut nonce_bytes = [0u8; NONCE_SIZE];
        nonce_bytes.copy_from_slice(&wire[..NONCE_SIZE]);

        // Checa replay ANTES de decifrar, mas só marca o nonce DEPOIS que a
        // autenticação passar — senão um pacote forjado envenenaria a janela.
        let counter = nonce_to_counter(&nonce_bytes);
        if !self.replay.accepts(counter) {
            return Err(anyhow!("replayed nonce: {counter}"));
        }

        let nonce = Nonce::from(nonce_bytes);
        let ct = &wire[NONCE_SIZE..];
        let plaintext = self
            .aead
            .decrypt(&nonce, ct)
            .map_err(|e| anyhow!("decrypt failed: {e}"))?;
        self.replay.mark(counter);
        Ok(plaintext)
    }
}

// ---- auxiliares ----

/// Monta o nonce de 12 bytes: 4 bytes de direção + contador big-endian de 8 bytes.
///
/// Os 4 primeiros bytes ficavam sempre zerados, o que fazia host e cliente
/// (mesma chave, contador começando em 0 dos dois lados) usarem o mesmo nonce
/// no primeiro pacote. A direção ocupa exatamente esse espaço.
fn counter_to_nonce(dir: u32, counter: u64) -> [u8; NONCE_SIZE] {
    let mut nonce = [0u8; NONCE_SIZE];
    nonce[..4].copy_from_slice(&dir.to_be_bytes());
    nonce[4..].copy_from_slice(&counter.to_be_bytes());
    nonce
}

/// Extrai o contador de um nonce recebido (descarta os 4 bytes de direção).
fn nonce_to_counter(nonce: &[u8; NONCE_SIZE]) -> u64 {
    let mut c = [0u8; 8];
    c.copy_from_slice(&nonce[4..]);
    u64::from_be_bytes(c)
}

// ---- janela anti-replay ----

/// Janela deslizante de 64 posições, no estilo do anti-replay do IPsec.
///
/// Rejeita nonce repetido sem exigir ordem estrita — reordenação é normal em UDP
/// e o reassembler de fragmentos já depende de tolerar chegada fora de ordem.
pub struct ReplayWindow {
    top: u64,
    bitmap: u64,
}

impl Default for ReplayWindow {
    fn default() -> Self {
        Self::new()
    }
}

impl ReplayWindow {
    /// `top = 0` com o bit 0 limpo significa "nada visto ainda": o nonce 0 ainda passa.
    pub fn new() -> Self {
        Self { top: 0, bitmap: 0 }
    }

    /// O nonce é novo e está dentro da janela?
    pub fn accepts(&self, counter: u64) -> bool {
        if counter > self.top {
            return true;
        }
        let diff = self.top - counter;
        diff < 64 && (self.bitmap >> diff) & 1 == 0
    }

    /// Marca o nonce como visto. Chamar só depois de autenticar o pacote.
    pub fn mark(&mut self, counter: u64) {
        if counter > self.top {
            let shift = counter - self.top;
            self.bitmap = if shift >= 64 {
                1
            } else {
                (self.bitmap << shift) | 1
            };
            self.top = counter;
        } else {
            let diff = self.top - counter;
            if diff < 64 {
                self.bitmap |= 1u64 << diff;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derive_key_is_deterministic() {
        assert_eq!(derive_key("abc"), derive_key("abc"));
    }

    #[test]
    fn derive_key_differs_by_password() {
        assert_ne!(derive_key("abc"), derive_key("def"));
    }

    #[test]
    fn derive_key_len() {
        assert_eq!(derive_key("abc").len(), KEY_SIZE);
    }

    #[test]
    fn encrypt_decrypt_round_trip() {
        let key = derive_key("secret");
        let mut enc = Cipher::new(&key, DIR_HOST_TO_CLIENT);
        let mut dec = Cipher::new(&key, DIR_CLIENT_TO_HOST);
        let msg = b"hello remote desktop";
        let wire = enc.encrypt(msg).unwrap();
        assert_eq!(dec.decrypt(&wire).unwrap(), msg);
    }

    #[test]
    fn empty_plaintext_produces_28_bytes() {
        let key = derive_key("secret");
        let mut enc = Cipher::new(&key, DIR_HOST_TO_CLIENT);
        let wire = enc.encrypt(b"").unwrap();
        assert_eq!(wire.len(), NONCE_SIZE + TAG_SIZE);
    }

    #[test]
    fn first_nonce_encodes_direction_and_zero_counter() {
        let key = derive_key("secret");
        let mut enc = Cipher::new(&key, DIR_HOST_TO_CLIENT);
        let wire = enc.encrypt(b"x").unwrap();
        assert_eq!(&wire[..NONCE_SIZE], &counter_to_nonce(DIR_HOST_TO_CLIENT, 0));
    }

    #[test]
    fn nonce_increments() {
        let key = derive_key("secret");
        let mut enc = Cipher::new(&key, DIR_HOST_TO_CLIENT);
        let w0 = enc.encrypt(b"a").unwrap();
        let w1 = enc.encrypt(b"a").unwrap();
        assert_eq!(
            &w0[..NONCE_SIZE],
            &counter_to_nonce(DIR_HOST_TO_CLIENT, 0)
        );
        assert_eq!(
            &w1[..NONCE_SIZE],
            &counter_to_nonce(DIR_HOST_TO_CLIENT, 1)
        );
    }

    /// Regressão do bug de reutilização de nonce: host e cliente compartilham a
    /// mesma chave e ambos começam o contador em 0. Sem separação de direção, os
    /// dois primeiros pacotes saíam com o mesmo par (chave, nonce).
    #[test]
    fn host_and_client_never_share_a_nonce() {
        let key = derive_key("secret");
        let mut host = Cipher::new(&key, DIR_HOST_TO_CLIENT);
        let mut client = Cipher::new(&key, DIR_CLIENT_TO_HOST);
        for _ in 0..8 {
            let h = host.encrypt(b"mesmo texto").unwrap();
            let c = client.encrypt(b"mesmo texto").unwrap();
            assert_ne!(
                &h[..NONCE_SIZE],
                &c[..NONCE_SIZE],
                "host e cliente geraram o mesmo nonce sob a mesma chave"
            );
        }
    }

    #[test]
    fn corrupted_data_fails() {
        let key = derive_key("secret");
        let mut enc = Cipher::new(&key, DIR_HOST_TO_CLIENT);
        let mut dec = Cipher::new(&key, DIR_CLIENT_TO_HOST);
        let mut wire = enc.encrypt(b"payload").unwrap();
        let last = wire.len() - 1;
        wire[last] ^= 0xFF;
        assert!(dec.decrypt(&wire).is_err());
    }

    #[test]
    fn wrong_password_fails() {
        let mut enc = Cipher::new(&derive_key("right"), DIR_HOST_TO_CLIENT);
        let mut dec = Cipher::new(&derive_key("wrong"), DIR_CLIENT_TO_HOST);
        let wire = enc.encrypt(b"payload").unwrap();
        assert!(dec.decrypt(&wire).is_err());
    }

    #[test]
    fn too_short_packet_fails() {
        let mut dec = Cipher::new(&derive_key("secret"), DIR_CLIENT_TO_HOST);
        assert!(dec.decrypt(&[0u8; 10]).is_err());
    }

    // ---- anti-replay ----

    #[test]
    fn replay_of_a_valid_packet_is_rejected() {
        let key = derive_key("secret");
        let mut enc = Cipher::new(&key, DIR_HOST_TO_CLIENT);
        let mut dec = Cipher::new(&key, DIR_CLIENT_TO_HOST);
        let wire = enc.encrypt(b"tecla").unwrap();
        assert_eq!(dec.decrypt(&wire).unwrap(), b"tecla");
        assert!(
            dec.decrypt(&wire).is_err(),
            "o mesmo pacote foi aceito duas vezes"
        );
    }

    /// Reordenação é normal em UDP; a janela precisa aceitar sem virar retrocesso.
    #[test]
    fn reordered_packets_are_accepted() {
        let key = derive_key("secret");
        let mut enc = Cipher::new(&key, DIR_HOST_TO_CLIENT);
        let mut dec = Cipher::new(&key, DIR_CLIENT_TO_HOST);
        let a = enc.encrypt(b"a").unwrap();
        let b = enc.encrypt(b"b").unwrap();
        let c = enc.encrypt(b"c").unwrap();
        assert_eq!(dec.decrypt(&c).unwrap(), b"c");
        assert_eq!(dec.decrypt(&a).unwrap(), b"a");
        assert_eq!(dec.decrypt(&b).unwrap(), b"b");
    }

    /// Um pacote forjado que falha na autenticação não pode envenenar a janela.
    #[test]
    fn forged_packet_does_not_poison_the_window() {
        let key = derive_key("secret");
        let mut enc = Cipher::new(&key, DIR_HOST_TO_CLIENT);
        let mut dec = Cipher::new(&key, DIR_CLIENT_TO_HOST);

        // Nonce futuro (contador altíssimo) + lixo: não autentica.
        let mut forged = counter_to_nonce(DIR_HOST_TO_CLIENT, u64::MAX).to_vec();
        forged.extend_from_slice(&[0u8; TAG_SIZE + 4]);
        assert!(dec.decrypt(&forged).is_err());

        // O pacote legítimo seguinte ainda tem que passar.
        let wire = enc.encrypt(b"ok").unwrap();
        assert_eq!(dec.decrypt(&wire).unwrap(), b"ok");
    }

    #[test]
    fn replay_window_accepts_new_rejects_repeat() {
        let mut w = ReplayWindow::new();
        assert!(w.accepts(0));
        w.mark(0);
        assert!(!w.accepts(0));
        assert!(w.accepts(1));
        w.mark(1);
        assert!(!w.accepts(1));
        assert!(w.accepts(2));
    }

    #[test]
    fn replay_window_rejects_out_of_window() {
        let mut w = ReplayWindow::new();
        w.mark(500);
        assert!(w.accepts(499), "dentro da janela");
        assert!(!w.accepts(500 - 64), "fora da janela de 64");
        assert!(w.accepts(501), "acima do topo");
    }

    #[test]
    fn replay_window_survives_large_jump() {
        let mut w = ReplayWindow::new();
        w.mark(0);
        w.mark(u64::MAX - 1);
        assert!(w.accepts(u64::MAX));
        w.mark(u64::MAX);
        assert!(!w.accepts(u64::MAX));
    }
}
