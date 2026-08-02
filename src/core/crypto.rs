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
    encrypt_counter: u64,
}

impl Cipher {
    pub fn new(key: &[u8; KEY_SIZE]) -> Self {
        let aead = ChaCha20Poly1305::new(key.into());
        Self {
            aead,
            encrypt_counter: 0,
        }
    }

    /// Criptografa o texto plano. Retorna bytes de transmissão: nonce(12) + texto cifrado + tag(16).
    pub fn encrypt(&mut self, plaintext: &[u8]) -> Result<Vec<u8>> {
        let nonce_bytes = counter_to_nonce(self.encrypt_counter);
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

    /// Decriptografa os bytes de transmissão. Retorna erro se a autenticação falhar.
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
        let nonce = Nonce::from(nonce_bytes);
        let ct = &wire[NONCE_SIZE..];
        self.aead
            .decrypt(&nonce, ct)
            .map_err(|e| anyhow!("decrypt failed: {e}"))
    }
}

// ---- auxiliares ----

/// Cria um nonce big-endian de 12 bytes a partir de um contador u64 (corresponde ao Python
/// `counter.to_bytes(12, "big")`: 4 bytes de zero iniciais + 8 bytes do contador).
fn counter_to_nonce(counter: u64) -> [u8; NONCE_SIZE] {
    let mut nonce = [0u8; NONCE_SIZE];
    nonce[NONCE_SIZE - 8..].copy_from_slice(&counter.to_be_bytes());
    nonce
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
        let mut enc = Cipher::new(&key);
        let mut dec = Cipher::new(&key);
        let msg = b"hello remote desktop";
        let wire = enc.encrypt(msg).unwrap();
        assert_eq!(dec.decrypt(&wire).unwrap(), msg);
    }

    #[test]
    fn empty_plaintext_produces_28_bytes() {
        let key = derive_key("secret");
        let mut enc = Cipher::new(&key);
        let wire = enc.encrypt(b"").unwrap();
        assert_eq!(wire.len(), NONCE_SIZE + TAG_SIZE);
    }

    #[test]
    fn first_nonce_is_all_zero() {
        let key = derive_key("secret");
        let mut enc = Cipher::new(&key);
        let wire = enc.encrypt(b"x").unwrap();
        assert_eq!(&wire[..NONCE_SIZE], &[0u8; NONCE_SIZE]);
    }

    #[test]
    fn nonce_increments() {
        let key = derive_key("secret");
        let mut enc = Cipher::new(&key);
        let w0 = enc.encrypt(b"a").unwrap();
        let w1 = enc.encrypt(b"a").unwrap();
        assert_eq!(&w0[..NONCE_SIZE], &counter_to_nonce(0));
        assert_eq!(&w1[..NONCE_SIZE], &counter_to_nonce(1));
    }

    #[test]
    fn corrupted_data_fails() {
        let key = derive_key("secret");
        let mut enc = Cipher::new(&key);
        let mut dec = Cipher::new(&key);
        let mut wire = enc.encrypt(b"payload").unwrap();
        let last = wire.len() - 1;
        wire[last] ^= 0xFF;
        assert!(dec.decrypt(&wire).is_err());
    }

    #[test]
    fn wrong_password_fails() {
        let mut enc = Cipher::new(&derive_key("right"));
        let mut dec = Cipher::new(&derive_key("wrong"));
        let wire = enc.encrypt(b"payload").unwrap();
        assert!(dec.decrypt(&wire).is_err());
    }

    #[test]
    fn too_short_packet_fails() {
        let mut dec = Cipher::new(&derive_key("secret"));
        assert!(dec.decrypt(&[0u8; 10]).is_err());
    }
}
