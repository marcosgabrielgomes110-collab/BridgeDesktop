// --------------------------------------------------------------------
// Captura de tela sob uma trait `FrameSource` independente de backend para que o
// restante do pipeline seja independente de plataforma. O Linux usa x11rb, que
// fala o protocolo X11 sobre um socket (sem dependências de libX11/clang/pipewire).
// `TestPatternSource` fornece uma origem headless para CI e testes.
// Backends para Windows/macOS implementarão a mesma trait posteriormente.
// --------------------------------------------------------------------

use anyhow::{anyhow, Result};

/// Uma origem de quadros RGB brutos (empacotados em 3 bytes/pixel), com dimensões pares.
pub trait FrameSource: Send {
    fn dimensions(&self) -> (usize, usize);
    /// Captura o quadro atual como RGB8 empacotado (`width*height*3` bytes).
    fn grab_rgb(&mut self) -> Result<Vec<u8>>;
}

// ---- padrão de teste (headless / CI) ----

/// Gera um gradiente animado. Não requer tela (display).
pub struct TestPatternSource {
    width: usize,
    height: usize,
    frame: u32,
}

impl TestPatternSource {
    pub fn new(width: usize, height: usize) -> Self {
        Self {
            width: width & !1,
            height: height & !1,
            frame: 0,
        }
    }
}

impl FrameSource for TestPatternSource {
    fn dimensions(&self) -> (usize, usize) {
        (self.width, self.height)
    }

    fn grab_rgb(&mut self) -> Result<Vec<u8>> {
        let mut buf = vec![0u8; self.width * self.height * 3];
        let t = self.frame;
        for y in 0..self.height {
            for x in 0..self.width {
                let i = (y * self.width + x) * 3;
                buf[i] = ((x as u32 + t) & 0xFF) as u8;
                buf[i + 1] = ((y as u32 + t) & 0xFF) as u8;
                buf[i + 2] = ((x as u32 ^ y as u32).wrapping_add(t) & 0xFF) as u8;
            }
        }
        self.frame = self.frame.wrapping_add(4);
        Ok(buf)
    }
}

// ---- enumeração de monitores ----

#[derive(Debug, Clone)]
pub struct MonitorInfo {
    pub index: usize,
    pub x: i16,
    pub y: i16,
    pub width: u16,
    pub height: u16,
    pub primary: bool,
}

// ---- captura X11 (Linux) ----

#[cfg(target_os = "linux")]
#[allow(unused_imports)]
pub use x11::{list_monitors, X11Capture};

// ---- captura DXGI (Windows) ----

#[cfg(target_os = "windows")]
#[allow(unused_imports)]
pub use windows::{list_monitors, XcapCapture};

#[cfg(target_os = "linux")]
mod x11 {
    use super::*;
    use std::os::raw::c_int;
    use x11rb::connection::Connection;
    use x11rb::protocol::randr::ConnectionExt as _;
    use x11rb::protocol::shm::ConnectionExt as _;
    use x11rb::protocol::xproto::{ConnectionExt as _, ImageFormat, Screen};
    use x11rb::rust_connection::RustConnection;

    fn root_screen(conn: &RustConnection, screen_num: usize) -> Screen {
        conn.setup().roots[screen_num].clone()
    }

    /// Lista os monitores via extensão RandR.
    pub fn list_monitors() -> Result<Vec<MonitorInfo>> {
        let (conn, screen_num) = x11rb::connect(None)
            .map_err(|e| anyhow!("cannot connect to X server (is DISPLAY set?): {e}"))?;
        let screen = root_screen(&conn, screen_num);
        let root = screen.root;

        let resources = conn
            .randr_get_monitors(root, true)
            .map_err(|e| anyhow!("randr get_monitors request failed: {e}"))?
            .reply()
            .map_err(|e| anyhow!("randr get_monitors reply failed: {e}"))?;

        let mut out = Vec::new();
        for (index, m) in resources.monitors.iter().enumerate() {
            out.push(MonitorInfo {
                index,
                x: m.x,
                y: m.y,
                width: m.width,
                height: m.height,
                primary: m.primary,
            });
        }

        if out.is_empty() {
            out.push(MonitorInfo {
                index: 0,
                x: 0,
                y: 0,
                width: screen.width_in_pixels,
                height: screen.height_in_pixels,
                primary: true,
            });
        }
        Ok(out)
    }

