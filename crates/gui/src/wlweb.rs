//! The web page's picture, shown on a Wayland subsurface of the launcher's window.
//!
//! The helper draws the page into dmabuf buffers on the graphics card (see `bnet-client-web`) and sends them here.
//! Each goes to the compositor as it is, without a copy, on a subsurface placed over the page area; the compositor
//! composes and scrolls it like any other window. The launcher's own window keeps the mouse and keyboard (the
//! subsurface takes no input), so those are sent to the helper as commands.
use anyhow::{Context, Result, bail};
use bnet_client_webproto::{self as proto, BufferInfo, DmabufSupport, ToHelper};
use std::collections::{HashMap, HashSet};
use std::os::fd::{AsFd, OwnedFd};
use std::sync::{Arc, Mutex};
use wayland_backend::client::{Backend, ObjectId};
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{wl_buffer::WlBuffer, wl_callback::WlCallback, wl_compositor::WlCompositor, wl_region::WlRegion, wl_registry::WlRegistry, wl_subcompositor::WlSubcompositor, wl_subsurface::WlSubsurface, wl_surface::WlSurface};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, delegate_noop};
use wayland_protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_buffer_params_v1::{self, Flags, ZwpLinuxBufferParamsV1},
    zwp_linux_dmabuf_feedback_v1::{self, ZwpLinuxDmabufFeedbackV1},
    zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
};
use wayland_protocols::wp::viewporter::client::{wp_viewport::WpViewport, wp_viewporter::WpViewporter};

/// The buffer formats worth offering: the page is opaque, and these are what the browser draws in.
const FORMATS: [u32; 4] = [fourcc(b"XR24"), fourcc(b"AR24"), fourcc(b"XB24"), fourcc(b"AB24")];

const fn fourcc(s: &[u8; 4]) -> u32 {
    u32::from_le_bytes(*s)
}

/// The window's Wayland connection and surface, from a winit window.
pub(crate) fn handles_of(w: &slint::winit_030::winit::window::Window) -> Option<(usize, usize)> {
    use slint::winit_030::winit::raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
    let (RawDisplayHandle::Wayland(d), RawWindowHandle::Wayland(s)) = (w.display_handle().ok()?.as_raw(), w.window_handle().ok()?.as_raw()) else { return None };
    Some((d.display.as_ptr() as usize, s.surface.as_ptr() as usize))
}

/// Where the page goes, in the window's logical pixels.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) struct Place {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

#[derive(Default)]
struct Buf {
    wl: Option<WlBuffer>,
    /// The compositor reported the buffer as unusable.
    failed: bool,
    /// The compositor may be reading it.
    busy: bool,
    /// It is the helper's newest picture, which the launcher keeps showing.
    held: bool,
}

#[derive(Default)]
struct Core {
    sock: Option<Arc<OwnedFd>>,
    parent: usize,
    sub: Option<WlSubsurface>,
    place: Place,
    visible: bool,
    bufs: HashMap<u32, Buf>,
    by_proxy: HashMap<ObjectId, u32>,
    /// The newest picture the helper has sent.
    held: Option<u32>,
    /// What the subsurface has attached, and the placement it was committed with.
    shown: Option<(u32, Place)>,
    /// Where the subsurface was last told to be (it takes effect with the window's next frame).
    pos_sent: Option<(i32, i32)>,
    /// Pictures whose frame callback the helper waits for.
    awaiting: HashSet<u32>,
    /// With `BNET_CLIENT_WEB_STATS` set: when the current second began and how many pictures arrived in it.
    stats: Option<(std::time::Instant, u32)>,
}

struct Shared {
    qh: QueueHandle<State>,
    conn: Connection,
    subcompositor: WlSubcompositor,
    dmabuf: ZwpLinuxDmabufV1,
    child: WlSurface,
    viewport: WpViewport,
    core: Mutex<Core>,
    /// Makes the window draw a frame: a subsurface's position only takes effect when its parent commits.
    redraw: Box<dyn Fn() + Send + Sync>,
}

pub(crate) struct Presenter {
    shared: Arc<Shared>,
    stop: OwnedFd,
}

/// The formats (with modifiers) of one tranche, and the device it is meant for.
type Tranche = (Option<u64>, Vec<(u32, u64)>);

#[derive(Default)]
struct Feedback {
    table: Vec<(u32, u64)>,
    main: Option<u64>,
    target: Option<u64>,
    tranches: Vec<Tranche>,
    done: bool,
}

