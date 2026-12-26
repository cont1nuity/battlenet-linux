//! The helper's side of the wire to the launcher (see `bnet-client-webproto`): buffers go out, acknowledgements come in.
use bnet_client_webproto::{self as proto, BufferInfo, Plane, ToHelper, ToLauncher};
use glib::prelude::*;
use std::cell::RefCell;
use std::collections::HashMap;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use wpe_platform::{Buffer, BufferDMABuf, BufferExt, BufferSHM, View, ViewExt};

const ID_KEY: &str = "bnet-buffer-id";

struct Link {
    sock: OwnedFd,
    next: u32,
    /// Buffers the launcher is showing or holding; WPE wants to hear when each has been shown and when it is free.
    inflight: HashMap<u32, Buffer>,
    /// Tells the launcher to forget a buffer once WPE frees it.
    notes: HashMap<u32, glib::object::WeakRefNotify<Buffer>>,
    /// In memory mode, the memory file each buffer's pixels are copied into for the launcher to read.
    files: HashMap<u32, OwnedFd>,
    /// The way pictures are read back from the card, once it is open.
    reader: Option<crate::readback::Reader>,
    reader_failed: bool,
}

/// Pages go over as plain memory: for a launcher that cannot show dmabufs (X11). WPE draws into dmabufs even then, so the
/// pixels are read back from whatever it made.
static MEMORY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The render node pages are drawn on in memory mode (the card they are read back from).
static MEMORY_NODE: std::sync::OnceLock<String> = std::sync::OnceLock::new();

pub fn set_memory(on: bool, node: Option<&str>) {
    MEMORY.store(on, std::sync::atomic::Ordering::Relaxed);
    if let Some(node) = node {
        let _ = MEMORY_NODE.set(node.to_string());
    }
}

thread_local! {
    static LINK: RefCell<Option<Link>> = const { RefCell::new(None) };
}

pub fn init(sock: OwnedFd) {
    LINK.with(|l| *l.borrow_mut() = Some(Link { sock, next: 1, inflight: HashMap::new(), notes: HashMap::new(), files: HashMap::new(), reader: None, reader_failed: false }));
}

/// None when there is no link, also while the helper exits: the buffers freed then still want to tell the launcher.
fn with<R>(f: impl FnOnce(&mut Link) -> R) -> Option<R> {
    LINK.try_with(|l| l.borrow_mut().as_mut().map(f)).ok().flatten()
}

