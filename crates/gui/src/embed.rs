//! The web page's own window, moved inside the launcher's window (X11 only; Wayland has no such thing).
//!
//! The helper draws the page in a window of its own, so the graphics card composites and scrolls it like in any
//! browser. The launcher only adopts that window as a child of its own and keeps it where the page area is.
use anyhow::{Context, Result};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{ConfigureWindowAux, ConnectionExt};
use x11rb::rust_connection::RustConnection;

pub(crate) struct Embedded {
    conn: RustConnection,
    child: u32,
    rect: (i32, i32, u32, u32),
    visible: bool,
    applied: Option<(i32, i32, u32, u32)>,
}

/// Where a hidden page window waits: far outside its parent, which clips it. (The page's toolkit maps the window
/// itself and does not take kindly to being unmapped from outside.)
const AWAY: i32 = -30_000;

impl Embedded {
    /// Makes `child` (the helper's window) a child of `parent` (the launcher's); the helper shows it itself afterwards.
    pub(crate) fn attach(parent: u32, child: u32) -> Result<Self> {
        let (conn, _) = x11rb::connect(None).context("no X11 connection")?;
        conn.reparent_window(child, parent, AWAY as i16, AWAY as i16)?.check().context("could not move the page window into the launcher")?;
        conn.flush()?;
        Ok(Self { conn, child, rect: (0, 0, 1, 1), visible: false, applied: None })
    }

    /// Sets the page area (x, y, width, height in the parent's pixels) and whether the page shows in it.
    pub(crate) fn set(&mut self, rect: (i32, i32, u32, u32), visible: bool) -> Result<()> {
        self.rect = rect;
        self.visible = visible;
        let at = if visible { rect } else { (AWAY, AWAY, rect.2, rect.3) };
        if self.applied == Some(at) {
            return Ok(());
        }
        self.applied = Some(at);
        self.conn.configure_window(self.child, &ConfigureWindowAux::new().x(at.0).y(at.1).width(at.2.max(1)).height(at.3.max(1)))?;
        self.conn.flush()?;
        Ok(())
    }

    pub(crate) fn visible(&self) -> bool {
        self.visible
    }
}

/// Makes the window's exposed-but-not-yet-drawn parts show the app's colour instead of black while it is being resized.
pub(crate) fn set_background(window: u32, rgb: u32) -> Result<()> {
    use x11rb::protocol::xproto::ChangeWindowAttributesAux;
    let (conn, _) = x11rb::connect(None).context("no X11 connection")?;
    conn.change_window_attributes(window, &ChangeWindowAttributesAux::new().background_pixel(rgb))?;
    conn.clear_area(true, window, 0, 0, 0, 0)?;
    conn.flush()?;
    Ok(())
}

/// The X window of a winit window, when it is one.
pub(crate) fn x11_window_of(w: &slint::winit_030::winit::window::Window) -> Option<u32> {
    use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match w.window_handle().ok()?.as_raw() {
        RawWindowHandle::Xlib(h) => u32::try_from(h.window).ok(),
        RawWindowHandle::Xcb(h) => Some(h.window.get()),
        _ => None,
    }
}