struct State {
    shared: Arc<Shared>,
    feedback: Feedback,
}

impl Shared {
    fn send(core: &Core, msg: &ToHelper) {
        if let Some(s) = &core.sock {
            // A helper that is gone is noticed by the reader of the same socket.
            let _ = proto::send(s.as_fd(), &msg.encode(), &[]);
        }
    }

    fn flush(&self) {
        let _ = self.conn.flush();
    }

    /// Brings the subsurface in line with what is held and where the page goes.
    fn refresh(&self, core: &mut Core, new_frame: bool) {
        let Some(sub) = core.sub.clone() else { return };
        let place = core.place;
        // Where the page goes is told as soon as it is known, not with its first picture: with nothing else making the
        // window draw, the page would sit at the corner until something did.
        if core.visible && place.w > 0 && place.h > 0 && core.pos_sent != Some((place.x, place.y)) {
            sub.set_position(place.x, place.y);
            self.viewport.set_destination(place.w as i32, place.h as i32);
            core.pos_sent = Some((place.x, place.y));
            self.flush();
            (self.redraw)();
        }
        if !core.visible || core.place.w == 0 || core.place.h == 0 {
            if core.shown.take().is_some() {
                self.child.attach(None, 0, 0);
                self.child.commit();
            }
            // Nothing is shown, so no callback is coming.
            self.ack_all(core);
            if let Some(id) = core.held.filter(|_| new_frame) {
                Self::send(core, &ToHelper::Presented(id));
            }
            self.flush();
            return;
        }
        let Some(id) = core.held else { return };
        let Some(buf) = core.bufs.get_mut(&id) else { return };
        let Some(wl) = buf.wl.clone() else { return };
        match core.shown {
            Some((shown, was)) if shown == id && !new_frame => {
                if was == place {
                    return;
                }
                self.viewport.set_destination(place.w as i32, place.h as i32);
            }
            _ => {
                self.viewport.set_destination(place.w as i32, place.h as i32);
                self.child.attach(Some(&wl), 0, 0);
                self.child.damage_buffer(0, 0, i32::MAX, i32::MAX);
                buf.busy = true;
                if new_frame {
                    self.child.frame(&self.qh, id);
                    core.awaiting.insert(id);
                }
            }
        }
        self.child.commit();
        core.shown = Some((id, place));
        self.flush();
    }

    /// Tells the helper that every picture it is waiting for has been shown, as none will be.
    fn ack_all(&self, core: &mut Core) {
        for id in core.awaiting.drain().collect::<Vec<_>>() {
            Self::send(core, &ToHelper::Presented(id));
        }
    }

    /// The helper has nothing more to do with `id` once the launcher no longer holds it and the compositor is done with it.
    fn release_if_free(core: &mut Core, id: u32) {
        if core.bufs.get(&id).is_some_and(|b| !b.held && !b.busy) {
            Self::send(core, &ToHelper::Released(id));
        }
    }
}

impl Presenter {
    /// Connects to the window's compositor (`display` and `parent` come from [`handles_of`]) and finds out what it can show.
    pub(crate) fn new(display: usize, parent: usize, redraw: Box<dyn Fn() + Send + Sync>) -> Result<(Arc<Self>, DmabufSupport)> {
        // SAFETY: the pointers belong to the live window the caller took them from; the display outlives this connection.
        let backend = unsafe { Backend::from_foreign_display(display as *mut _) };
        let conn = Connection::from_backend(backend);
        let (globals, mut queue) = registry_queue_init::<State>(&conn).context("reading the compositor's interfaces")?;
        let qh = queue.handle();
        let compositor: WlCompositor = globals.bind(&qh, 4..=6, ()).context("the compositor has no wl_compositor")?;
        let subcompositor: WlSubcompositor = globals.bind(&qh, 1..=1, ()).context("the compositor has no wl_subcompositor")?;
        let viewporter: WpViewporter = globals.bind(&qh, 1..=1, ()).context("the compositor has no wp_viewporter")?;
        let dmabuf: ZwpLinuxDmabufV1 = globals.bind(&qh, 4..=5, ()).context("the compositor has no linux-dmabuf version 4")?;
        let child = compositor.create_surface(&qh, ());
        let viewport = viewporter.get_viewport(&child, &qh, ());
        // The window below takes the mouse and keyboard; the page is only shown.
        let region = compositor.create_region(&qh, ());
        child.set_input_region(Some(&region));
        region.destroy();
        let shared = Arc::new(Shared { qh: qh.clone(), conn: conn.clone(), subcompositor, dmabuf: dmabuf.clone(), child, viewport, core: Mutex::new(Core::default()), redraw });
        let mut state = State { shared: shared.clone(), feedback: Feedback::default() };
        let _feedback = dmabuf.get_default_feedback(&qh, ());
        while !state.feedback.done {
            queue.blocking_dispatch(&mut state).context("asking the compositor for its graphics card")?;
        }
        let support = support_of(&state.feedback)?;
        let stop = rustix::event::eventfd(0, rustix::event::EventfdFlags::CLOEXEC)?;
        let me = Arc::new(Self { shared, stop });
        me.set_parent(parent);
        let stop_fd = me.stop.try_clone()?;
        std::thread::Builder::new().name("wayland-web".into()).spawn(move || {
            let _ = serve(&conn, &mut queue, &mut state, stop_fd);
        })?;
        Ok((me, support))
    }