fn write(link: &Link, msg: &ToLauncher, fds: &[BorrowedFd<'_>]) {
    // A launcher that is gone ends the read side too, and that quits the helper.
    let _ = proto::send(link.sock.as_fd(), &msg.encode(), fds);
}

/// Something for the launcher to show or react to.
pub fn event(kind: &str, text: &str) {
    with(|l| write(l, &ToLauncher::Event { kind: kind.to_string(), text: text.to_string() }, &[]));
}

/// WPE has drawn `buffer`: give it to the launcher.
pub fn present(view: &View, buffer: Buffer) {
    if MEMORY.load(std::sync::atomic::Ordering::Relaxed) {
        present_memory(view, buffer);
        return;
    }
    let Ok(dmabuf) = buffer.clone().downcast::<BufferDMABuf>() else {
        // Memory buffers mean the graphics card is out of reach; there is nothing to show them with.
        event("log", "WPE drew into a memory buffer, not a dmabuf");
        view.buffer_rendered(&buffer);
        view.buffer_released(&buffer);
        return;
    };
    with(|l| {
        // SAFETY: the key is only ever set here, with a u32.
        let known = unsafe { buffer.data::<u32>(ID_KEY).map(|p| *p.as_ref()) };
        let id = known.unwrap_or_else(|| announce(l, &buffer, &dmabuf));
        l.inflight.insert(id, buffer);
        write(l, &ToLauncher::Present(id), &[]);
    });
}

/// WPE drew `buffer`: get its pixels, copy them into the buffer's memory file, which the launcher has mapped, and say so.
fn present_memory(view: &View, buffer: Buffer) {
    let (w, h) = (buffer.width() as u32, buffer.height() as u32);
    // The pixels, the length of a row, and how they are laid out (a DRM fourcc).
    let pixels: Option<(Vec<u8>, u32, u32)> = match buffer.clone().downcast::<BufferSHM>() {
        Ok(shm) => shm.data().map(|d| (d.to_vec(), shm.stride(), AR24)),
        Err(_) => match buffer.clone().downcast::<BufferDMABuf>() {
            Ok(dma) => with(|l| read_back(l, &dma, w, h)).flatten(),
            Err(_) => None,
        },
    };
    let Some((data, stride, fourcc)) = pixels else {
        view.buffer_rendered(&buffer);
        view.buffer_released(&buffer);
        return;
    };
    with(|l| {
        // SAFETY: the key is only ever set here, with a u32.
        let known = unsafe { buffer.data::<u32>(ID_KEY).map(|p| *p.as_ref()) };
        let id = match known {
            Some(id) => id,
            None => {
                let id = l.next;
                l.next += 1;
                // SAFETY: see above.
                unsafe { buffer.set_data(ID_KEY, id) };
                let Ok(file) = rustix::fs::memfd_create("bnet-page", rustix::fs::MemfdFlags::CLOEXEC) else { return };
                if rustix::fs::ftruncate(&file, u64::from(stride) * u64::from(h)).is_err() {
                    return;
                }
                let info = BufferInfo { id, width: w, height: h, fourcc, modifier: proto::SHM_MODIFIER, planes: vec![Plane { offset: 0, stride }] };
                write(l, &ToLauncher::Buffer(info), &[file.as_fd()]);
                l.files.insert(id, file);
                let note = buffer.add_weak_ref_notify_local(move || {
                    with(|l| {
                        l.notes.remove(&id);
                        l.files.remove(&id);
                        write(l, &ToLauncher::Forget(id), &[]);
                    });
                });
                l.notes.insert(id, note);
                id
            }
        };
        if let Some(file) = l.files.get(&id) {
            let _ = rustix::io::pwrite(file, &data, 0);
        }
        l.inflight.insert(id, buffer);
        write(l, &ToLauncher::Present(id), &[]);
    });
}

/// A dmabuf's picture, read back through the graphics library: RGBA, rows packed.
fn read_back(l: &mut Link, dma: &BufferDMABuf, w: u32, h: u32) -> Option<(Vec<u8>, u32, u32)> {
    if l.reader.is_none() && !l.reader_failed {
        let node = MEMORY_NODE.get()?;
        match crate::readback::Reader::new(node) {
            Ok(r) => l.reader = Some(r),
            Err(e) => {
                l.reader_failed = true;
                write(l, &ToLauncher::Event { kind: "log".into(), text: format!("cannot read pages back from the graphics card: {e}") }, &[]);
            }
        }
    }
    let n = dma.n_planes();
    let planes: Vec<crate::readback::Plane> = (0..n).map(|p| crate::readback::Plane { fd: dma.fd(p), offset: dma.offset(p), stride: dma.stride(p) }).collect();
    match l.reader.as_mut()?.read(w, h, dma.format(), dma.modifier(), &planes) {
        Ok(pixels) => Some((pixels, w * 4, AB24)),
        Err(e) => {
            write(l, &ToLauncher::Event { kind: "log".into(), text: format!("could not read the page back: {e}") }, &[]);
            None
        }
    }
}

/// `AR24` as a DRM fourcc: 32 bits, blue first in memory; `AB24`: red first.
const AR24: u32 = u32::from_le_bytes(*b"AR24");
const AB24: u32 = u32::from_le_bytes(*b"AB24");

fn announce(l: &mut Link, buffer: &Buffer, dmabuf: &BufferDMABuf) -> u32 {
    let id = l.next;
    l.next += 1;
    // SAFETY: see `present`.
    unsafe { buffer.set_data(ID_KEY, id) };
    let n = dmabuf.n_planes();
    let planes: Vec<Plane> = (0..n).map(|p| Plane { offset: dmabuf.offset(p), stride: dmabuf.stride(p) }).collect();
    // SAFETY: the descriptors belong to the buffer, which outlives this call.
    let fds: Vec<BorrowedFd<'_>> = (0..n).map(|p| unsafe { BorrowedFd::borrow_raw(dmabuf.fd(p)) }).collect();
    let info = BufferInfo { id, width: buffer.width() as u32, height: buffer.height() as u32, fourcc: dmabuf.format(), modifier: dmabuf.modifier(), planes };
    write(l, &ToLauncher::Buffer(info), &fds);
    let note = buffer.add_weak_ref_notify_local(move || {
        with(|l| {
            l.notes.remove(&id);
            write(l, &ToLauncher::Forget(id), &[]);
        });
    });
    l.notes.insert(id, note);
    id
}

/// The launcher's answers about buffers.
pub fn acknowledge(view: &View, msg: &ToHelper) {
    match msg {
        ToHelper::Presented(id) => {
            if let Some(b) = with(|l| l.inflight.get(id).cloned()).flatten() {
                view.buffer_rendered(&b);
            }
        }
        ToHelper::Released(id) => {
            if let Some(b) = with(|l| l.inflight.remove(id)).flatten() {
                view.buffer_released(&b);
            }
        }
        ToHelper::Command(_) => {}
    }
}
