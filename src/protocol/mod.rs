//! Protocolo de transmissão: constantes de tipo de pacote, enquadramento (`[type][len][payload]`),
//! fragmentação/reassociação e o transporte UDP criptografado.
#![allow(dead_code)]

pub mod packet;
pub mod transport;