    /// Where answers for the helper go.
    pub(crate) fn set_socket(&self, sock: Arc<OwnedFd>) {
        self.shared.core.lock().expect("presenter lock").sock = Some(sock);
    }

    /// Puts the page on the window whose surface is `parent`, if it is not there yet (a window shown again is a new surface).
    pub(crate) fn set_parent(&self, parent: usize) {
        let s = &self.shared;
        let mut core = s.core.lock().expect("presenter lock");
        if core.parent == parent {
            return;
        }
        if let Some(sub) = core.sub.take() {
            sub.destroy();
        }
        core.parent = parent;
        core.shown = None;
        core.pos_sent = None;
        s.ack_all(&mut core);
        if parent != 0 {
            // SAFETY: `parent` is the live surface of the launcher's window, taken from it a moment ago.
            let id = unsafe { ObjectId::from_ptr(WlSurface::interface(), parent as *mut _) };
            if let Ok(surface) = id.map_err(|_| ()).and_then(|id| WlSurface::from_id(&s.conn, id).map_err(|_| ())) {
                let sub = s.subcompositor.get_subsurface(&s.child, &surface, &s.qh, ());
                // Pictures arrive on their own time, not with the window's.
                sub.set_desync();
                core.sub = Some(sub);
            }
        }
        s.refresh(&mut core, false);
    }

    /// Sets where the page goes and whether it shows. True when something changed, so the window should repaint (the
    /// position takes effect with the window's next frame).
    pub(crate) fn set(&self, place: Place, visible: bool) -> bool {
        let s = &self.shared;
        let mut core = s.core.lock().expect("presenter lock");
        if core.place == place && core.visible == visible {
            return false;
        }
        core.place = place;
        core.visible = visible;
        s.refresh(&mut core, false);
        true
    }

    /// A buffer the helper made. The descriptors, one per plane, come with it.
    pub(crate) fn add_buffer(&self, info: BufferInfo, fds: Vec<OwnedFd>) {
        let s = &self.shared;
        if fds.len() != info.planes.len() {
            return;
        }
        let params = s.dmabuf.create_params(&s.qh, info.id);
        let (hi, lo) = ((info.modifier >> 32) as u32, info.modifier as u32);
        for (i, (plane, fd)) in info.planes.iter().zip(&fds).enumerate() {
            params.add(fd.as_fd(), i as u32, plane.offset, plane.stride, hi, lo);
        }
        params.create(info.width as i32, info.height as i32, info.fourcc, Flags::empty());
        s.core.lock().expect("presenter lock").bufs.insert(info.id, Buf::default());
        s.flush();
    }

    /// The helper drew into `id`: show it.
    pub(crate) fn present(&self, id: u32) {
        let s = &self.shared;
        let mut core = s.core.lock().expect("presenter lock");
        if !core.bufs.contains_key(&id) {
            return;
        }
        if std::env::var_os("BNET_CLIENT_WEB_STATS").is_some() {
            let (since, n) = core.stats.get_or_insert((std::time::Instant::now(), 0));
            *n += 1;
            if since.elapsed().as_secs() >= 1 {
                eprintln!("web view: {n} pictures in {:?}", since.elapsed());
                core.stats = None;
            }
        }
        let old = core.held.replace(id);
        if let Some(b) = core.bufs.get_mut(&id) {
            b.held = true;
        }
        if let Some(old) = old.filter(|o| *o != id) {
            if let Some(b) = core.bufs.get_mut(&old) {
                b.held = false;
            }
            Shared::release_if_free(&mut core, old);
        }
        // A buffer the compositor is still making must wait for it; `created` shows it.
        if core.bufs.get(&id).is_some_and(|b| b.failed) {
            Shared::send(&core, &ToHelper::Presented(id));
        } else {
            s.refresh(&mut core, true);
        }
    }