    /// Segmento de memória compartilhada MIT-SHM anexado ao servidor X.
    struct ShmState {
        shm_id: c_int,
        ptr: *mut u8,
        seg: u32,
        size: usize,
    }

    // ptr aponta para memória local válida até Drop.
    unsafe impl Send for ShmState {}

    impl Drop for ShmState {
        fn drop(&mut self) {
            if !self.ptr.is_null() {
                unsafe {
                    libc::shmdt(self.ptr as *const _);
                    libc::shmctl(self.shm_id, libc::IPC_RMID, std::ptr::null_mut());
                }
            }
        }
    }

    impl ShmState {
        fn new(conn: &RustConnection, width: usize, height: usize) -> Result<Option<Self>> {
            // Verifica se a extensão SHM está disponível.
            let ver = conn
                .shm_query_version()
                .map_err(|e| anyhow!("shm query_version: {e}"))?
                .reply()
                .map_err(|e| anyhow!("shm query_version reply: {e}"))?;
            if ver.major_version == 0 {
                return Ok(None);
            }

            let size = width * height * 4;
            let shm_id =
                unsafe { libc::shmget(libc::IPC_PRIVATE, size, libc::IPC_CREAT | 0o600) };
            if shm_id < 0 {
                return Ok(None);
            }
            let ptr = unsafe { libc::shmat(shm_id, std::ptr::null(), 0) };
            if ptr as isize == -1 {
                unsafe { libc::shmctl(shm_id, libc::IPC_RMID, std::ptr::null_mut()); }
                return Ok(None);
            }

            let seg = conn.generate_id().map_err(|e| anyhow!("gen: {e}"))?;
            conn.shm_attach(seg, shm_id as u32, false)
                .map_err(|e| anyhow!("shm_attach: {e}"))?
                .check()
                .map_err(|e| anyhow!("shm_attach: {e}"))?;

            Ok(Some(Self {
                shm_id,
                ptr: ptr as *mut u8,
                seg,
                size,
            }))
        }
    }

    /// Captura uma região do monitor. Tenta MIT-SHM; fallback para GetImage se indisponível.
    pub struct X11Capture {
        conn: RustConnection,
        root: x11rb::protocol::xproto::Window,
        x: i16,
        y: i16,
        width: usize,
        height: usize,
        shm: Option<ShmState>,
    }

    impl X11Capture {
        pub fn new(monitor: usize) -> Result<Self> {
            let (conn, screen_num) = x11rb::connect(None)
                .map_err(|e| anyhow!("cannot connect to X server (is DISPLAY set?): {e}"))?;
            let screen = root_screen(&conn, screen_num);
            let root = screen.root;

            let monitors = list_monitors()?;
            let m = monitors
                .get(monitor)
                .or_else(|| monitors.first())
                .ok_or_else(|| anyhow!("no monitors found"))?;

            let width = (m.width as usize) & !1;
            let height = (m.height as usize) & !1;

            // SHM opcional: falha silenciosa → fallback GetImage.
            let shm = ShmState::new(&conn, width, height).unwrap_or(None);

            Ok(Self {
                conn,
                root,
                x: m.x,
                y: m.y,
                width,
                height,
                shm,
            })
        }
    }

    // Detach SHM antes do conn ser fechado (ordem de Drop: struct Drop → campos em reverse).
    impl Drop for X11Capture {
        fn drop(&mut self) {
            if let Some(ref shm) = self.shm {
                let _ = self.conn.shm_detach(shm.seg);
            }
        }
    }

    impl FrameSource for X11Capture {
        fn dimensions(&self) -> (usize, usize) {
            (self.width, self.height)
        }

