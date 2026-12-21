//! The web page's picture where there is no Wayland subsurface to put it on (an X11 session).
//!
//! The helper draws the page and copies each picture (read back from the graphics card, or drawn in memory when there
//! is none) into a memory file this side has mapped. Each picture is turned into an image for the window to draw, and the helper is told at once that it may
//! draw the next. A copy or two per picture is the price of not needing the graphics card's help; the mouse and
//! keyboard go to the helper as commands, as they do everywhere.
use bnet_client_webproto::{self as proto, BufferInfo, SHM_MODIFIER, ToHelper};
use slint::{Rgba8Pixel, SharedPixelBuffer};
use std::collections::HashMap;
use std::os::fd::{AsFd, OwnedFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// A memory file mapped for reading.
struct Mapped {
    ptr: *mut std::ffi::c_void,
    len: usize,
    width: u32,
    height: u32,
    stride: u32,
    /// Blue comes first in each pixel (`AR24`/`XR24`); otherwise red does (`AB24`/`XB24`).
    bgr: bool,
}

// SAFETY: the mapping is only read, under the presenter's lock, and unmapped when dropped.
unsafe impl Send for Mapped {}

impl Mapped {
    fn new(info: &BufferInfo, fd: &OwnedFd) -> Option<Self> {
        let plane = info.planes.first()?;
        // 32 bits a pixel, and a row at least as long as the pixels in it.
        if info.modifier != SHM_MODIFIER || plane.stride < info.width.checked_mul(4)? || info.width == 0 || info.height == 0 {
            return None;
        }
        let (ar, xr, ab, xb) = (u32::from_le_bytes(*b"AR24"), u32::from_le_bytes(*b"XR24"), u32::from_le_bytes(*b"AB24"), u32::from_le_bytes(*b"XB24"));
        if ![ar, xr, ab, xb].contains(&info.fourcc) {
            return None;
        }
        let len = (plane.offset as usize).checked_add((plane.stride as usize).checked_mul(info.height as usize)?)?;
        // SAFETY: a read-only shared mapping of a descriptor we own; the length is the buffer's own.
        let ptr = unsafe { rustix::mm::mmap(std::ptr::null_mut(), len, rustix::mm::ProtFlags::READ, rustix::mm::MapFlags::SHARED, fd, 0) }.ok()?;
        Some(Self { ptr, len, width: info.width, height: info.height, stride: plane.stride, bgr: info.fourcc == ar || info.fourcc == xr })
    }

    /// The picture as RGBA, opaque: the page has no see-through parts and the window below is dark.
    fn to_image(&self) -> SharedPixelBuffer<Rgba8Pixel> {
        let mut out = SharedPixelBuffer::<Rgba8Pixel>::new(self.width, self.height);
        // SAFETY: `new` checked that `len` covers `height` rows of `stride` bytes, and the mapping lives as long as `self`.
        let src = unsafe { std::slice::from_raw_parts(self.ptr as *const u8, self.len) };
        let dst = out.make_mut_slice();
        for (y, row) in dst.chunks_exact_mut(self.width as usize).enumerate() {
            let line = &src[y * self.stride as usize..][..self.width as usize * 4];
            for (px, b) in row.iter_mut().zip(line.as_chunks::<4>().0) {
                *px = if self.bgr { Rgba8Pixel { r: b[2], g: b[1], b: b[0], a: 255 } } else { Rgba8Pixel { r: b[0], g: b[1], b: b[2], a: 255 } };
            }
        }
        out
    }
}

impl Drop for Mapped {
    fn drop(&mut self) {
        // SAFETY: the mapping made in `new`, not used after this.
        unsafe {
            let _ = rustix::mm::munmap(self.ptr, self.len);
        }
    }
}

pub(crate) struct PixelPresenter {
    sock: Mutex<Option<Arc<OwnedFd>>>,
    bufs: Mutex<HashMap<u32, Mapped>>,
    /// The newest picture, taken by the window when it next runs.
    latest: Mutex<Option<SharedPixelBuffer<Rgba8Pixel>>>,
    /// The window has been asked to take `latest`.
    posted: AtomicBool,
    /// Asks the window's thread to take the newest picture.
    wake: Box<dyn Fn() + Send + Sync>,
}

impl PixelPresenter {
    pub(crate) fn new(wake: Box<dyn Fn() + Send + Sync>) -> Arc<Self> {
        Arc::new(Self { sock: Mutex::new(None), bufs: Mutex::new(HashMap::new()), latest: Mutex::new(None), posted: AtomicBool::new(false), wake })
    }

    pub(crate) fn set_socket(&self, sock: Arc<OwnedFd>) {
        *self.sock.lock().expect("presenter lock") = Some(sock);
    }

    fn send(&self, msg: &ToHelper) {
        if let Some(s) = self.sock.lock().expect("presenter lock").as_ref() {
            let _ = proto::send(s.as_fd(), &msg.encode(), &[]);
        }
    }

    pub(crate) fn add_buffer(&self, info: BufferInfo, fds: Vec<OwnedFd>) {
        let Some(m) = fds.first().and_then(|fd| Mapped::new(&info, fd)) else { return };
        self.bufs.lock().expect("presenter lock").insert(info.id, m);
    }

    pub(crate) fn present(&self, id: u32) {
        let image = self.bufs.lock().expect("presenter lock").get(&id).map(Mapped::to_image);
        if let Some(image) = image {
            *self.latest.lock().expect("presenter lock") = Some(image);
            // One request for the window at a time: pictures that arrive before it runs replace each other.
            if !self.posted.swap(true, Ordering::AcqRel) {
                (self.wake)();
            }
        }
        // The picture is copied: the helper may draw the next into the same buffer.
        self.send(&ToHelper::Presented(id));
        self.send(&ToHelper::Released(id));
    }

    pub(crate) fn forget(&self, id: u32) {
        self.bufs.lock().expect("presenter lock").remove(&id);
    }

    /// The newest picture, if there is one the window has not taken; called on the window's thread after `wake`.
    pub(crate) fn take(&self) -> Option<SharedPixelBuffer<Rgba8Pixel>> {
        self.posted.store(false, Ordering::Release);
        self.latest.lock().expect("presenter lock").take()
    }
}
