// --------------------------------------------------------------------
// Mapeia eventos da GUI/ponteiro para InputEvents e traduz coordenadas
// do canvas para coordenadas de tela do host (ciente de letterbox), combinando
// com a escala aplicada pelo renderizador. Lógica pura — testada unitariamente.
// --------------------------------------------------------------------

use crate::core::input::{InputEvent, MouseButton};

/// Geometria da imagem de vídeo conforme desenhada dentro do canvas (com barras pretas/letterboxed).
#[derive(Debug, Clone, Copy)]
pub struct Letterbox {
    pub host_w: u32,
    pub host_h: u32,
    /// Canto superior esquerdo da imagem dentro do canvas.
    pub img_x: f32,
    pub img_y: f32,
    /// Tamanho da imagem exibida dentro do canvas.
    pub img_w: f32,
    pub img_h: f32,
}

impl Letterbox {
    /// Computa a geometria do letterbox para um quadro do host exibido em um canvas.
    pub fn compute(host_w: u32, host_h: u32, canvas_w: f32, canvas_h: f32) -> Self {
        if host_w == 0 || host_h == 0 || canvas_w <= 0.0 || canvas_h <= 0.0 {
            return Self {
                host_w,
                host_h,
                img_x: 0.0,
                img_y: 0.0,
                img_w: 1.0,
                img_h: 1.0,
            };
        }
        let scale = (canvas_w / host_w as f32).min(canvas_h / host_h as f32);
        let img_w = host_w as f32 * scale;
        let img_h = host_h as f32 * scale;
        Self {
            host_w,
            host_h,
            img_x: (canvas_w - img_w) / 2.0,
            img_y: (canvas_h - img_h) / 2.0,
            img_w,
            img_h,
        }
    }

    /// Mapeia uma coordenada do canvas para uma coordenada de tela do host, ou `None` se
    /// o ponto estiver fora da imagem exibida.
    pub fn to_host(self, cx: f32, cy: f32) -> Option<(i32, i32)> {
        if self.img_w <= 1.0 || self.img_h <= 1.0 {
            return None;
        }
        let rx = (cx - self.img_x) / self.img_w;
        let ry = (cy - self.img_y) / self.img_h;
        if !(0.0..=1.0).contains(&rx) || !(0.0..=1.0).contains(&ry) {
            return None;
        }
        let x = (rx * self.host_w as f32).round() as i32;
        let y = (ry * self.host_h as f32).round() as i32;
        Some((
            x.clamp(0, self.host_w as i32 - 1),
            y.clamp(0, self.host_h as i32 - 1),
        ))
    }
}

/// Cria um evento de movimentação do mouse a partir de uma coordenada do canvas.
pub fn mouse_move(lb: &Letterbox, cx: f32, cy: f32) -> Option<InputEvent> {
    lb.to_host(cx, cy)
        .map(|(x, y)| InputEvent::MouseMove { x, y })
}

pub fn mouse_button(button: MouseButton, pressed: bool) -> InputEvent {
    InputEvent::MouseButton { button, pressed }
}

pub fn mouse_scroll(dx: i32, dy: i32) -> InputEvent {
    InputEvent::MouseScroll { dx, dy }
}

pub fn key(keysym: impl Into<String>, pressed: bool) -> InputEvent {
    InputEvent::Key {
        key: keysym.into(),
        pressed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letterbox_wide_canvas_centers_horizontally() {
        // Host 16:9 em um canvas mais largo -> pillarboxed (barras verticais).
        let lb = Letterbox::compute(1920, 1080, 2000.0, 1000.0);
        assert!(lb.img_y.abs() < 0.001, "no vertical bars expected");
        assert!(lb.img_x > 0.0, "horizontal bars expected");
    }

    #[test]
    fn center_maps_to_host_center() {
        let lb = Letterbox::compute(1000, 1000, 500.0, 500.0);
        let (x, y) = lb.to_host(250.0, 250.0).unwrap();
        assert!((x - 500).abs() <= 1);
        assert!((y - 500).abs() <= 1);
    }

    #[test]
    fn corner_maps_to_origin() {
        let lb = Letterbox::compute(800, 600, 800.0, 600.0);
        let (x, y) = lb.to_host(0.0, 0.0).unwrap();
        assert_eq!((x, y), (0, 0));
    }

    #[test]
    fn outside_image_returns_none() {
        // Pillarboxed: x=0 fica na barra preta da esquerda.
        let lb = Letterbox::compute(1920, 1080, 2000.0, 1000.0);
        assert!(lb.to_host(0.0, 500.0).is_none());
    }

    #[test]
    fn round_trip_maps_within_bounds() {
        let lb = Letterbox::compute(1280, 720, 640.0, 360.0);
        let (x, y) = lb.to_host(320.0, 180.0).unwrap();
        assert!((0..1280).contains(&x));
        assert!((0..720).contains(&y));
    }
}