        /// Captura via SHM (zero round-trip de dados) ou fallback GetImage via socket.
        fn grab_rgb(&mut self) -> Result<Vec<u8>> {
            let px = self.width * self.height;
            let raw: Vec<u8> = if let Some(ref shm) = self.shm {
                self.conn
                    .shm_get_image(
                        self.root,
                        self.x,
                        self.y,
                        self.width as u16,
                        self.height as u16,
                        !0,
                        2u8, // Z_PIXMAP
                        shm.seg,
                        0,
                    )
                    .map_err(|e| anyhow!("shm_get_image request: {e}"))?
                    .reply()
                    .map_err(|e| anyhow!("shm_get_image reply: {e}"))?;
                // Dados já estão em shm.ptr; copiamos para Vec.
                let slice = unsafe { std::slice::from_raw_parts(shm.ptr, px * 4) };
                slice.to_vec()
            } else {
                let reply = self
                    .conn
                    .get_image(
                        ImageFormat::Z_PIXMAP,
                        self.root,
                        self.x,
                        self.y,
                        self.width as u16,
                        self.height as u16,
                        !0,
                    )
                    .map_err(|e| anyhow!("get_image request: {e}"))?
                    .reply()
                    .map_err(|e| anyhow!("get_image reply: {e}"))?;
                reply.data
            };

            if raw.len() < px * 4 {
                return Err(anyhow!(
                    "unexpected image size: {} bytes for {}x{}",
                    raw.len(),
                    self.width,
                    self.height
                ));
            }
            let mut rgb = vec![0u8; px * 3];
            // Z_PIXMAP BGRX → RGB
            for i in 0..px {
                let s = i * 4;
                let d = i * 3;
                rgb[d] = raw[s + 2];
                rgb[d + 1] = raw[s + 1];
                rgb[d + 2] = raw[s];
            }
            Ok(rgb)
        }
    }
}

// ---- captura DXGI via xcap (Windows) ----

#[cfg(target_os = "windows")]
mod windows {
    use super::*;

    /// Captura de tela via DXGI Desktop Duplication (xcap).
    pub struct XcapCapture {
        monitor: usize,
        w: usize,
        h: usize,
    }

    impl XcapCapture {
        pub fn new(monitor: usize) -> Result<Self> {
            let monitors = xcap::Monitor::all()
                .map_err(|e| anyhow!("xcap: {e}"))?;
            if monitors.is_empty() {
                return Err(anyhow!("no monitors found"));
            }
            let idx = monitor.min(monitors.len().saturating_sub(1));
            let m = &monitors[idx];
            Ok(Self {
                monitor: idx,
                w: (m.width() as usize) & !1,
                h: (m.height() as usize) & !1,
            })
        }
    }

    impl FrameSource for XcapCapture {
        fn dimensions(&self) -> (usize, usize) {
            (self.w, self.h)
        }

        fn grab_rgb(&mut self) -> Result<Vec<u8>> {
            let monitors = xcap::Monitor::all()
                .map_err(|e| anyhow!("xcap: {e}"))?;
            let m = monitors
                .get(self.monitor)
                .or_else(|| monitors.first())
                .ok_or_else(|| anyhow!("no monitors"))?;
            let img = m
                .capture_image()
                .map_err(|e| anyhow!("xcap capture: {e}"))?;
            let pw = img.width() as usize;
            let ph = img.height() as usize;
            let raw = img.as_raw(); // RGBA8
            let px = pw * ph;
            let mut rgb = vec![0u8; px * 3];
            for i in 0..px {
                let s = i * 4;
                let d = i * 3;
                rgb[d] = raw[s]; // R
                rgb[d + 1] = raw[s + 1]; // G
                rgb[d + 2] = raw[s + 2]; // B
            }
            Ok(rgb)
        }
    }

    pub fn list_monitors() -> Result<Vec<MonitorInfo>> {
        let monitors = xcap::Monitor::all()
            .map_err(|e| anyhow!("xcap monitors: {e}"))?;
        Ok(monitors
            .iter()
            .enumerate()
            .map(|(i, m)| MonitorInfo {
                index: i,
                x: m.x() as i16,
                y: m.y() as i16,
                width: m.width() as u16,
                height: m.height() as u16,
                primary: m.is_primary(),
            })
            .collect())
    }
}

// ---- stub não-linux para list_monitors (backends Windows/macOS a definir) ----

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
pub fn list_monitors() -> Result<Vec<MonitorInfo>> {
    Err(anyhow!("screen capture not yet implemented on this platform"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_pattern_dimensions_are_even() {
        let s = TestPatternSource::new(101, 77);
        let (w, h) = s.dimensions();
        assert_eq!(w % 2, 0);
        assert_eq!(h % 2, 0);
    }

    #[test]
    fn test_pattern_frame_size() {
        let mut s = TestPatternSource::new(64, 48);
        let f = s.grab_rgb().unwrap();
        assert_eq!(f.len(), 64 * 48 * 3);
    }

    #[test]
    fn test_pattern_animates() {
        let mut s = TestPatternSource::new(16, 16);
        let a = s.grab_rgb().unwrap();
        let b = s.grab_rgb().unwrap();
        assert_ne!(a, b, "frames should differ over time");
    }
}
