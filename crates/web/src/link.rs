//! The helper's side of the wire to the launcher (see `bnet-client-webproto`): buffers go out, acknowledgements come in.
use bnet_client_webproto::{self as proto, BufferInfo, Plane, ToHelper, ToLauncher};
use glib::prelude::*;
use std::cell::RefCell;
use std::collections::HashMap;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use wpe_platform::{Buffer, BufferDMABuf, BufferExt, View, ViewExt};

const ID_KEY: &str = "bnet-buffer-id";

struct Link {
    sock: OwnedFd,
    next: u32,
    /// Buffers the launcher is showing or holding; WPE wants to hear when each has been shown and when it is free.
    inflight: HashMap<u32, Buffer>,
    /// Tells the launcher to forget a buffer once WPE frees it.
    notes: HashMap<u32, glib::object::WeakRefNotify<Buffer>>,
}

thread_local! {
    static LINK: RefCell<Option<Link>> = const { RefCell::new(None) };
}

pub fn init(sock: OwnedFd) {
    LINK.with(|l| *l.borrow_mut() = Some(Link { sock, next: 1, inflight: HashMap::new(), notes: HashMap::new() }));
}

fn with<R>(f: impl FnOnce(&mut Link) -> R) -> Option<R> {
    LINK.with(|l| l.borrow_mut().as_mut().map(f))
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
