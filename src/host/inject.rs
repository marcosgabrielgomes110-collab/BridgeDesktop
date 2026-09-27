// --------------------------------------------------------------------
// Injeção de entrada. `InputSink` abstrai o ato de aplicar um
// InputEvent na máquina local para que o servidor possa ser testado com um
// mock. `EnigoInjector` é o backend multiplataforma real (enigo:
// x11rb no Linux, bindings nativos no Windows/macOS — sem xdotool/root).
// --------------------------------------------------------------------

use anyhow::{anyhow, Result};

use crate::core::input::{InputEvent, MouseButton};

/// Algo capaz de aplicar eventos de entrada localmente.
pub trait InputSink: Send {
    fn inject(&mut self, event: &InputEvent) -> Result<()>;
}

// ---- backend enigo ----

use enigo::{
    Axis, Button, Coordinate, Direction, Enigo, Key, Keyboard, Mouse, Settings,
};

pub struct EnigoInjector {
    enigo: Enigo,
}

impl EnigoInjector {
    pub fn new() -> Result<Self> {
        let enigo = Enigo::new(&Settings::default())
            .map_err(|e| anyhow!("failed to initialize input backend: {e}"))?;
        Ok(Self { enigo })
    }
}

impl InputSink for EnigoInjector {
    fn inject(&mut self, event: &InputEvent) -> Result<()> {
        match event {
            InputEvent::MouseMove { x, y } => {
                // Coordenadas vêm da rede: mesma defesa do scroll, agora aqui também.
                const MAX_COORD: i32 = 32_767;
                self.enigo
                    .move_mouse(
                        (*x).clamp(0, MAX_COORD),
                        (*y).clamp(0, MAX_COORD),
                        Coordinate::Abs,
                    )
                    .map_err(|e| anyhow!("move_mouse: {e}"))?;
            }
            InputEvent::MouseButton { button, pressed } => {
                let dir = if *pressed {
                    Direction::Press
                } else {
                    Direction::Release
                };
                self.enigo
                    .button(map_button(*button), dir)
                    .map_err(|e| anyhow!("button: {e}"))?;
            }
            InputEvent::MouseScroll { dx, dy } => {
                // Limitador defensivo (clamp): nunca deixa um valor ruim inundar cliques XTEST.
                const MAX_SCROLL: i32 = 15;
                let dy = (*dy).clamp(-MAX_SCROLL, MAX_SCROLL);
                let dx = (*dx).clamp(-MAX_SCROLL, MAX_SCROLL);
                if dy != 0 {
                    self.enigo
                        .scroll(dy, Axis::Vertical)
                        .map_err(|e| anyhow!("scroll v: {e}"))?;
                }
                if dx != 0 {
                    self.enigo
                        .scroll(dx, Axis::Horizontal)
                        .map_err(|e| anyhow!("scroll h: {e}"))?;
                }
            }
            InputEvent::Key { key, pressed } => {
                let dir = if *pressed {
                    Direction::Press
                } else {
                    Direction::Release
                };
                let k = keysym_to_key(key)
                    .ok_or_else(|| anyhow!("unmapped key: {key}"))?;
                self.enigo.key(k, dir).map_err(|e| anyhow!("key: {e}"))?;
            }
        }
        Ok(())
    }
}

fn map_button(b: MouseButton) -> Button {
    match b {
        MouseButton::Left => Button::Left,
        MouseButton::Right => Button::Right,
        MouseButton::Middle => Button::Middle,
    }
}

/// Mapeia um keysym no estilo Tkinter (conforme produzido pelo cliente GUI) para uma Key do enigo.
/// Caracteres únicos imprimíveis recaem para `Key::Unicode`.
pub fn keysym_to_key(keysym: &str) -> Option<Key> {
    let named = match keysym {
        "Return" | "KP_Enter" => Key::Return,
        "BackSpace" => Key::Backspace,
        "Tab" => Key::Tab,
        "Escape" => Key::Escape,
        "space" => Key::Space,
        "Delete" => Key::Delete,
        "Home" => Key::Home,
        "End" => Key::End,
        "Prior" => Key::PageUp,
        "Next" => Key::PageDown,
        "Left" => Key::LeftArrow,
        "Right" => Key::RightArrow,
        "Up" => Key::UpArrow,
        "Down" => Key::DownArrow,
        "Shift_L" => Key::LShift,
        "Shift_R" => Key::RShift,
        "Control_L" => Key::LControl,
        "Control_R" => Key::RControl,
        "Alt_L" | "Alt_R" => Key::Alt,
        "Meta_L" | "Meta_R" | "Super_L" | "Super_R" => Key::Meta,
        _ => {
            let mut chars = keysym.chars();
            let first = chars.next()?;
            if chars.next().is_none() {
                return Some(Key::Unicode(first));
            }
            return None;
        }
    };
    Some(named)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_char_maps_to_unicode() {
        assert!(matches!(keysym_to_key("a"), Some(Key::Unicode('a'))));
        assert!(matches!(keysym_to_key("Z"), Some(Key::Unicode('Z'))));
        assert!(matches!(keysym_to_key("5"), Some(Key::Unicode('5'))));
    }

    #[test]
    fn named_keys_map() {
        assert!(matches!(keysym_to_key("Return"), Some(Key::Return)));
        assert!(matches!(keysym_to_key("Control_L"), Some(Key::LControl)));
        assert!(matches!(keysym_to_key("Left"), Some(Key::LeftArrow)));
        assert!(matches!(keysym_to_key("space"), Some(Key::Space)));
    }

    #[test]
    fn unknown_multichar_is_none() {
        assert!(keysym_to_key("NoSuchKey").is_none());
    }

    #[test]
    fn button_mapping() {
        assert!(matches!(map_button(MouseButton::Left), Button::Left));
        assert!(matches!(map_button(MouseButton::Right), Button::Right));
        assert!(matches!(map_button(MouseButton::Middle), Button::Middle));
    }
}
