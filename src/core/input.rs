// --------------------------------------------------------------------
// Tipos de eventos de entrada (movimento do mouse/botão/rolagem, teclado) e
// serialização binária compacta. Codificação varint sem alocação para ~5-8 bytes
// por evento (contra ~60 bytes em JSON).
// Portado de prototipo-funcional/reomotedesk/core/input.py — o formato de
// transmissão é compatível byte a byte com a implementação Python.
// --------------------------------------------------------------------

use anyhow::{anyhow, bail, Result};

// ---- tipos de evento ----

#[derive(Debug, Clone, PartialEq)]
pub enum InputEvent {
    MouseMove { x: i32, y: i32 },
    MouseButton { button: MouseButton, pressed: bool },
    MouseScroll { dx: i32, dy: i32 },
    Key { key: String, pressed: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum MouseButton {
    Left = 1,
    Right = 2,
    Middle = 3,
}

impl MouseButton {
    fn as_u8(self) -> u8 {
        self as u8
    }

    fn from_u8(b: u8) -> MouseButton {
        match b {
            2 => MouseButton::Right,
            3 => MouseButton::Middle,
            _ => MouseButton::Left,
        }
    }
}

// ---- tags binárias ----

const TAG_MOUSE_MOVE: u8 = 0x01;
const TAG_MOUSE_BUTTON: u8 = 0x02;
const TAG_MOUSE_SCROLL: u8 = 0x03;
const TAG_KEY: u8 = 0x04;

const PRESSED_FLAG: u8 = 0x80;

// ---- serialização binária ----

/// Codifica um evento como [Tag de 1B][varint payload].
pub fn pack_binary(event: &InputEvent) -> Vec<u8> {
    let mut out = Vec::new();
    match event {
        InputEvent::MouseMove { x, y } => {
            out.push(TAG_MOUSE_MOVE);
            encode_signed_varint_into(*x as i64, &mut out);
            encode_signed_varint_into(*y as i64, &mut out);
        }
        InputEvent::MouseButton { button, pressed } => {
            out.push(TAG_MOUSE_BUTTON);
            let flag = if *pressed { PRESSED_FLAG } else { 0 };
            out.push(button.as_u8() | flag);
        }
        InputEvent::MouseScroll { dx, dy } => {
            out.push(TAG_MOUSE_SCROLL);
            encode_signed_varint_into(*dx as i64, &mut out);
            encode_signed_varint_into(*dy as i64, &mut out);
        }
        InputEvent::Key { key, pressed } => {
            out.push(TAG_KEY);
            let key_bytes = key.as_bytes();
            let flags = (key_bytes.len() as u8 & 0x7F) | if *pressed { PRESSED_FLAG } else { 0 };
            out.push(flags);
            out.extend_from_slice(key_bytes);
        }
    }
    out
}

/// Decodifica os bytes binários de volta no evento tipado correspondente.
pub fn unpack_binary(data: &[u8]) -> Result<InputEvent> {
    let tag = *data.first().ok_or_else(|| anyhow!("empty event buffer"))?;
    match tag {
        TAG_MOUSE_MOVE => {
            let (x, off) = decode_signed_varint(data, 1)?;
            let (y, _) = decode_signed_varint(data, off)?;
            Ok(InputEvent::MouseMove {
                x: x as i32,
                y: y as i32,
            })
        }
        TAG_MOUSE_BUTTON => {
            let byte = *data.get(1).ok_or_else(|| anyhow!("missing button byte"))?;
            Ok(InputEvent::MouseButton {
                button: MouseButton::from_u8(byte & 0x7F),
                pressed: byte & PRESSED_FLAG != 0,
            })
        }
        TAG_MOUSE_SCROLL => {
            let (dx, off) = decode_signed_varint(data, 1)?;
            let (dy, _) = decode_signed_varint(data, off)?;
            Ok(InputEvent::MouseScroll {
                dx: dx as i32,
                dy: dy as i32,
            })
        }
        TAG_KEY => {
            let flags = *data.get(1).ok_or_else(|| anyhow!("missing key flags"))?;
            let pressed = flags & PRESSED_FLAG != 0;
            let key_len = (flags & 0x7F) as usize;
            let end = 2 + key_len;
            let key_bytes = data
                .get(2..end)
                .ok_or_else(|| anyhow!("key bytes truncated"))?;
            let key = std::str::from_utf8(key_bytes)?.to_string();
            Ok(InputEvent::Key { key, pressed })
        }
        other => bail!("unknown binary tag: {other:#04x}"),
    }
}

// ---- varint sinalizado zigzag ----

fn encode_signed_varint_into(n: i64, out: &mut Vec<u8>) {
    let zigzag = if n < 0 {
        ((-n as u64) * 2) - 1
    } else {
        (n as u64) * 2
    };
    encode_varint_into(zigzag, out);
}

#[cfg(test)]
fn encode_signed_varint(n: i64) -> Vec<u8> {
    let mut out = Vec::new();
    encode_signed_varint_into(n, &mut out);
    out
}

fn decode_signed_varint(data: &[u8], offset: usize) -> Result<(i64, usize)> {
    let (zigzag, offset) = decode_varint(data, offset)?;
    // Decode zigzag sem overflow. A forma `-(div_ceil(2) as i64)` estoura com
    // zigzag = u64::MAX (negar i64::MIN): panicava em debug e permitia derrubar
    // o host com 10 bytes de varint.
    let value = ((zigzag >> 1) as i64) ^ -((zigzag & 1) as i64);
    Ok((value, offset))
}

// ---- varint não sinalizado ----

fn encode_varint_into(mut n: u64, out: &mut Vec<u8>) {
    while n > 0x7F {
        out.push(((n & 0x7F) as u8) | 0x80);
        n >>= 7;
    }
    out.push((n & 0x7F) as u8);
}

#[cfg(test)]
fn encode_varint(n: u64) -> Vec<u8> {
    let mut out = Vec::new();
    encode_varint_into(n, &mut out);
    out
}

fn decode_varint(data: &[u8], mut offset: usize) -> Result<(u64, usize)> {
    let mut result: u64 = 0;
    let mut shift: u32 = 0;
    loop {
        let b = *data
            .get(offset)
            .ok_or_else(|| anyhow!("varint truncated"))?;
        offset += 1;
        result |= ((b & 0x7F) as u64) << shift;
        if b & 0x80 == 0 {
            break;
        }
        shift += 7;
        if shift >= 64 {
            bail!("varint overflow");
        }
    }
    Ok((result, offset))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip(event: InputEvent) {
        let packed = pack_binary(&event);
        let decoded = unpack_binary(&packed).unwrap();
        assert_eq!(decoded, event);
    }

    #[test]
    fn round_trip_mouse_move() {
        round_trip(InputEvent::MouseMove { x: 640, y: 480 });
        round_trip(InputEvent::MouseMove { x: -12, y: -900 });
    }

    #[test]
    fn round_trip_mouse_button() {
        for b in [MouseButton::Left, MouseButton::Right, MouseButton::Middle] {
            round_trip(InputEvent::MouseButton {
                button: b,
                pressed: true,
            });
            round_trip(InputEvent::MouseButton {
                button: b,
                pressed: false,
            });
        }
    }

    #[test]
    fn round_trip_mouse_scroll() {
        round_trip(InputEvent::MouseScroll { dx: 0, dy: -1 });
        round_trip(InputEvent::MouseScroll { dx: 3, dy: 2 });
    }

    #[test]
    fn round_trip_key() {
        round_trip(InputEvent::Key {
            key: "a".into(),
            pressed: true,
        });
        round_trip(InputEvent::Key {
            key: "Return".into(),
            pressed: false,
        });
        round_trip(InputEvent::Key {
            key: "Control_L".into(),
            pressed: true,
        });
    }

    #[test]
    fn mouse_move_is_compact() {
        let packed = pack_binary(&InputEvent::MouseMove { x: 640, y: 480 });
        assert!(packed.len() <= 6, "got {} bytes", packed.len());
    }

    #[test]
    fn mouse_button_pressed_flag() {
        let down = pack_binary(&InputEvent::MouseButton {
            button: MouseButton::Right,
            pressed: true,
        });
        assert_eq!(down, vec![TAG_MOUSE_BUTTON, 2 | 0x80]);
        let up = pack_binary(&InputEvent::MouseButton {
            button: MouseButton::Right,
            pressed: false,
        });
        assert_eq!(up, vec![TAG_MOUSE_BUTTON, 2]);
    }

    #[test]
    fn invalid_tag_errors() {
        assert!(unpack_binary(&[0xFF, 0x00]).is_err());
    }

    #[test]
    fn empty_buffer_errors() {
        assert!(unpack_binary(&[]).is_err());
    }

    #[test]
    fn varint_examples() {
        assert_eq!(encode_varint(0), vec![0x00]);
        assert_eq!(encode_varint(127), vec![0x7F]);
        assert_eq!(encode_varint(128), vec![0x80, 0x01]);
    }

    #[test]
    fn zigzag_examples() {
        assert_eq!(encode_signed_varint(0), vec![0x00]);
        assert_eq!(encode_signed_varint(-1), vec![0x01]);
        assert_eq!(encode_signed_varint(1), vec![0x02]);
    }

    #[test]
    fn signed_varint_round_trip() {
        for n in [-1000i64, 0, 1, 1000, i32::MAX as i64, i32::MIN as i64] {
            let bytes = encode_signed_varint(n);
            let (decoded, consumed) = decode_signed_varint(&bytes, 0).unwrap();
            assert_eq!(decoded, n);
            assert_eq!(consumed, bytes.len());
        }
    }

    #[test]
    fn truncated_varint_errors() {
        assert!(unpack_binary(&[TAG_MOUSE_MOVE, 0x80]).is_err());
    }

    #[test]
    fn truncated_key_errors() {
        assert!(unpack_binary(&[TAG_KEY, 5, b'a']).is_err());
    }
}