    pub(crate) fn forget(&self, id: u32) {
        let s = &self.shared;
        let mut core = s.core.lock().expect("presenter lock");
        if core.held == Some(id) {
            core.held = None;
            core.shown = None;
            // Nothing stands behind the page any more; the next picture shows it again.
            if core.sub.is_some() {
                s.child.attach(None, 0, 0);
                s.child.commit();
                s.flush();
            }
        }
        if let Some(wl) = core.bufs.remove(&id).and_then(|b| b.wl) {
            core.by_proxy.remove(&wl.id());
            wl.destroy();
        }
        s.flush();
    }
}

impl Drop for Presenter {
    fn drop(&mut self) {
        let _ = rustix::io::write(&self.stop, &1u64.to_ne_bytes());
        let s = &self.shared;
        let mut core = s.core.lock().expect("presenter lock");
        if let Some(sub) = core.sub.take() {
            sub.destroy();
        }
        s.child.attach(None, 0, 0);
        s.child.commit();
        s.viewport.destroy();
        s.child.destroy();
        for (_, b) in core.bufs.drain() {
            if let Some(wl) = b.wl {
                wl.destroy();
            }
        }
        s.flush();
    }
}

/// Reads and handles the compositor's events until told to stop.
fn serve(conn: &Connection, queue: &mut wayland_client::EventQueue<State>, state: &mut State, stop: OwnedFd) -> Result<()> {
    use rustix::event::{PollFd, PollFlags, poll};
    loop {
        queue.dispatch_pending(state)?;
        let _ = conn.flush();
        let Some(guard) = queue.prepare_read() else { continue };
        let fd = guard.connection_fd();
        let mut fds = [PollFd::new(&fd, PollFlags::IN), PollFd::new(&stop, PollFlags::IN)];
        match poll(&mut fds, None) {
            Ok(_) | Err(rustix::io::Errno::INTR) => {}
            Err(e) => bail!("waiting for the compositor: {e}"),
        }
        if fds[1].revents().contains(PollFlags::IN) {
            return Ok(());
        }
        if fds[0].revents().is_empty() {
            continue;
        }
        guard.read()?;
    }
}

/// The card and formats the compositor prefers.
fn support_of(fb: &Feedback) -> Result<DmabufSupport> {
    let main = fb.main.context("the compositor did not name its graphics card")?;
    let node = render_node(main).context("no render node for the compositor's graphics card")?;
    let mut seen = HashSet::new();
    let mut formats = Vec::new();
    // Tranches for the card itself come first, best first; the rest only if there are none.
    let own: Vec<_> = fb.tranches.iter().filter(|(t, _)| *t == Some(main)).collect();
    let pool: Vec<_> = if own.is_empty() { fb.tranches.iter().collect() } else { own };
    for (_, list) in pool {
        for &(f, m) in list {
            if FORMATS.contains(&f) && seen.insert((f, m)) {
                formats.push((f, m));
            }
        }
    }
    if formats.is_empty() {
        bail!("the compositor takes none of the buffer formats the page is drawn in");
    }
    Ok(DmabufSupport { node, formats })
}

/// `/dev/dri/renderD128` for the device number a compositor reports, which may name the card's primary node.
fn render_node(dev: u64) -> Option<String> {
    let real = std::fs::canonicalize(format!("/sys/dev/char/{}:{}", rustix::fs::major(dev), rustix::fs::minor(dev))).ok()?;
    let name = real.file_name()?.to_str()?;
    if name.starts_with("renderD") {
        return Some(format!("/dev/dri/{name}"));
    }
    let drm = real.parent()?;
    std::fs::read_dir(drm).ok()?.flatten().filter_map(|e| e.file_name().into_string().ok()).filter(|n| n.starts_with("renderD")).min().map(|n| format!("/dev/dri/{n}"))
}

delegate_noop!(State: ignore WlCompositor);
delegate_noop!(State: ignore WlSubcompositor);
delegate_noop!(State: ignore WlSubsurface);
delegate_noop!(State: ignore WlSurface);
delegate_noop!(State: ignore WlRegion);
delegate_noop!(State: ignore WpViewporter);
delegate_noop!(State: ignore WpViewport);
delegate_noop!(State: ignore ZwpLinuxDmabufV1);

impl Dispatch<WlRegistry, GlobalListContents> for State {
    fn event(_: &mut Self, _: &WlRegistry, _: <WlRegistry as Proxy>::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<ZwpLinuxDmabufFeedbackV1, ()> for State {
    fn event(state: &mut Self, _: &ZwpLinuxDmabufFeedbackV1, event: zwp_linux_dmabuf_feedback_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        use zwp_linux_dmabuf_feedback_v1::Event as E;
        let dev = |d: Vec<u8>| <[u8; 8]>::try_from(d).ok().map(u64::from_ne_bytes);
        let fb = &mut state.feedback;
        match event {
            E::FormatTable { fd, size } => {
                use std::os::unix::fs::FileExt;
                let file = std::fs::File::from(fd);
                let mut raw = vec![0u8; size as usize];
                if file.read_exact_at(&mut raw, 0).is_ok() {
                    // 16 bytes each: format, padding, modifier.
                    fb.table = raw.as_chunks::<16>().0.iter().map(|c| (u32::from_le_bytes(c[0..4].try_into().expect("4 bytes")), u64::from_le_bytes(c[8..16].try_into().expect("8 bytes")))).collect();
                }
            }
            E::MainDevice { device } => fb.main = dev(device),
            E::TrancheTargetDevice { device } => fb.target = dev(device),
            E::TrancheFormats { indices } => {
                let list = indices.as_chunks::<2>().0.iter().filter_map(|c| fb.table.get(u16::from_ne_bytes([c[0], c[1]]) as usize).copied()).collect();
                fb.tranches.push((fb.target, list));
            }
            E::TrancheDone => fb.target = None,
            E::Done => fb.done = true,
            _ => {}
        }
    }
}

impl Dispatch<ZwpLinuxBufferParamsV1, u32> for State {
    fn event(state: &mut Self, params: &ZwpLinuxBufferParamsV1, event: zwp_linux_buffer_params_v1::Event, id: &u32, _: &Connection, _: &QueueHandle<Self>) {
        let s = &state.shared;
        let mut core = s.core.lock().expect("presenter lock");
        match event {
            zwp_linux_buffer_params_v1::Event::Created { buffer } => {
                core.by_proxy.insert(buffer.id(), *id);
                match core.bufs.get_mut(id) {
                    Some(b) => b.wl = Some(buffer),
                    // Forgotten while it was being made.
                    None => {
                        buffer.destroy();
                        core.by_proxy.retain(|_, v| v != id);
                    }
                }
                // The picture that was waiting for it goes up.
                if core.held == Some(*id) {
                    s.refresh(&mut core, true);
                }
            }
            zwp_linux_buffer_params_v1::Event::Failed => {
                if let Some(b) = core.bufs.get_mut(id) {
                    b.failed = true;
                }
                if core.held == Some(*id) {
                    Shared::send(&core, &ToHelper::Presented(*id));
                }
            }
            _ => {}
        }
        params.destroy();
    }

    wayland_client::event_created_child!(State, ZwpLinuxBufferParamsV1, [
        zwp_linux_buffer_params_v1::EVT_CREATED_OPCODE => (WlBuffer, ()),
    ]);
}

impl Dispatch<WlBuffer, ()> for State {
    fn event(state: &mut Self, buffer: &WlBuffer, event: <WlBuffer as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wayland_client::protocol::wl_buffer::Event::Release = event {
            let mut core = state.shared.core.lock().expect("presenter lock");
            if let Some(id) = core.by_proxy.get(&buffer.id()).copied() {
                if let Some(b) = core.bufs.get_mut(&id) {
                    b.busy = false;
                }
                Shared::release_if_free(&mut core, id);
            }
        }
    }
}

impl Dispatch<WlCallback, u32> for State {
    fn event(state: &mut Self, _: &WlCallback, event: <WlCallback as Proxy>::Event, id: &u32, _: &Connection, _: &QueueHandle<Self>) {
        if let wayland_client::protocol::wl_callback::Event::Done { .. } = event {
            let mut core = state.shared.core.lock().expect("presenter lock");
            // Every frame is acknowledged once, also one a newer picture has overtaken: the helper counts them.
            if core.awaiting.remove(id) {
                Shared::send(&core, &ToHelper::Presented(*id));
            }
        }
    }
}

