// SPDX-License-Identifier: MIT
//
// WX11: a Wayland compositor whose only backend is the XPrism server.
// Each xdg_toplevel becomes a real X window that any X11 window manager
// manages; its buffers are drawn into that window.
//
// Buffers are copied in with PutImage. Input comes from the X window's
// core events: the X server has already decided which client gets it, so
// WX11 only forwards to the toplevel of the window the event arrived on.
// Its keymap is the X server's keyboard layout (_XKB_RULES_NAMES).
//
// Each Wayland client gets an X connection of its own, which creates and
// draws its windows: XPrism sees every Wayland application as a client of
// its own (permissions, prompts, audit), not all of them as WX11.
// Clients that come through a wp_security_context_v1 listener (a sandbox
// such as Flatpak) connect to --sandbox-display instead, for example an
// XPrism namespace socket made with xns-listen. WX11's own connection
// bridges the clipboard.

mod ctext;
mod frame;
mod guard;
mod idle;
mod im;
mod lock;
mod scale;
mod touch;
mod x;
mod xim;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::net::Shutdown;
use std::os::fd::AsFd as _;
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::backend::allocator::{Buffer as _, Format, Fourcc, Modifier};
use smithay::backend::input::{Axis, AxisSource, ButtonState, KeyState};
use smithay::delegate_data_device;
use smithay::delegate_dmabuf;
use smithay::delegate_output;
use smithay::delegate_primary_selection;
use smithay::delegate_xdg_shell;
use smithay::input::keyboard::{FilterResult, KeyboardHandle, XkbConfig};
use smithay::input::pointer::{
    AxisFrame, ButtonEvent, GrabStartData as PointerGrabStartData, MotionEvent, PointerHandle,
};
use smithay::input::pointer::{CursorImageStatus, CursorImageSurfaceData};
use smithay::input::touch::TouchHandle;
use smithay::input::{Seat, SeatHandler, SeatState};
use smithay::output::{Mode as OutputMode, Output, PhysicalProperties, Scale, Subpixel};
use smithay::reexports::calloop::generic::Generic;
use smithay::reexports::calloop::{
    EventLoop, Interest, LoopHandle, Mode, PostAction, RegistrationToken,
};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::reexports::wayland_server::backend::{ClientData, ClientId, DisconnectReason};
use smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer;
use smithay::reexports::wayland_server::protocol::wl_callback::WlCallback;
use smithay::reexports::wayland_server::protocol::wl_data_device_manager::DndAction;
use smithay::reexports::wayland_server::protocol::wl_data_source::WlDataSource;
use smithay::reexports::wayland_server::protocol::wl_output::WlOutput;
use smithay::reexports::wayland_server::protocol::wl_seat::WlSeat;
use smithay::reexports::wayland_server::protocol::wl_shm;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, Display, DisplayHandle, Resource};
use smithay::utils::{Logical, Rectangle, Serial, SERIAL_COUNTER};
use smithay::wayland::buffer::BufferHandler;
use smithay::wayland::compositor::{
    get_parent, with_states, with_surface_tree_upward, BufferAssignment, CompositorClientState,
    CompositorHandler, CompositorState, SubsurfaceCachedState, SurfaceAttributes, TraversalAction,
};
use smithay::wayland::dmabuf::{
    get_dmabuf, DmabufGlobal, DmabufHandler, DmabufState, ImportNotifier,
};
use smithay::wayland::fractional_scale::FractionalScaleManagerState;
use smithay::wayland::idle_inhibit::IdleInhibitManagerState;
use smithay::wayland::output::{OutputHandler, OutputManagerState};
use smithay::wayland::pointer_constraints::PointerConstraintsState;
use smithay::wayland::relative_pointer::RelativePointerManagerState;
use smithay::wayland::selection::data_device::{
    clear_data_device_selection, request_data_device_client_selection, set_data_device_focus,
    set_data_device_selection, start_dnd, with_source_metadata, ClientDndGrabHandler,
    DataDeviceHandler, DataDeviceState, ServerDndGrabHandler, SourceMetadata,
};
use smithay::wayland::selection::primary_selection::{
    clear_primary_selection, request_primary_client_selection, set_primary_focus,
    set_primary_selection, PrimarySelectionHandler, PrimarySelectionState,
};
use smithay::wayland::selection::{SelectionHandler, SelectionSource, SelectionTarget};
use smithay::reexports::wayland_protocols_misc::server_decoration::server::org_kde_kwin_server_decoration_manager::Mode as KdeDecorationMode;
use smithay::wayland::shell::kde::decoration::KdeDecorationState;
use smithay::wayland::shell::xdg::decoration::XdgDecorationState;
use smithay::wayland::shell::xdg::{
    PopupSurface, PositionerState, ToplevelSurface, XdgPopupSurfaceData, XdgShellHandler,
    XdgShellState, XdgToplevelSurfaceData,
};
use smithay::wayland::shm::{with_buffer_contents, ShmHandler, ShmState};
use smithay::reexports::wayland_server::BindError;
use smithay::wayland::socket::ListeningSocketSource;
use smithay::wayland::viewporter::ViewporterState;
use std::collections::VecDeque;
use std::os::fd::OwnedFd;
use x::Sel;

use frame::{Look, Part, Place, Takes};
use scale::View;
use smithay::delegate_security_context;
use smithay::reexports::wayland_protocols::wp::text_input::zv3::server::zwp_text_input_manager_v3::ZwpTextInputManagerV3;
use smithay::wayland::security_context::{
    SecurityContext, SecurityContextHandler, SecurityContextListenerSource, SecurityContextState,
};
use std::rc::Rc;
use x::XSide;

type Id = smithay::reexports::wayland_server::backend::ObjectId;

/// a sandboxed application: the sandbox engine and the app id
type AppKey = (String, String);

/// what a Wayland client copied
struct Held {
    mimes: Vec<String>,
    /// the connection that owns the X selection for it
    conn: Rc<XSide>,
    /// the sandbox the client is in, if any
    app: Option<AppKey>,
    /// WX11's own copy of the data, by MIME type, once another sandbox
    /// (or none) got the focus: pastes then go through WX11, which asks
    /// X who may have them. None: the client still serves them itself.
    copy: Option<HashMap<String, Rc<RefCell<Slot>>>>,
}

type Waiter = Box<dyn FnOnce(&mut State, Option<&[u8]>)>;

/// one type of a Held copy: its data once read, and who waits for it
#[derive(Default)]
struct Slot {
    data: Option<Rc<Vec<u8>>>,
    failed: bool,
    waiting: Vec<Waiter>,
}

/// a namespace of an application's own (--sandbox-per-app), kept by an
/// xns-listen process, which deletes it when it ends
struct AppNamespace {
    socket: String,
    listener: std::process::Child,
}

impl Drop for AppNamespace {
    fn drop(&mut self) {
        // SIGTERM, so that it removes the namespace and the socket
        if let Ok(pid) = libc::pid_t::try_from(self.listener.id()) {
            // SAFETY: our child, not yet waited for
            unsafe { libc::kill(pid, libc::SIGTERM) };
        }
        let _ = self.listener.wait();
    }
}

/// start xns-listen with a new namespace and socket; ready when it says so
fn start_namespace(
    display: Option<&str>,
    grants: Option<&str>,
    (engine, app_id): &AppKey,
    number: usize,
) -> Result<AppNamespace, String> {
    use std::io::BufRead;
    use std::os::unix::process::CommandExt;

    let runtime = std::env::var("XDG_RUNTIME_DIR").map_err(|e| e.to_string())?;
    let name = format!("wx11-{}-{number}", std::process::id());
    let socket = format!("{runtime}/{name}");
    let program = std::env::var_os("WX11_XNS_LISTEN").unwrap_or_else(|| "xns-listen".into());
    let mut command = std::process::Command::new(program);
    command.args(["--namespace", &name, "--create"]);
    if let Some(display) = display {
        command.args(["--display", display]);
    }
    if let Some(grants) = grants {
        command.args(["--grant", grants]);
    }
    if !engine.is_empty() {
        command.args(["--engine", engine]);
    }
    if !app_id.is_empty() {
        command.args(["--app-id", app_id]);
    }
    command.arg(&socket).stdout(std::process::Stdio::piped());
    // SAFETY: prctl is async-signal-safe
    #[cfg(target_os = "linux")]
    unsafe {
        // the namespace goes when WX11 does, however it ends
        command.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        });
    }
    let mut listener = command
        .spawn()
        .map_err(|e| format!("cannot run xns-listen: {e}"))?;
    let out = listener.stdout.take().ok_or("no output")?;
    let (said, heard) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let _ = std::io::BufReader::new(out).read_line(&mut line);
        let _ = said.send(line);
    });
    let namespace = AppNamespace { socket, listener };
    match heard.recv_timeout(Duration::from_secs(5)) {
        Ok(line) if line.trim() == "ready" => Ok(namespace),
        _ => Err("xns-listen did not get ready".into()),
    }
}

/// A Wayland toplevel shown as an X window.
struct Toplevel {
    surface: ToplevelSurface,
    /// the connection of the client's that made the window
    x: Option<Rc<XSide>>,
    window: Option<u32>,
    /// the size of the picture, in pixels
    size: (u32, u32),
    /// the size of the window (another one until the client follows)
    x_size: (u32, u32),
    /// the last frame, to repaint what X lost (Expose)
    pixels: Vec<u8>,
    /// or the pixmap of the dma-buf it showed last (pixels then empty)
    pixmap: Option<u32>,
    /// and the pixel of it at the window's 0,0
    pixmap_at: (i32, i32),
    /// the window in what is shown of the surfaces (frame.rs)
    place: Option<Place>,
    /// what the window manager was told last
    look: Look,
    /// where the window takes input, as X was told (None: everywhere)
    takes: Option<Vec<Takes>>,
    /// when the window manager last gave the window another size
    resized: Option<Instant>,
    /// the client's picture has not the window's size: see settle()
    unsettled: bool,
    /// the client chose another size by itself since it was last asked
    chose: bool,
}

/// After the window manager changed a window's size, the client's own idea of
/// it counts only once nothing changed for so long: while the user drags an
/// edge, each picture is of a size from a moment ago.
const SETTLE: Duration = Duration::from_millis(200);

/// A popup (menu, tooltip) shown as an override-redirect X window, placed
/// relative to its parent's window. A grabbing popup holds an X pointer
/// grab; a click outside it dismisses it.
struct Popup {
    surface: PopupSurface,
    x: Option<Rc<XSide>>,
    window: Option<u32>,
    size: (u32, u32),
    pixels: Vec<u8>,
    grabbed: bool,
    /// the popup itself in what is shown (the rest is its shadow)
    place: Option<Place>,
    takes: Option<Vec<Takes>>,
}

/// An X client's drag over one of our windows (XDND), shown to Wayland
/// clients as a drag WX11 started.
struct XDrag {
    /// the connection of the window it is over (XDND messages go to it)
    conn: Rc<XSide>,
    window: u32,
    /// the X client's source window
    source: u32,
    /// what it offers, as X atom names
    types: Vec<String>,
    /// the type the Wayland client under the pointer takes, if any
    accepted: Option<String>,
    /// dropped: the answer (XdndFinished) is due
    dropped: bool,
}

/// A Wayland client's drag (wl_data_device.start_drag), followed by WX11
/// while it is over X windows: Smithay only knows Wayland surfaces. Over
/// one of our windows Smithay shows it to that window's client; over
/// another X client's window WX11 is the XDND source, from the
/// connection of the dragging client.
struct WlDrag {
    source: WlDataSource,
    conn: Rc<XSide>,
    /// the source's MIME types, offered as XDND types
    mimes: Vec<String>,
    /// the X window (not ours) it is over, and whether that takes it
    target: Option<(u32, bool)>,
    /// dropped on target: the button release, held back from Smithay
    /// until the target is done (XdndFinished), since Smithay cancels a
    /// drop that is not on a Wayland surface
    held: Option<(u8, u32)>,
}

pub struct State {
    dh: DisplayHandle,
    compositor: CompositorState,
    shm: ShmState,
    xdg: XdgShellState,
    _xdg_decoration: XdgDecorationState,
    kde_decoration: KdeDecorationState,
    seat_state: SeatState<State>,
    /// the X screen, as the one wl_output: clients such as foot need one
    output: Output,
    _output_manager: OutputManagerState,
    seat: Seat<State>,
    data_device: DataDeviceState,
    handle: LoopHandle<'static, State>,
    /// the MIME types a Wayland client's selection offers, while it owns
    /// that X selection (CLIPBOARD, PRIMARY)
    wayland_selection: HashMap<Sel, Held>,
    /// the types offered to Wayland clients for an X client's selection
    x_offer: HashMap<Sel, Vec<String>>,
    /// Wayland clients' pipes waiting for an X selection in a target, in
    /// order
    to_wayland: HashMap<(Sel, ConnKey, String), VecDeque<OwnedFd>>,
    primary_selection: PrimarySelectionState,
    keyboard: KeyboardHandle<State>,
    pointer: PointerHandle<State>,
    touch: Option<TouchHandle<State>>,
    touch_clients: HashMap<ClientId, usize>,
    contacts: HashMap<u32, touch::Contact>,
    /// the cursor the focused client set, and the window showing it
    cursor: CursorImageStatus,
    cursor_window: Option<u32>,
    /// the X button held last: moving a window needs it
    button: u8,
    /// WX11's own connection (clipboard, keyboard layout)
    x: Rc<XSide>,
    /// each Wayland client's X connection, and its event source
    clients: HashMap<ClientId, (Rc<XSide>, RegistrationToken)>,
    display_name: Option<String>,
    sandbox_display: Option<String>,
    sandbox_warned: bool,
    /// --sandbox-per-app: the namespaces made so far
    per_app: bool,
    sandbox_grants: Option<String>,
    namespaces: HashMap<AppKey, AppNamespace>,
    #[allow(dead_code)]
    security_context: SecurityContextState,
    toplevels: HashMap<Id, Toplevel>,
    popups: HashMap<Id, Popup>,
    start: Instant,
    x_drag: Option<XDrag>,
    wl_drag: Option<WlDrag>,
    /// zwp_linux_dmabuf_v1, if the X server has DRI3 and Present
    dmabuf_state: DmabufState,
    _dmabuf_global: Option<DmabufGlobal>,
    /// dma-buf buffers as pixmaps, by buffer and X connection
    pixmaps: HashMap<(Id, usize), (std::rc::Weak<XSide>, u32)>,
    /// presented pixmaps, by connection and pixmap: their buffers go
    /// back to the client on PresentIdle
    presented: HashMap<(usize, u32), WlBuffer>,
    present_serial: u32,
    /// the pointer lock or confinement in effect (lock.rs)
    lock: Option<lock::Lock>,
    idle: idle::Idle,
    /// input methods and text input (im.rs)
    im: im::Im,
    _idle_inhibit: IdleInhibitManagerState,
    lock_refused: Option<Instant>,
    /// where the pointer was last, for relative motion
    last_motion: Option<(u32, f64, f64)>,
    _pointer_constraints: PointerConstraintsState,
    /// pixels for each unit of the clients (scale.rs)
    scale: f64,
    /// it comes from Xft.dpi, not --scale
    follow_dpi: bool,
    _fractional_scale: FractionalScaleManagerState,
    _viewporter: ViewporterState,
    _relative_pointer: RelativePointerManagerState,
}

#[derive(Default)]
struct ClientState {
    compositor: CompositorClientState,
    /// set for clients that came through a security context (a sandbox)
    sandbox: Option<SecurityContext>,
    /// a copy of its connection, to end it from our side
    stream: Mutex<Option<UnixStream>>,
}

impl ClientState {
    fn new(stream: &UnixStream, sandbox: Option<SecurityContext>) -> std::io::Result<Self> {
        Ok(ClientState {
            sandbox,
            stream: Mutex::new(Some(stream.try_clone()?)),
            ..Default::default()
        })
    }

    /// As if the client had left: the Wayland library then drops it when
    /// it reads next. Its own kill_client() waits for a request of another
    /// client.
    fn hang_up(&self) {
        let stream = self
            .stream
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(stream) = stream {
            // it fails only if the client is gone already
            let _ = stream.shutdown(Shutdown::Both);
        }
    }
}

/// which X connection (by address): pastes are answered on the one that
/// asked
type ConnKey = usize;
fn key(conn: &Rc<XSide>) -> ConnKey {
    Rc::as_ptr(conn) as usize
}

impl ClientData for ClientState {
    fn initialized(&self, _client_id: ClientId) {}

    /// The library has closed its end, after a protocol error for one. This
    /// state can outlive the client, and with our copy of the socket open the
    /// client would wait for an answer forever.
    fn disconnected(&self, _client_id: ClientId, _reason: DisconnectReason) {
        self.hang_up();
    }
}

impl CompositorHandler for State {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        &client.get_data::<ClientState>().unwrap().compositor
    }

    fn commit(&mut self, surface: &WlSurface) {
        if matches!(&self.cursor, CursorImageStatus::Surface(s) if s == surface) {
            self.show_cursor();
            return;
        }
        // a subsurface shows as part of the toplevel or popup at the root
        // of its tree
        let mut root = surface.clone();
        while let Some(parent) = get_parent(&root) {
            root = parent;
        }
        let id = root.id();
        if self.popups.contains_key(&id) {
            self.commit_popup(&root, &root == surface);
            return;
        }
        let Some(top) = self.toplevels.get(&id) else {
            return; // not (yet) part of anything shown
        };

        let x_size = top.x_size;

        // the first commit of a toplevel asks for its configure
        let configured = with_states(&root, |states| {
            states
                .data_map
                .get::<XdgToplevelSurfaceData>()
                .map(|d| d.lock().unwrap().initial_configure_sent)
                .unwrap_or(true)
        });
        if !configured {
            if &root == surface {
                top.surface.send_configure();
            }
            return;
        }

        let mut read = self.buffer_reader(&root);
        let fit = Some(x_size).filter(|s| *s != (0, 0));
        // (the shadow only where the window manager knows what it is)
        let part = match self.x.takes_shadows() {
            true => Part::Shadow,
            false => Part::Window,
        };
        let frame = composite(&root, &mut read, true, self.scale, part, fit);
        if let Some(place) = frame.place {
            frame::set_origin(&root, &place);
            self.toplevels.get_mut(&id).unwrap().place = Some(place);
        }
        match frame.picture {
            Picture::Pixels((w, h, pixels, alpha)) => self.show_image(&id, w, h, pixels, alpha),
            Picture::Dmabuf(buffer, size, new) => self.show_dmabuf(&id, &root, buffer, size, new),
            Picture::None => self.hide(&id),
        }
        self.update_input(&root);
        self.frame_done(frame.callbacks);
    }
}

/// what a surface tree shows
enum Picture {
    None,
    Pixels(Image),
    /// the root's dma-buf, alone (no subsurfaces): shown as it is, in a
    /// window of this size; true: just attached, else the window has it
    /// already and the client may have it back
    Dmabuf(WlBuffer, (u32, u32), bool),
}

/// a root surface's dma-buf buffer while it is shown as a pixmap
#[derive(Default)]
struct SurfaceDmabuf(RefCell<Option<WlBuffer>>);

/// the dma-buf's format as an X pixmap depth: 24 (xrgb8888), 32 (argb8888)
fn dmabuf_depth(dmabuf: &Dmabuf) -> Option<u8> {
    match dmabuf.format().code {
        Fourcc::Xrgb8888 => Some(24),
        Fourcc::Argb8888 => Some(32),
        _ => None,
    }
}

/// a dma-buf as a pixmap of depth on conn
fn import_dmabuf(conn: &XSide, dmabuf: &Dmabuf, depth: u8) -> Option<u32> {
    let planes: Vec<_> = dmabuf
        .handles()
        .zip(dmabuf.strides())
        .zip(dmabuf.offsets())
        .map(|((fd, stride), offset)| (fd, stride, offset))
        .collect();
    conn.import_dmabuf(
        dmabuf.width(),
        dmabuf.height(),
        depth,
        dmabuf.format().modifier.into(),
        &planes,
    )
}

/// the formats offered to Wayland clients: xrgb8888 and argb8888 with the
/// modifiers the X server takes (and the implicit one); none without
/// DRI3 and Present
fn dmabuf_formats(x: &XSide) -> Vec<Format> {
    let mut formats = Vec::new();
    for (code, depth) in [(Fourcc::Xrgb8888, 24), (Fourcc::Argb8888, 32)] {
        let Some(mods) = x.dmabuf_modifiers(depth) else {
            continue;
        };
        for m in mods {
            formats.push(Format {
                code,
                modifier: Modifier::from(m),
            });
        }
        let implicit = Format {
            code,
            modifier: Modifier::Invalid,
        };
        if !formats.contains(&implicit) {
            formats.push(implicit);
        }
    }
    formats
}

/// a surface's last committed pixels (width, height, BGRA rows, alpha), and
/// the surface's size
#[derive(Default)]
struct SurfacePixels(RefCell<Option<Image>>, Cell<Option<(i32, i32)>>);
type Image = (u32, u32, Vec<u8>, bool);

/// what composite() made of a surface tree
struct Frame {
    picture: Picture,
    callbacks: Vec<WlCallback>,
    /// what the picture shows of the tree (None: nothing)
    place: Option<Place>,
}

/// The picture of a surface tree: each surface's newly committed buffer
/// (subsurfaces' too: a synchronized one's state is applied with its
/// parent's) is kept, and they are drawn from the farthest to the
/// nearest at their places; part says how much of them is shown. None if
/// the root has no buffer. Also the frame callbacks of the whole tree.
///
/// read gives a buffer's pixels (and, if true, releases it). With
/// keep_dmabuf, a root alone with a dma-buf gives that buffer instead,
/// unread.
fn composite(
    root: &WlSurface,
    read: &mut dyn FnMut(&WlBuffer, bool) -> Option<Image>,
    keep_dmabuf: bool,
    scale: f64,
    part: Part,
    fit: Option<(u32, u32)>,
) -> Frame {
    let mut layers: Vec<((i32, i32), WlSurface)> = Vec::new();
    let mut callbacks = Vec::new();
    let mut new = false;
    with_surface_tree_upward(
        root,
        (0, 0),
        |_, states, parent: &(i32, i32)| {
            TraversalAction::DoChildren(place_in_tree(states, *parent))
        },
        |surface, states, parent| {
            let (buffer, cbs) = {
                let mut attrs = states.cached_state.get::<SurfaceAttributes>();
                let current = attrs.current();
                (
                    current.buffer.take(),
                    std::mem::take(&mut current.frame_callbacks),
                )
            };
            callbacks.extend(cbs);
            let cache = states.data_map.get_or_insert(SurfacePixels::default);
            let kept = states.data_map.get_or_insert(SurfaceDmabuf::default);
            match buffer {
                Some(BufferAssignment::NewBuffer(b))
                    if keep_dmabuf && surface == root && get_dmabuf(&b).is_ok() =>
                {
                    *cache.0.borrow_mut() = None;
                    *kept.0.borrow_mut() = Some(b);
                    new = true;
                }
                Some(BufferAssignment::NewBuffer(b)) => {
                    *kept.0.borrow_mut() = None;
                    *cache.0.borrow_mut() = read(&b, true);
                }
                Some(BufferAssignment::Removed) => {
                    *kept.0.borrow_mut() = None;
                    *cache.0.borrow_mut() = None;
                }
                None => {}
            }
            layers.push((place_in_tree(states, *parent), surface.clone()));
        },
        |_, _, _| true,
    );
    // the root's dma-buf: shown alone, or read to be drawn under its
    // subsurfaces or at another size (and from then on kept as pixels)
    let kept = with_states(root, |states| {
        states
            .data_map
            .get::<SurfaceDmabuf>()
            .and_then(|k| k.0.borrow().clone())
    });
    if let Some(b) = kept {
        let pixels = get_dmabuf(&b).map_or((1, 1), |d| (d.width(), d.height()));
        let view = with_states(root, |states| View::new(states, pixels));
        if let Some(view) = view.filter(|v| v.is_exact(pixels, scale)) {
            if layers.len() == 1 && keep_dmabuf {
                let whole = Rectangle::from_size(view.size.into());
                let geometry = frame::geometry_of(root);
                let place = Place::new(view.size.into(), whole, geometry, part);
                // (the input needs the size too)
                with_states(root, |states| {
                    let cache = states.data_map.get_or_insert(SurfacePixels::default);
                    cache.1.set(Some(view.size));
                });
                let size = window_size(&place, scale, fit);
                return Frame {
                    picture: Picture::Dmabuf(b, size, new),
                    callbacks,
                    place: Some(place),
                };
            }
        }
        // (one shown before is released by show_dmabuf)
        let image = read(&b, new);
        keep_pixels(root, image);
    }
    // what each surface shows; its size is kept for the input
    let view_of = |surface: &WlSurface| {
        with_states(surface, |states| {
            let cache = states.data_map.get::<SurfacePixels>()?;
            let buffer = cache.0.borrow().as_ref().map(|i| (i.0, i.1, i.3));
            let view = buffer.and_then(|(w, h, _)| View::new(states, (w, h)));
            cache.1.set(view.map(|v| v.size));
            Some((view?, buffer?))
        })
    };
    let views: Vec<_> = layers.iter().map(|(_, surface)| view_of(surface)).collect();
    let nothing = |callbacks| Frame {
        picture: Picture::None,
        callbacks,
        place: None,
    };
    let of_root = layers.iter().position(|(_, surface)| surface == root);
    let Some((view, (bw, bh, alpha))) = of_root.and_then(|i| views[i]) else {
        return nothing(callbacks);
    };
    let whole = Rectangle::from_size(view.size.into());
    let tree = layers
        .iter()
        .zip(&views)
        .filter_map(|((at, _), view)| Some((*at, view.as_ref()?.0.size)))
        .map(|(at, size)| Rectangle::new(at.into(), size.into()))
        .fold(whole, frame::both);
    let place = Place::new(view.size.into(), tree, frame::geometry_of(root), part);
    let (w, h) = window_size(&place, scale, fit);
    // a viewport can make a huge surface of a few pixels: X windows have
    // their limits, and so has the memory for them
    let area = u64::from(w) * u64::from(h);
    if w > 32767 || h > 32767 || area > MAX_AREA.max(u64::from(bw) * u64::from(bh)) {
        return nothing(callbacks);
    }
    let whole = place.shown == whole;
    if layers.len() == 1 && whole && view.is_exact((bw, bh), scale) && (w, h) == (bw, bh) {
        let image = with_states(root, |states| {
            let cache = states.data_map.get::<SurfacePixels>()?;
            let image = cache.0.borrow().clone();
            image
        });
        return Frame {
            picture: image.map_or(Picture::None, Picture::Pixels),
            callbacks,
            place: Some(place),
        };
    }
    let mut out = vec![0u8; (w * h * 4) as usize];
    let origin = place.shown.loc;
    for ((at, surface), view) in layers.iter().zip(&views) {
        let Some((view, _)) = view else {
            continue;
        };
        let at = (
            scale::to_x(f64::from(at.0) - f64::from(origin.x), scale),
            scale::to_x(f64::from(at.1) - f64::from(origin.y), scale),
        );
        with_states(surface, |states| {
            let cache = states.data_map.get::<SurfacePixels>();
            if let Some(image) = cache.and_then(|c| c.0.borrow().clone()) {
                scale::draw(&mut out, (w, h), &image, view, at, scale);
            }
        });
    }
    // (beside the root surface there may be nothing)
    let alpha = alpha || !Rectangle::from_size(view.size.into()).contains_rect(place.shown);
    Frame {
        picture: Picture::Pixels((w, h, out, alpha)),
        callbacks,
        place: Some(place),
    }
}

/// from now on root shows these pixels, not its dma-buf
fn keep_pixels(root: &WlSurface, image: Option<Image>) {
    with_states(root, |states| {
        if let Some(k) = states.data_map.get::<SurfaceDmabuf>() {
            *k.0.borrow_mut() = None;
        }
        if let Some(c) = states.data_map.get::<SurfacePixels>() {
            *c.0.borrow_mut() = image;
        }
    });
}

/// has the client yet to draw what it was last asked for?
fn in_transit(surface: &ToplevelSurface) -> bool {
    with_states(surface.wl_surface(), |states| {
        states
            .data_map
            .get::<XdgToplevelSurfaceData>()
            .is_some_and(|d| {
                let d = d.lock().unwrap();
                let drawn = d.current.size;
                d.pending_configures().iter().any(|c| c.state.size != drawn)
            })
    })
}

/// the client chose its size: what it is asked for next is not to undo it
fn keep_size(top: &Toplevel, scale: f64) {
    let size = top.asked_size(top.size, scale);
    top.surface.with_pending_state(|s| {
        if s.size.is_some() {
            s.size = Some(size.into());
        }
    });
}

impl Toplevel {
    /// the size to ask the client for, to fill an X window of this size
    /// with it and its shadow
    fn asked_size(&self, size: (u32, u32), scale: f64) -> (i32, i32) {
        let (w, h) = scale::to_logical_size(size, scale);
        let (ew, eh) = self.place.map_or((0, 0), |p| p.extra());
        ((w - ew).max(1), (h - eh).max(1))
    }
}

/// more pixels than this only for buffers that have them
const MAX_AREA: u64 = 1 << 26;

/// the window for what is shown: the one it has (fit), if the client was
/// asked to fill that and did, or else its own size in pixels
fn window_size(place: &Place, scale: f64, fit: Option<(u32, u32)>) -> (u32, u32) {
    let size = (place.shown.size.w, place.shown.size.h);
    if let Some(fit) = fit.filter(|f| scale::to_logical_size(*f, scale) == size) {
        return fit;
    }
    let (w, h) = scale::in_pixels(size, scale);
    (w.min(u32::MAX.into()) as u32, h.min(u32::MAX.into()) as u32)
}

/// the surface of root's tree under x, y (root's coordinates) that takes
/// input there, nearest first, and where it is; root if no subsurface does
fn surface_under(root: &WlSurface, x: f64, y: f64) -> (WlSurface, (i32, i32)) {
    let mut found: Option<(WlSurface, (i32, i32))> = None;
    smithay::wayland::compositor::with_surface_tree_downward(
        root,
        (0, 0),
        |_, states, parent: &(i32, i32)| {
            TraversalAction::DoChildren(place_in_tree(states, *parent))
        },
        |surface, states, parent| {
            if found.is_some() || surface == root {
                return;
            }
            let (sx, sy) = place_in_tree(states, *parent);
            let size = states
                .data_map
                .get::<SurfacePixels>()
                .and_then(|c| c.1.get());
            let Some((w, h)) = size else {
                return; // nothing shown: takes no input
            };
            let (lx, ly) = (x - sx as f64, y - sy as f64);
            if lx < 0.0 || ly < 0.0 || lx >= w as f64 || ly >= h as f64 {
                return;
            }
            let point: smithay::utils::Point<i32, Logical> = (lx as i32, ly as i32).into();
            let takes = states
                .cached_state
                .get::<SurfaceAttributes>()
                .current()
                .input_region
                .as_ref()
                .is_none_or(|r| r.contains(point));
            if takes {
                found = Some((surface.clone(), (sx, sy)));
            }
        },
        |_, _, _| true,
    );
    found.unwrap_or_else(|| (root.clone(), (0, 0)))
}

/// where a surface of a tree is, given its parent's place: a
/// subsurface's offset added
fn place_in_tree(
    states: &smithay::wayland::compositor::SurfaceData,
    parent: (i32, i32),
) -> (i32, i32) {
    if states.role == Some("subsurface") {
        let loc = states
            .cached_state
            .get::<SubsurfaceCachedState>()
            .current()
            .location;
        (
            parent.0.saturating_add(loc.x),
            parent.1.saturating_add(loc.y),
        )
    } else {
        parent
    }
}

/// draws src (premultiplied BGRA, or BGRX if !alpha) over dst at x, y,
/// clipped to dst
#[allow(clippy::too_many_arguments)]
fn blend(
    dst: &mut [u8],
    dw: u32,
    dh: u32,
    src: &[u8],
    sw: u32,
    sh: u32,
    x: i32,
    y: i32,
    alpha: bool,
) {
    let (dw, dh, sw, sh) = (dw as i64, dh as i64, sw as i64, sh as i64);
    let (x, y) = (x as i64, y as i64);
    let (x0, x1) = (x.max(0), (x + sw).min(dw));
    let (y0, y1) = (y.max(0), (y + sh).min(dh));
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    for row in y0..y1 {
        let s = (((row - y) * sw + (x0 - x)) * 4) as usize;
        let d = ((row * dw + x0) * 4) as usize;
        let n = ((x1 - x0) * 4) as usize;
        let (src, dst) = (&src[s..s + n], &mut dst[d..d + n]);
        if !alpha {
            for (dp, sp) in dst
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(src.as_chunks::<4>().0)
            {
                dp[..3].copy_from_slice(&sp[..3]);
                dp[3] = 0xff;
            }
            continue;
        }
        for (dp, sp) in dst
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(src.as_chunks::<4>().0)
        {
            let a = sp[3] as u32;
            if a == 0xff {
                dp.copy_from_slice(sp);
            } else if a != 0 {
                for c in 0..4 {
                    dp[c] = (sp[c] as u32 + dp[c] as u32 * (255 - a) / 255).min(255) as u8;
                }
            }
        }
    }
}

/// the pixels of an shm buffer as BGRX rows (width, height, pixels); the
/// buffer is released
/// (and whether it has alpha: argb8888)
fn read_pixels(buffer: &WlBuffer) -> Option<(u32, u32, Vec<u8>, bool)> {
    let mut image = None;
    let _ = with_buffer_contents(buffer, |ptr, len, data| {
        let (w, h, stride, off) = (data.width, data.height, data.stride, data.offset);
        // X sizes and positions are 16-bit
        if w <= 0 || h <= 0 || w > 32767 || h > 32767 || stride < w * 4 || off < 0 {
            return;
        }
        let need = off as usize + stride as usize * h as usize;
        if need > len {
            return;
        }
        // xrgb8888 / argb8888 are BGRX in memory, as a depth 24
        // ZPixmap with 32 bits per pixel
        let mut pixels = Vec::with_capacity(w as usize * h as usize * 4);
        for row in 0..h as usize {
            let start = off as usize + row * stride as usize;
            let src = unsafe { std::slice::from_raw_parts(ptr.add(start), w as usize * 4) };
            pixels.extend_from_slice(src);
        }
        let alpha = data.format == wl_shm::Format::Argb8888;
        image = Some((w as u32, h as u32, pixels, alpha));
    });
    buffer.release();
    image
}

impl State {
    fn frame_done(&self, callbacks: Vec<WlCallback>) {
        let time = self.start.elapsed().as_millis() as u32;
        for cb in callbacks {
            cb.done(time);
        }
    }

    fn commit_popup(&mut self, surface: &WlSurface, own: bool) {
        let id = surface.id();
        let configured = with_states(surface, |states| {
            states
                .data_map
                .get::<XdgPopupSurfaceData>()
                .map(|d| d.lock().unwrap().initial_configure_sent)
                .unwrap_or(true)
        });
        if !configured {
            if own {
                let _ = self.popups[&id].surface.send_configure();
            }
            return;
        }
        let mut read = self.buffer_reader(surface);
        let frame = composite(surface, &mut read, false, self.scale, Part::Surface, None);
        if frame.place.is_some() {
            self.popups.get_mut(&id).unwrap().place = frame.place;
        }
        match frame.picture {
            Picture::Pixels((w, h, pixels, alpha)) => self.show_popup(&id, w, h, &pixels, alpha),
            _ => self.hide_popup(&id),
        }
        self.update_input(surface);
        self.frame_done(frame.callbacks);
    }

    /// the X window showing surface (a toplevel or a popup)
    fn window_of_surface(&self, surface: &WlSurface) -> Option<u32> {
        let id = surface.id();
        self.toplevels
            .get(&id)
            .and_then(|t| t.window)
            .or_else(|| self.popups.get(&id).and_then(|p| p.window))
    }

    fn show_popup(&mut self, id: &Id, w: u32, h: u32, pixels: &[u8], alpha: bool) {
        let popup = &self.popups[id];
        let parent = popup
            .surface
            .get_parent_surface()
            .and_then(|s| self.window_of_surface(&s));
        let (Some(parent), Some(around)) = (parent, popup.surface.get_parent_surface()) else {
            return; // the parent is not shown (yet)
        };
        // both places count from the window itself, not from its shadow
        let parent_at = self.inset(&around);
        let own_at = self.inset(popup.surface.wl_surface());
        let geometry = popup.surface.with_pending_state(|s| s.geometry);
        let wl_surface = popup.surface.wl_surface().clone();
        let touch = self.client_uses_touch(&wl_surface);
        let Some(conn) = self.conn_for(&wl_surface) else {
            return;
        };
        let (px, py) = conn.root_position(parent);
        // the client chooses the offset; X positions are 16-bit
        let on_x = |v: i32| v.clamp(i16::MIN.into(), i16::MAX.into());
        let at = |v: i32| scale::to_x(v.into(), self.scale);
        let place = |from: i32, parent: i32, v: i32, own: i32| {
            on_x(from.saturating_add(at(v.saturating_add(parent).saturating_sub(own))))
        };
        let x = place(px, parent_at.0, geometry.loc.x, own_at.0);
        let y = place(py, parent_at.1, geometry.loc.y, own_at.1);
        let popup = self.popups.get_mut(id).unwrap();
        let window = match popup.window {
            Some(win) => {
                conn.move_resize(win, x, y, w, h);
                win
            }
            None => {
                let win = conn.create_popup(x, y, w, h, alpha);
                if touch {
                    conn.select_touch(win, true);
                }
                popup.window = Some(win);
                popup.x = Some(conn.clone());
                if popup.grabbed {
                    conn.grab_pointer(win);
                }
                win
            }
        };
        popup.size = (w, h);
        popup.pixels = pixels.to_vec();
        conn.put_image(window, w, h, pixels);
    }

    /// where the window or popup itself begins in the X window that shows
    /// it and its shadow (in the client's units)
    fn inset(&self, surface: &WlSurface) -> (i32, i32) {
        let id = surface.id();
        let place = self.toplevels.get(&id).and_then(|t| t.place);
        place
            .or_else(|| self.popups.get(&id).and_then(|p| p.place))
            .map_or((0, 0), |p| {
                let at = p.window.loc - p.shown.loc;
                (at.x, at.y)
            })
    }

    /// tell the window manager what changed about a toplevel: who draws its
    /// title bar, its shadow and the limits of its size
    fn update_look(&mut self, root: &WlSurface) {
        let scale = self.scale;
        let Some(top) = self.toplevels.get_mut(&root.id()) else {
            return;
        };
        let (Some(win), Some(conn), Some(place)) = (top.window, &top.x, &top.place) else {
            return;
        };
        let look = Look::new(root, place, top.size, scale);
        if look != top.look {
            conn.set_look(win, &look);
            top.look = look;
        }
        // (once it has all its properties)
        conn.map_new(win);
    }

    /// tell X where a window takes input: clicks on a shadow are for what
    /// is under it
    fn update_input(&mut self, root: &WlSurface) {
        let (scale, id) = (self.scale, root.id());
        let (window, conn, place, told) = if let Some(t) = self.toplevels.get_mut(&id) {
            (t.window, &t.x, &t.place, &mut t.takes)
        } else if let Some(p) = self.popups.get_mut(&id) {
            (p.window, &p.x, &p.place, &mut p.takes)
        } else {
            return;
        };
        let (Some(win), Some(conn), Some(place)) = (window, conn, place) else {
            *told = None; // the next window is a new one
            return;
        };
        let takes = frame::input_of(root, place, scale);
        if takes != *told {
            conn.set_input(win, takes.as_deref());
            *told = takes;
        }
    }

    /// The client's pictures keep another size than the window has, though
    /// it knows of that one: it has limits, or sizes in steps, as a
    /// terminal has. The window gets the client's size then.
    fn settle(&mut self) {
        let scale = self.scale;
        for top in self.toplevels.values_mut().filter(|t| t.unsettled) {
            if top.resized.is_some_and(|t| t.elapsed() < SETTLE) || in_transit(&top.surface) {
                continue;
            }
            top.unsettled = false;
            if top.size == top.x_size || top.size == (0, 0) {
                continue;
            }
            if let (Some(win), Some(conn)) = (top.window, &top.x) {
                top.x_size = top.size;
                conn.resize(win, top.size.0, top.size.1);
                keep_size(top, scale);
            }
        }
    }

    fn hide_popup(&mut self, id: &Id) {
        if let Some(win) = self.popups.get(id).and_then(|popup| popup.window) {
            self.end_window_touches(win);
        }
        if let Some(popup) = self.popups.get_mut(id) {
            let Some(conn) = popup.x.clone() else {
                return;
            };
            if let Some(win) = popup.window.take() {
                conn.destroy_window(win);
            }
            if popup.grabbed {
                popup.grabbed = false;
                conn.ungrab_pointer();
            }
        }
    }

    /// where a popup goes, relative to its parent: the positioner's place,
    /// adjusted (flip, slide, resize as the client allows) to stay on the
    /// screen once the parent's position is known
    fn place_popup(
        &self,
        surface: &PopupSurface,
        positioner: PositionerState,
    ) -> Rectangle<i32, Logical> {
        let parent = surface.get_parent_surface().and_then(|s| {
            let id = s.id();
            self.toplevels
                .get(&id)
                .and_then(|t| t.window.zip(t.x.clone()))
                .or_else(|| self.popups.get(&id).and_then(|p| p.window.zip(p.x.clone())))
        });
        let Some((window, conn)) = parent else {
            return positioner.get_geometry();
        };
        let (px, py) = conn.root_position(window);
        // (the place counts from the window in its shadow)
        let inset = surface
            .get_parent_surface()
            .map_or((0, 0), |s| self.inset(&s));
        let px = px.saturating_add(scale::to_x(inset.0.into(), self.scale));
        let py = py.saturating_add(scale::to_x(inset.1.into(), self.scale));
        let (sw, sh) = conn.screen_size();
        // the screen, in the parent's coordinates
        let units = |v: i32| (f64::from(v) / self.scale).floor() as i32;
        let screen = Rectangle::new(
            (-units(px), -units(py)).into(),
            (units(sw), units(sh)).into(),
        );
        positioner.get_unconstrained_geometry(screen)
    }

    /// the toplevel a popup (chain) belongs to
    fn root_toplevel(&self, surface: &WlSurface) -> Option<WlSurface> {
        let mut s = surface.clone();
        // a client can make popups each other's parents: give up then
        for _ in 0..=self.popups.len() {
            if self.toplevels.contains_key(&s.id()) {
                return Some(s);
            }
            s = self.popups.get(&s.id())?.surface.get_parent_surface()?;
        }
        None
    }

    /// a click outside the grabbing popups dismisses them (xdg_popup.grab);
    /// true if the click was used for that
    fn dismiss_popups_on_click(&mut self, window: u32, x: f64, y: f64) -> bool {
        let grabbed: Vec<Id> = self
            .popups
            .iter()
            .filter(|(_, p)| p.grabbed)
            .map(|(id, _)| id.clone())
            .collect();
        if grabbed.is_empty() {
            return false;
        }
        let scale = self.scale;
        let inside = self.popups.values().any(|p| {
            // (its shadow is not part of it)
            let on = p.place.map_or((0, 0).into(), |p| p.shown.loc);
            let at = (x / scale + f64::from(on.x), y / scale + f64::from(on.y));
            p.window == Some(window) && p.place.is_some_and(|p| p.window.to_f64().contains(at))
        });
        if inside {
            return false;
        }
        let mut back_to = None;
        for id in grabbed {
            let p = self.popups.get_mut(&id).unwrap();
            p.grabbed = false;
            p.surface.send_popup_done();
            if let Some(conn) = &p.x {
                conn.ungrab_pointer();
            }
            back_to = self.root_toplevel(self.popups[&id].surface.wl_surface());
        }
        if back_to.is_some() {
            let keyboard = self.keyboard.clone();
            keyboard.set_focus(self, back_to, SERIAL_COUNTER.next_serial());
        }
        true
    }

    /// a toplevel's window has another size, by less than a unit of its
    /// client: draw the picture it has for that
    fn show_again(&mut self, window: u32) {
        let Some(t) = self.toplevel_for_window(window) else {
            return;
        };
        if t.pixmap.is_some() {
            // (the pixmap covers it)
            let (id, size) = (t.surface.wl_surface().id(), t.x_size);
            self.toplevels.get_mut(&id).unwrap().size = size;
            let surface = self.toplevels[&id].surface.wl_surface().clone();
            self.update_look(&surface);
            return self.repaint(window);
        }
        let surface = t.surface.wl_surface().clone();
        self.commit(&surface);
    }

    /// show a toplevel's picture (a window keeps the visual of its first)
    fn show_image(&mut self, id: &Id, w: u32, h: u32, pixels: Vec<u8>, alpha: bool) {
        let Some((conn, window)) = self.toplevel_window(id, w, h, alpha) else {
            return;
        };
        conn.put_image(window, w, h, &pixels);
        let top = self.toplevels.get_mut(id).unwrap();
        top.pixels = pixels;
        top.pixmap = None;
    }

    /// a toplevel's X window, made or resized to w, h
    fn toplevel_window(
        &mut self,
        id: &Id,
        w: u32,
        h: u32,
        alpha: bool,
    ) -> Option<(Rc<XSide>, u32)> {
        let scale = self.scale;
        let wl_surface = self.toplevels[id].surface.wl_surface().clone();
        let touch = self.client_uses_touch(&wl_surface);
        let conn = self.conn_for(&wl_surface)?;
        let pid = wl_surface
            .client()
            .and_then(|c| c.get_credentials(&self.dh).ok())
            .map(|c| c.pid as u32);
        let top = self.toplevels.get_mut(id).unwrap();
        let (title, app_id) = with_states(top.surface.wl_surface(), |states| {
            let d = states
                .data_map
                .get::<XdgToplevelSurfaceData>()
                .unwrap()
                .lock()
                .unwrap();
            (
                d.title.clone().unwrap_or_default(),
                d.app_id.clone().unwrap_or_default(),
            )
        });
        let window = match top.window {
            Some(win) => {
                // (a frame of the old size does not undo what the window
                // manager asked for meanwhile)
                if top.x_size == (w, h) {
                    top.unsettled = false;
                } else if top.size != (w, h) {
                    let changing = top.resized.is_some_and(|t| t.elapsed() < SETTLE);
                    if changing || in_transit(&top.surface) {
                        top.unsettled = true;
                    } else {
                        top.x_size = (w, h);
                        top.chose = true;
                        conn.resize(win, w, h);
                        keep_size(top, scale);
                    }
                }
                win
            }
            None => {
                let win = conn.create_window(w, h, &title, &app_id, alpha, pid);
                if touch {
                    conn.select_touch(win, true);
                }
                top.window = Some(win);
                top.x = Some(conn.clone());
                top.x_size = (w, h);
                win
            }
        };
        let new = top.size == (0, 0);
        top.size = (w, h);
        if new {
            let surface = top.surface.clone();
            self.set_x_parent(&surface);
        }
        self.update_look(&wl_surface);
        if new {
            self.set_up_window(id);
        }
        Some((conn, window))
    }

    /// what a toplevel asked for before it had a window
    fn set_up_window(&mut self, id: &Id) {
        let top = &self.toplevels[id];
        let (surface, Some(win), Some(conn)) = (top.surface.clone(), top.window, top.x.clone())
        else {
            return;
        };
        surface.with_pending_state(|s| {
            if s.states.contains(xdg_toplevel::State::Maximized) {
                conn.set_state(win, true, true);
            }
            if s.states.contains(xdg_toplevel::State::Fullscreen) {
                conn.set_state(win, true, false);
            }
        });
    }

    fn set_x_parent(&self, surface: &ToplevelSurface) {
        let Some((conn, win)) = self.x_window(surface) else {
            return;
        };
        // the parent's window is this client's own
        let parent = surface
            .parent()
            .and_then(|p| self.toplevels.get(&p.id()))
            .and_then(|t| t.window);
        conn.set_parent(win, parent);
    }

    fn x_window(&self, surface: &ToplevelSurface) -> Option<(Rc<XSide>, u32)> {
        let top = self.toplevels.get(&surface.wl_surface().id())?;
        Some((top.x.clone()?, top.window?))
    }

    /// xdg_toplevel maximize and fullscreen: tell the window manager, and
    /// the client at once (_NET_WM_STATE corrects it if the WM differs)
    fn ask_state(&mut self, surface: &ToplevelSurface, state: xdg_toplevel::State, on: bool) {
        surface.with_pending_state(|s| {
            if on {
                s.states.set(state);
            } else {
                s.states.unset(state);
            }
        });
        if let Some((conn, win)) = self.x_window(surface) {
            conn.set_state(win, on, state == xdg_toplevel::State::Maximized);
        }
        // before the first commit, the initial configure carries it
        let configured = with_states(surface.wl_surface(), |states| {
            states
                .data_map
                .get::<XdgToplevelSurfaceData>()
                .is_some_and(|d| d.lock().unwrap().initial_configure_sent)
        });
        if configured {
            surface.send_configure();
        }
    }

    fn move_by_pointer(&mut self, surface: &ToplevelSurface, direction: u32) {
        let Some((conn, win)) = self.x_window(surface) else {
            return;
        };
        // only while a button is down
        if self.button == 0 {
            return;
        }
        conn.move_resize_by_pointer(win, direction, u32::from(self.button));
        // the window manager gets the release: end the press here
        let time = self.start.elapsed().as_millis() as u32;
        self.pointer_button(self.button, false, time);
    }

    /// The reader of surface's buffers for composite: shm buffers are
    /// copied, dma-bufs read back through a GPU connection (the client's,
    /// or WX11's if the client's has no DRI3, as in a sandbox).
    fn buffer_reader(
        &mut self,
        surface: &WlSurface,
    ) -> impl FnMut(&WlBuffer, bool) -> Option<Image> {
        let conn = self
            .conn_for(surface)
            .filter(|c| c.has_gpu())
            .unwrap_or_else(|| self.x.clone());
        move |buffer, release| {
            let Ok(dmabuf) = get_dmabuf(buffer) else {
                return read_pixels(buffer);
            };
            let image = dmabuf_depth(dmabuf).and_then(|depth| {
                let (w, h) = (dmabuf.width(), dmabuf.height());
                let pixmap = import_dmabuf(&conn, dmabuf, depth)?;
                let pixels = conn.pixmap_pixels(pixmap, w, h);
                conn.free_pixmap(pixmap);
                Some((w, h, pixels?, depth == 32))
            });
            if release {
                buffer.release();
            }
            image
        }
    }

    /// Show a toplevel's dma-buf without copying it: it becomes a pixmap
    /// (once per buffer and connection) that PresentPixmap shows; the
    /// buffer goes back to the client when the X server is done with it
    /// (PresentIdle). An xrgb8888 buffer in a depth 32 window is read
    /// back instead (Present needs the window's depth).
    ///
    /// Not new: a commit without a buffer. The window shows this one, and
    /// the client may be drawing into it again, so it is left alone.
    fn show_dmabuf(
        &mut self,
        id: &Id,
        root: &WlSurface,
        buffer: WlBuffer,
        size: (u32, u32),
        new: bool,
    ) {
        let Ok(dmabuf) = get_dmabuf(&buffer).cloned() else {
            return;
        };
        let (w, h) = size;
        let Some(depth) = dmabuf_depth(&dmabuf) else {
            buffer.release();
            return;
        };
        let before = self.toplevels[id].size;
        // the buffer's pixel at the window's 0,0
        let at = self.toplevels[id].place.map_or((0, 0), |p| {
            let px = |v: i32| scale::to_x(v.into(), self.scale);
            (px(p.shown.loc.x), px(p.shown.loc.y))
        });
        let Some((conn, window)) = self.toplevel_window(id, w, h, depth == 32) else {
            if new {
                buffer.release();
            }
            return;
        };
        if !new && (self.toplevels[id].pixmap.is_some() || !buffer.is_alive()) {
            let top = self.toplevels.get_mut(id).unwrap();
            if before != size || (top.pixmap.is_some() && top.pixmap_at != at) {
                top.pixmap_at = at;
                self.repaint(window);
            }
            return;
        }
        let depth = if conn.is_deep(window) { 32 } else { 24 };
        let fits = depth == 24 || dmabuf.format().code == Fourcc::Argb8888;
        let key = (buffer.id(), Rc::as_ptr(&conn) as usize);
        let pixmap = match self.pixmaps.get(&key) {
            Some((_, p)) if fits => Some(*p),
            _ if fits && conn.has_gpu() => {
                let p = import_dmabuf(&conn, &dmabuf, depth);
                if let Some(p) = p {
                    self.pixmaps.insert(key.clone(), (Rc::downgrade(&conn), p));
                }
                p
            }
            _ => None,
        };
        let Some(pixmap) = pixmap else {
            // read back and copy, as for shm
            let mut read = self.buffer_reader(root);
            if let Some((bw, bh, all, alpha)) = read(&buffer, new) {
                // (the window can be a little smaller)
                let mut pixels = vec![0; (w * h * 4) as usize];
                blend(&mut pixels, w, h, &all, bw, bh, -at.0, -at.1, alpha);
                conn.put_image(window, w, h, &pixels);
                let top = self.toplevels.get_mut(id).unwrap();
                top.pixels = pixels;
                top.pixmap = None;
                keep_pixels(root, Some((bw, bh, all, alpha)));
            }
            return;
        };
        self.present_serial = self.present_serial.wrapping_add(1);
        conn.present(window, pixmap, at, self.present_serial);
        // a buffer presented again before its idle event stays held once
        self.presented.insert((key.1, pixmap), buffer);
        let top = self.toplevels.get_mut(id).unwrap();
        top.pixels = Vec::new();
        top.pixmap = Some(pixmap);
        top.pixmap_at = at;
    }

    /// the X server is done with a presented pixmap: its buffer goes back
    /// to the client
    fn present_idle(&mut self, conn: &Rc<XSide>, pixmap: u32) {
        let key = (Rc::as_ptr(conn) as usize, pixmap);
        // the pixmap may be showing still: idle only means it may be
        // drawn into again (the window keeps its contents)
        if let Some(buffer) = self.presented.remove(&key) {
            buffer.release();
        }
    }

    /// X lost part of window (it was covered, without a compositor or
    /// backing store): paint the last frame again
    fn repaint(&self, window: u32) {
        let shown = self
            .toplevel_for_window(window)
            .map(|t| (t.size, &t.pixels, &t.x))
            .or_else(|| {
                self.popups
                    .values()
                    .find(|p| p.window == Some(window))
                    .map(|p| (p.size, &p.pixels, &p.x))
            });
        if let Some(((w, h), pixels, Some(conn))) = shown {
            if pixels.len() == (w * h * 4) as usize {
                conn.put_image(window, w, h, pixels);
            }
        }
        let pixmap = self
            .toplevel_for_window(window)
            .and_then(|t| t.pixmap.map(|p| (p, t.pixmap_at, t.size, t.x.clone())));
        if let Some((pixmap, at, (w, h), Some(conn))) = pixmap {
            conn.copy_pixmap(pixmap, at, window, w, h);
        }
    }

    /// the X connection of surface's client, made on first use: on the
    /// sandbox display for clients that came through a security context
    fn conn_for(&mut self, surface: &WlSurface) -> Option<Rc<XSide>> {
        let client = surface.client()?;
        if let Some((conn, _)) = self.clients.get(&client.id()) {
            return Some(conn.clone());
        }
        let sandbox = client
            .get_data::<ClientState>()
            .and_then(|c| c.sandbox.clone());
        let display = match (&sandbox, &self.sandbox_display) {
            // no namespace, no connection: never an unconfined one
            (Some(ctx), _) if self.per_app => Some(self.namespace_for(app_key(ctx))?),
            (Some(_), Some(d)) => Some(d.clone()),
            (Some(ctx), None) => {
                if !self.sandbox_warned {
                    self.sandbox_warned = true;
                    eprintln!(
                        "wx11: sandboxed client ({:?}) without --sandbox-display: it gets \
                         an ordinary X connection",
                        ctx.app_id
                    );
                }
                self.display_name.clone()
            }
            (None, _) => self.display_name.clone(),
        };
        let conn = match XSide::connect(display.as_deref(), false, self.display_name.as_deref()) {
            Ok(c) => Rc::new(c),
            Err(e) => {
                eprintln!("wx11: cannot connect a client to X ({display:?}): {e}");
                return None;
            }
        };
        let added = self.handle.insert_source(
            Generic::new(conn.fd(), Interest::READ, Mode::Level),
            |_, _, state| {
                state.handle_x_events();
                Ok(PostAction::Continue)
            },
        );
        let token = match added {
            Ok(t) => t,
            Err(e) => {
                eprintln!("wx11: {e}");
                return None;
            }
        };
        self.clients.insert(client.id(), (conn.clone(), token));
        Some(conn)
    }

    /// the socket of the application's namespace, made if needed
    fn namespace_for(&mut self, app: AppKey) -> Option<String> {
        if let Some(ns) = self.namespaces.get(&app) {
            return Some(ns.socket.clone());
        }
        let made = start_namespace(
            self.display_name.as_deref(),
            self.sandbox_grants.as_deref(),
            &app,
            self.namespaces.len(),
        );
        match made {
            Ok(ns) => {
                let socket = ns.socket.clone();
                self.namespaces.insert(app, ns);
                Some(socket)
            }
            Err(e) => {
                eprintln!("wx11: no namespace for {app:?}: {e}");
                None
            }
        }
    }

    /// whether sandboxed clients are confined at all
    fn confines(&self) -> bool {
        self.per_app || self.sandbox_display.is_some()
    }

    /// drop the X connections of Wayland clients that are gone (X then
    /// destroys their windows), and the Wayland clients whose X connection
    /// is gone: the X server ended it, as xkill does
    fn drop_gone_clients(&mut self) {
        let dh = self.dh.clone();
        for (id, (conn, _)) in &self.clients {
            if !conn.lost() {
                continue;
            }
            if let Ok(data) = dh.backend_handle().get_client_data(id.clone()) {
                if let Some(client) = data.downcast_ref::<ClientState>() {
                    client.hang_up();
                }
            }
        }
        let gone: Vec<ClientId> = self
            .clients
            .keys()
            .filter(|id| dh.backend_handle().get_client_data((*id).clone()).is_err())
            .cloned()
            .collect();
        for id in gone {
            if let Some((conn, token)) = self.clients.remove(&id) {
                conn.flush();
                // the source holds a copy of the socket: remove it, or X
                // never sees the client go
                self.handle.remove(token);
            }
        }
    }

    /// send every connection's requests; false once WX11's own is gone
    fn flush_x(&self) -> bool {
        for (conn, _) in self.clients.values() {
            conn.flush();
        }
        self.x.flush()
    }

    fn hide(&mut self, id: &Id) {
        if let Some(win) = self.toplevels.get(id).and_then(|top| top.window) {
            self.end_window_touches(win);
        }
        if let Some(top) = self.toplevels.get_mut(id) {
            if let (Some(win), Some(conn)) = (top.window.take(), &top.x) {
                conn.destroy_window(win);
                // the next window is a new one
                top.size = (0, 0);
                top.x_size = (0, 0);
                top.look = Look::default();
                top.takes = None;
                top.resized = None;
                top.unsettled = false;
                if self.cursor_window == Some(win) {
                    self.cursor_window = None;
                }
            }
        }
    }

    fn toplevel_for_window(&self, window: u32) -> Option<&Toplevel> {
        self.toplevels.values().find(|t| t.window == Some(window))
    }

    /// the X connection that shows a toplevel or popup in window
    fn conn_of_window(&self, window: u32) -> Option<Rc<XSide>> {
        self.toplevel_for_window(window)
            .and_then(|t| t.x.clone())
            .or_else(|| {
                self.popups
                    .values()
                    .find(|p| p.window == Some(window))
                    .and_then(|p| p.x.clone())
            })
    }

    fn surface_for_window(&self, window: u32) -> Option<WlSurface> {
        self.toplevel_for_window(window)
            .map(|t| t.surface.wl_surface().clone())
            .or_else(|| {
                self.popups
                    .values()
                    .find(|p| p.window == Some(window))
                    .map(|p| p.surface.wl_surface().clone())
            })
    }

    /// pointer motion inside window (each toplevel's surface is at the
    /// origin of its own X window)
    /// the size of the toplevel or popup shown in window
    fn window_size(&self, window: u32) -> Option<(u32, u32)> {
        self.toplevel_for_window(window)
            .map(|t| t.size)
            .or_else(|| {
                self.popups
                    .values()
                    .find(|p| p.window == Some(window))
                    .map(|p| p.size)
            })
    }

    fn pointer_motion(&mut self, window: u32, x: f64, y: f64, time: u32) {
        if self.wl_drag.is_some() {
            return self.wl_drag_motion(time);
        }
        // during a popup's grab, X reports motion anywhere relative to the
        // popup: outside its area the pointer is on no surface of ours
        let inside = self
            .window_size(window)
            .is_some_and(|(w, h)| x >= 0.0 && y >= 0.0 && x < w as f64 && y < h as f64);
        let focus = self
            .surface_for_window(window)
            .filter(|_| inside)
            .map(|root| {
                let (x, y) = frame::on_surface(&root, (x, y), self.scale);
                let (s, (ox, oy)) = surface_under(&root, x, y);
                (s, (ox as f64, oy as f64).into())
            });
        let root = self.surface_for_window(window);
        let on = root.map_or((x / self.scale, y / self.scale), |root| {
            frame::on_surface(&root, (x, y), self.scale)
        });
        let (x, y) = (x / self.scale, y / self.scale);
        let entered = focus.is_some() && self.cursor_window != Some(window);
        if focus.is_some() {
            self.cursor_window = Some(window);
        }
        if entered {
            self.show_cursor();
        }
        let pointer = self.pointer.clone();
        pointer.motion(
            self,
            focus,
            &MotionEvent {
                location: on.into(),
                serial: SERIAL_COUNTER.next_serial(),
                time,
            },
        );
        let before = self.last_motion.replace((window, x, y));
        if let Some((_, bx, by)) = before.filter(|b| b.0 == window) {
            let delta = (x - bx, y - by);
            if delta != (0.0, 0.0) {
                self.relative_motion(delta, delta, time);
            }
        }
        pointer.frame(self);
    }

    /// the client's cursor on the window under the pointer
    fn show_cursor(&mut self) {
        let Some(window) = self.cursor_window else {
            return;
        };
        let Some(conn) = self.conn_of_window(window) else {
            return;
        };
        match self.cursor.clone() {
            CursorImageStatus::Hidden => conn.set_cursor(window, Some((1, 1, &[0; 4], 0, 0))),
            CursorImageStatus::Named(_) => conn.set_cursor(window, None),
            CursorImageStatus::Surface(surface) => {
                let (hx, hy) = with_states(&surface, |states| {
                    states
                        .data_map
                        .get::<CursorImageSurfaceData>()
                        .map(|d| d.lock().unwrap().hotspot)
                        .map_or((0, 0), |h| (h.x, h.y))
                });
                let mut read = self.buffer_reader(&surface);
                let frame = composite(&surface, &mut read, false, self.scale, Part::Surface, None);
                if let Picture::Pixels((w, h, mut pixels, alpha)) = frame.picture {
                    // cursors are small; a huge one is not shown
                    if w <= 512 && h <= 512 {
                        if !alpha {
                            pixels.iter_mut().skip(3).step_by(4).for_each(|a| *a = 0xff);
                        }
                        let (w, h) = (w as u16, h as u16);
                        let hot = |v: i32, max: u16| {
                            let v = scale::to_x(v.into(), self.scale);
                            v.clamp(0, i32::from(max) - 1) as u16
                        };
                        conn.set_cursor(window, Some((w, h, &pixels, hot(hx, w), hot(hy, h))));
                    }
                }
                self.frame_done(frame.callbacks);
            }
        }
    }

    fn pointer_button(&mut self, button: u8, pressed: bool, time: u32) {
        // (4-7 are wheel steps, not buttons that stay down)
        if pressed && !(4..=7).contains(&button) {
            self.button = button;
        }
        if !pressed && button == self.button {
            self.button = 0;
        }
        let pointer = self.pointer.clone();
        // X buttons 4-7 are wheel steps: up, down, left, right
        if (4..=7).contains(&button) {
            if !pressed {
                return;
            }
            let (axis, sign) = match button {
                4 => (Axis::Vertical, -1.0),
                5 => (Axis::Vertical, 1.0),
                6 => (Axis::Horizontal, -1.0),
                _ => (Axis::Horizontal, 1.0),
            };
            let frame = AxisFrame::new(time)
                .source(AxisSource::Wheel)
                .value(axis, sign * 15.0)
                .v120(axis, (sign * 120.0) as i32);
            pointer.axis(self, frame);
            pointer.frame(self);
            return;
        }
        // linux/input-event-codes.h: BTN_LEFT, BTN_RIGHT, BTN_MIDDLE, then
        // BTN_SIDE, BTN_EXTRA for X buttons 8 and 9
        let code = match button {
            1 => 0x110,
            2 => 0x112,
            3 => 0x111,
            8 => 0x113,
            9 => 0x114,
            _ => return,
        };
        pointer.button(
            self,
            &ButtonEvent {
                serial: SERIAL_COUNTER.next_serial(),
                time,
                button: code,
                state: if pressed {
                    ButtonState::Pressed
                } else {
                    ButtonState::Released
                },
            },
        );
        pointer.frame(self);
    }

    fn keyboard_focus(&mut self, window: u32, focused: bool) {
        // the client draws its window as the active one, or not
        if let Some(t) = self.toplevel_for_window(window) {
            t.surface.with_pending_state(|s| match focused {
                true => s.states.set(xdg_toplevel::State::Activated),
                false => s.states.unset(xdg_toplevel::State::Activated),
            });
            t.surface.send_pending_configure();
        }
        let surface = self.surface_for_window(window);
        let keyboard = self.keyboard.clone();
        let current = keyboard.current_focus();
        if focused {
            if surface.is_some() && surface != current {
                keyboard.set_focus(self, surface, SERIAL_COUNTER.next_serial());
            }
        } else if surface.is_some() && surface == current {
            keyboard.set_focus(self, None, SERIAL_COUNTER.next_serial());
        }
    }

    fn key(&mut self, window: u32, raw: xim::RawKey) {
        // a key event goes to the window X sent it to; make sure that one
        // has the Wayland focus (FocusIn may come after a fast key)
        self.keyboard_focus(window, true);
        if self.im_takes_key(window, &raw) {
            return;
        }
        let time = u32::from_ne_bytes([raw[4], raw[5], raw[6], raw[7]]);
        self.send_key(raw[1].into(), raw[0] & 0x7f == 2, time);
    }

    fn send_key(&mut self, keycode: u32, pressed: bool, time: u32) {
        let keyboard = self.keyboard.clone();
        keyboard.input::<(), _>(
            self,
            keycode.into(),
            if pressed {
                KeyState::Pressed
            } else {
                KeyState::Released
            },
            SERIAL_COUNTER.next_serial(),
            time,
            |_, _, _| FilterResult::Forward,
        );
    }

    /// what the X server told us: the window manager closing or
    /// resizing a window
    fn handle_x_events(&mut self) {
        let mut conns = vec![self.x.clone()];
        conns.extend(self.clients.values().map(|(c, _)| c.clone()));
        for conn in conns {
            for ev in conn.events() {
                self.handle_x_event(&conn, ev);
            }
        }
    }

    fn handle_x_event(&mut self, conn: &Rc<XSide>, ev: x::Event) {
        {
            match ev {
                x::Event::Close(win) => {
                    if let Some(t) = self.toplevel_for_window(win) {
                        t.surface.send_close();
                    }
                }
                x::Event::Focus(win, focused) => self.keyboard_focus(win, focused),
                x::Event::WmChanged => conn.forget_wm(),
                x::Event::ResourcesChanged => {
                    if self.follow_dpi {
                        self.set_scale(scale::from_dpi(conn.xft_dpi().unwrap_or(96.0)));
                    }
                }
                x::Event::PresentIdle(pixmap) => self.present_idle(conn, pixmap),
                x::Event::Key(win, raw) => self.key(win, raw),
                x::Event::Im(event) => self.im_event(conn, event),
                x::Event::ImServersChanged => self.im_servers_changed(),
                // a locked pointer stays where it is, for the client
                x::Event::Enter(..) | x::Event::Motion(..) | x::Event::Leave(..)
                    if self.pointer_is_locked(conn) => {}
                x::Event::LockedMotion(px, py) => self.locked_motion(px, py),
                x::Event::RawMotion(delta, raw, time) => {
                    if self.pointer_is_locked(conn) {
                        self.relative_motion(delta, raw, time);
                        self.pointer.clone().frame(self);
                    }
                }
                x::Event::Enter(win, px, py, time) | x::Event::Motion(win, px, py, time) => {
                    self.pointer_motion(win, px, py, time)
                }
                x::Event::Leave(win, time) => {
                    self.last_motion = None;
                    let pointer = self.pointer.clone();
                    let left = self.surface_for_window(win);
                    if left.is_none() || pointer.current_focus() != left {
                        return;
                    }
                    pointer.motion(
                        self,
                        None,
                        &MotionEvent {
                            location: (0.0, 0.0).into(),
                            serial: SERIAL_COUNTER.next_serial(),
                            time,
                        },
                    );
                    pointer.frame(self);
                }
                x::Event::Button(win, button, pressed, bx, by, time) => {
                    if pressed && self.dismiss_popups_on_click(win, bx, by) {
                        return;
                    }
                    if !pressed && self.wl_drag_release(button, time) {
                        return;
                    }
                    if self.surface_for_window(win).is_some() {
                        self.pointer_button(button, pressed, time)
                    }
                }
                x::Event::TouchDown(win, id, x, y, time) => self.touch_down(win, id, x, y, time),
                x::Event::TouchMotion(win, id, x, y, time) => {
                    self.touch_motion(win, id, x, y, time)
                }
                x::Event::TouchUp(win, id, time) => self.touch_up(win, id, time),
                x::Event::TouchDevicesChanged => self.update_touch_capability(),
                x::Event::ClipboardOwner(which, owner) => self.x_clipboard_owner(which, owner),
                x::Event::ClipboardLost(which) => {
                    if self
                        .wayland_selection
                        .get(&which)
                        .is_some_and(|h| Rc::ptr_eq(&h.conn, conn))
                    {
                        self.wayland_selection.remove(&which);
                    }
                }
                x::Event::ClipboardRequest(req) => self.x_clipboard_request(conn, req),
                x::Event::ClipboardTargets(which, names) => {
                    if Rc::ptr_eq(conn, &self.x) {
                        self.x_clipboard_targets(which, names)
                    }
                }
                x::Event::ClipboardData(which, target, data) => {
                    let waiting = self
                        .to_wayland
                        .entry((which, key(conn), target))
                        .or_default()
                        .pop_front();
                    if let (Some(fd), Some(data)) = (waiting, data) {
                        self.write_paste(fd, data);
                    }
                }
                x::Event::DndEnter(win, source, types) => {
                    self.x_drag_enter(conn, win, source, types)
                }
                x::Event::DndPosition(win, source, x, y, time) => {
                    self.x_drag_position(win, source, x, y, time)
                }
                x::Event::DndLeave(source) => self.x_drag_leave(source),
                x::Event::DndDrop(source, time) => self.x_drag_drop(source, time),
                x::Event::DndTargetStatus(target, accepted) => {
                    self.wl_drag_status(conn, target, accepted)
                }
                x::Event::DndTargetFinished(target, accepted) => {
                    self.wl_drag_finished(conn, target, accepted)
                }
                x::Event::Expose(win) => self.repaint(win),
                x::Event::State(win, maximized, fullscreen) => {
                    if let Some(t) = self.toplevel_for_window(win) {
                        t.surface.with_pending_state(|s| {
                            for (state, on) in [
                                (xdg_toplevel::State::Maximized, maximized),
                                (xdg_toplevel::State::Fullscreen, fullscreen),
                            ] {
                                if on {
                                    s.states.set(state);
                                } else {
                                    s.states.unset(state);
                                }
                            }
                        });
                        t.surface.send_pending_configure();
                    }
                }
                x::Event::Resized(win, w, h) => {
                    let scale = self.scale;
                    let Some(t) = self
                        .toplevels
                        .values_mut()
                        .find(|t| t.window == Some(win) && t.x_size != (w, h))
                    else {
                        return;
                    };
                    let before = scale::to_logical_size(t.x_size, scale);
                    let size = scale::to_logical_size((w, h), scale);
                    t.x_size = (w, h);
                    t.resized = Some(Instant::now());
                    t.unsettled = t.size != (w, h);
                    if size != before {
                        let asked = t.asked_size((w, h), scale);
                        t.surface
                            .with_pending_state(|s| s.size = Some(asked.into()));
                        let sent = t.surface.send_pending_configure().is_some();
                        // (back to what it was last asked for, but it has
                        // changed by itself since)
                        if !sent && t.chose {
                            t.surface.send_configure();
                        }
                        t.chose = false;
                    } else {
                        // the client has nothing to change: show its
                        // picture in the new size
                        self.show_again(win);
                    }
                }
            }
        }
    }
}

impl SeatHandler for State {
    type KeyboardFocus = WlSurface;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    fn seat_state(&mut self) -> &mut SeatState<State> {
        &mut self.seat_state
    }

    fn cursor_image(&mut self, _seat: &Seat<State>, image: CursorImageStatus) {
        self.cursor = image;
        self.show_cursor();
    }

    /// the client with the keyboard sees the clipboard
    fn focus_changed(&mut self, seat: &Seat<State>, focused: Option<&WlSurface>) {
        let client = focused.and_then(|s| self.dh.get_client(s.id()).ok());
        if let Some(client) = &client {
            self.take_over_selections(&client_app(client));
        }
        set_data_device_focus(&self.dh, seat, client.clone());
        set_primary_focus(&self.dh, seat, client);
    }
}

/// how long a clipboard transfer may make no progress before WX11 gives
/// up on it: a Wayland client that never reads a paste, or never finishes
/// writing a copy. 10 s; WX11_CLIPBOARD_STALL_MS changes it (for tests).
fn clipboard_stall() -> Duration {
    static STALL: std::sync::OnceLock<Duration> = std::sync::OnceLock::new();
    *STALL.get_or_init(|| {
        std::env::var("WX11_CLIPBOARD_STALL_MS")
            .ok()
            .and_then(|v| v.parse().ok())
            .map(Duration::from_millis)
            .unwrap_or(Duration::from_secs(10))
    })
}

/// when a clipboard transfer last moved; None once it is over
#[derive(Clone)]
struct Progress(Rc<std::cell::Cell<Option<Instant>>>);

impl Progress {
    fn new() -> Self {
        Progress(Rc::new(std::cell::Cell::new(Some(Instant::now()))))
    }
    fn moved(&self) {
        if self.0.get().is_some() {
            self.0.set(Some(Instant::now()));
        }
    }
    fn done(&self) {
        self.0.set(None);
    }
    fn since(&self) -> Option<Duration> {
        self.0.get().map(|t| t.elapsed())
    }
}

/// the text types WX11 can pass between the clipboards, best first
const TEXT_TYPES: [&str; 4] = [
    "text/plain;charset=utf-8",
    "UTF8_STRING",
    "text/plain",
    "TEXT",
];

impl State {
    /// the X connection the clipboard of the focused Wayland client goes
    /// through: a sandboxed client's own (on --sandbox-display), so that
    /// XPrism applies its namespace's clipboard grants; WX11's for the
    /// rest. None: a sandboxed client without a connection.
    fn clipboard_conn(&mut self) -> Option<Rc<XSide>> {
        let focus = self.keyboard.current_focus();
        let sandboxed = focus
            .as_ref()
            .and_then(|s| s.client())
            .and_then(|c| c.get_data::<ClientState>().map(|d| d.sandbox.is_some()))
            .unwrap_or(false);
        match focus {
            Some(surface) if sandboxed && self.confines() => self.conn_for(&surface),
            _ => Some(self.x.clone()),
        }
    }

    /// another X client took a selection (or nobody has it)
    fn x_clipboard_owner(&mut self, which: Sel, owner: Option<u32>) {
        // one of our own connections took it (a sandboxed client's copy,
        // with clipboard.write): still the Wayland selection
        if owner.is_some_and(|w| self.clients.values().any(|(c, _)| c.sel_win() == w)) {
            return;
        }
        // (a selection a sandboxed client holds through its own
        // connection ends with ClipboardLost there)
        if self
            .wayland_selection
            .get(&which)
            .is_some_and(|h| Rc::ptr_eq(&h.conn, &self.x))
        {
            self.wayland_selection.remove(&which);
        }
        // text at once (what nearly every copy is); what the owner
        // really offers follows when it answers TARGETS
        let types: Vec<String> = TEXT_TYPES.iter().map(|s| s.to_string()).collect();
        if owner.is_some() {
            self.x.request_targets(which);
            self.x.flush();
            self.offer_x_selection(which, types);
        } else {
            self.x_offer.remove(&which);
            match which {
                Sel::Clipboard => clear_data_device_selection(&self.dh, &self.seat),
                Sel::Primary => clear_primary_selection(&self.dh, &self.seat),
                Sel::Dnd => {}
            }
        }
    }

    fn offer_x_selection(&mut self, which: Sel, types: Vec<String>) {
        self.x_offer.insert(which, types.clone());
        match which {
            Sel::Clipboard => set_data_device_selection(&self.dh, &self.seat, types, ()),
            Sel::Primary => set_primary_selection(&self.dh, &self.seat, types, ()),
            Sel::Dnd => {}
        }
    }

    /// the X owner of a selection said what it offers: MIME types (any
    /// target with a slash: image/png, text/html, text/uri-list, ...) and
    /// text if it has any
    fn x_clipboard_targets(&mut self, which: Sel, names: Option<Vec<String>>) {
        // still an X client's selection (not a Wayland client's since)
        if !self.x_offer.contains_key(&which) || self.wayland_selection.contains_key(&which) {
            return;
        }
        let Some(names) = names else {
            return; // keep offering text
        };
        let mut types: Vec<String> = Vec::new();
        if names.iter().any(|n| x::is_text(n)) {
            types.extend(TEXT_TYPES.iter().map(|s| s.to_string()));
        }
        for n in names {
            if n.contains('/') && !types.contains(&n) {
                types.push(n);
            }
        }
        if !types.is_empty() && self.x_offer.get(&which) != Some(&types) {
            self.offer_x_selection(which, types);
        }
    }

    /// an X client pastes what a Wayland client copied: read it from the
    /// Wayland client through a pipe, then answer
    fn x_clipboard_request(&mut self, conn: &Rc<XSide>, req: x::SelectionRequest) {
        // only the connection that holds the selection answers with it
        let held = self
            .wayland_selection
            .get(&req.which)
            .filter(|h| Rc::ptr_eq(&h.conn, conn))
            .map(|h| h.mimes.clone());
        let Some(mimes) = held else {
            return conn.answer_clipboard(&req, None);
        };
        let mime = match conn.clipboard_target(&req) {
            x::ClipboardTarget::Targets => return conn.answer_targets(&req, &mimes),
            x::ClipboardTarget::Utf8 | x::ClipboardTarget::Latin1 => TEXT_TYPES
                .iter()
                .find(|t| mimes.iter().any(|m| m == *t))
                .map(|t| t.to_string())
                .or_else(|| mimes.iter().find(|m| x::is_text(m)).cloned()),
            x::ClipboardTarget::Named(name) => mimes.iter().find(|m| **m == name).cloned(),
            x::ClipboardTarget::Other => None,
        };
        let Some(mime) = mime else {
            return conn.answer_clipboard(&req, None);
        };
        let copied = self
            .wayland_selection
            .get(&req.which)
            .and_then(|h| h.copy.as_ref())
            .and_then(|c| c.get(&mime).cloned());
        if let Some(slot) = copied {
            let conn = conn.clone();
            self.when_read(
                &slot,
                Box::new(move |_, data| {
                    conn.answer_clipboard(&req, data);
                    conn.flush();
                }),
            );
            return;
        }
        let Ok((reader, writer)) = std::io::pipe() else {
            return conn.answer_clipboard(&req, None);
        };
        let asked = match req.which {
            Sel::Clipboard => {
                request_data_device_client_selection(&self.seat, mime, writer.into()).is_ok()
            }
            Sel::Primary => {
                request_primary_client_selection(&self.seat, mime, writer.into()).is_ok()
            }
            // a Wayland client's drag, dropped on an X window
            Sel::Dnd => match self.wl_drag.as_ref() {
                Some(d) if Rc::ptr_eq(&d.conn, conn) => {
                    d.source.send(mime, writer.as_fd());
                    true
                }
                _ => false,
            },
        };
        if !asked {
            return conn.answer_clipboard(&req, None);
        }
        let conn = conn.clone();
        let req_conn = conn.clone();
        let mut data = Vec::new();
        let req = Rc::new(std::cell::RefCell::new(Some(req)));
        let progress = Progress::new();
        let (r, p) = (req.clone(), progress.clone());
        let source = Generic::new(reader, Interest::READ, Mode::Level);
        let added = self.handle.insert_source(source, move |_, reader, _state| {
            use std::io::Read;
            let mut chunk = [0u8; 65536];
            // SAFETY: the reader is not replaced or dropped here
            let n = unsafe { reader.get_mut() }.read(&mut chunk).unwrap_or(0);
            // 64 MiB is plenty (an uncompressed 4K screenshot is 33);
            // more is cut off
            if n > 0 && data.len() < 64 << 20 {
                data.extend_from_slice(&chunk[..n]);
                p.moved();
                return Ok(PostAction::Continue);
            }
            p.done();
            if let Some(req) = r.borrow_mut().take() {
                conn.answer_clipboard(&req, Some(&data));
                conn.flush();
            }
            Ok(PostAction::Remove)
        });
        match added {
            // a Wayland client that never finishes writing: the X client
            // is refused instead of waiting forever
            Ok(token) => self.give_up_when_stalled(token, progress, move || {
                if let Some(req) = req.borrow_mut().take() {
                    let conn = &req_conn;
                    conn.answer_clipboard(&req, None);
                    conn.flush();
                }
            }),
            Err(e) => eprintln!("wx11: clipboard: {e}"),
        }
    }

    /// run then with the data of a slot, now or once it is read
    fn when_read(&mut self, slot: &Rc<RefCell<Slot>>, then: Waiter) {
        let (data, failed) = {
            let s = slot.borrow();
            (s.data.clone(), s.failed)
        };
        match data {
            Some(data) => then(self, Some(&data)),
            None if failed => then(self, None),
            None => slot.borrow_mut().waiting.push(then),
        }
    }

    /// Before a client of another sandbox (or of none) gets the focus: a
    /// Wayland client would hand its data to that client directly, past
    /// the X server's namespaces. Take a copy and offer it ourselves.
    fn take_over_selections(&mut self, focus: &Option<AppKey>) {
        if !self.confines() {
            return;
        }
        for which in [Sel::Clipboard, Sel::Primary] {
            let Some(held) = self.wayland_selection.get(&which) else {
                continue;
            };
            if held.copy.is_some() || held.app == *focus {
                continue;
            }
            // a client may offer any number of types; real ones, few
            let mimes: Vec<String> = held.mimes.iter().take(32).cloned().collect();
            let mut copy = HashMap::new();
            for mime in &mimes {
                copy.insert(mime.clone(), self.read_copy(which, mime.clone()));
            }
            if let Some(held) = self.wayland_selection.get_mut(&which) {
                held.copy = Some(copy);
            }
            // replaces the client's source: no direct transfers any more
            match which {
                Sel::Clipboard => set_data_device_selection(&self.dh, &self.seat, mimes, ()),
                Sel::Primary => set_primary_selection(&self.dh, &self.seat, mimes, ()),
                Sel::Dnd => {}
            }
        }
    }

    /// read one type of the selection from its Wayland client
    fn read_copy(&mut self, which: Sel, mime: String) -> Rc<RefCell<Slot>> {
        let slot = Rc::new(RefCell::new(Slot::default()));
        let fail = |slot: &Rc<RefCell<Slot>>| slot.borrow_mut().failed = true;
        let Ok((reader, writer)) = std::io::pipe() else {
            fail(&slot);
            return slot;
        };
        let asked = match which {
            Sel::Primary => {
                request_primary_client_selection(&self.seat, mime, writer.into()).is_ok()
            }
            _ => request_data_device_client_selection(&self.seat, mime, writer.into()).is_ok(),
        };
        if !asked {
            fail(&slot);
            return slot;
        }
        let mut data = Vec::new();
        let progress = Progress::new();
        let (s, p) = (slot.clone(), progress.clone());
        let source = Generic::new(reader, Interest::READ, Mode::Level);
        let added = self.handle.insert_source(source, move |_, reader, state| {
            use std::io::Read;
            let mut chunk = [0u8; 65536];
            // SAFETY: the reader is not replaced or dropped here
            let n = unsafe { reader.get_mut() }.read(&mut chunk).unwrap_or(0);
            if n > 0 && data.len() < 64 << 20 {
                data.extend_from_slice(&chunk[..n]);
                p.moved();
                return Ok(PostAction::Continue);
            }
            p.done();
            let data = Rc::new(std::mem::take(&mut data));
            let waiting = {
                let mut slot = s.borrow_mut();
                slot.data = Some(data.clone());
                std::mem::take(&mut slot.waiting)
            };
            for then in waiting {
                then(state, Some(&data));
            }
            Ok(PostAction::Remove)
        });
        match added {
            Ok(token) => {
                let s = slot.clone();
                // a client that never finishes: whoever waits gets nothing
                // (their pipes close, X requests are answered when asked)
                self.give_up_when_stalled(token, progress, move || {
                    let mut slot = s.borrow_mut();
                    slot.failed = true;
                    slot.waiting.clear();
                });
            }
            Err(e) => {
                eprintln!("wx11: clipboard: {e}");
                fail(&slot);
            }
        }
        slot
    }

    /// Writes a paste to a Wayland client as its pipe takes it, from the
    /// event loop: a client may read slowly, or never. One that takes
    /// nothing for clipboard_stall() loses the rest (its pipe is closed).
    fn write_paste(&mut self, fd: OwnedFd, data: Vec<u8>) {
        use smithay::reexports::rustix::fs::{fcntl_getfl, fcntl_setfl, OFlags};

        if data.is_empty() {
            return; // closing the pipe is the whole paste
        }
        if let Ok(flags) = fcntl_getfl(&fd) {
            let _ = fcntl_setfl(&fd, flags | OFlags::NONBLOCK);
        }
        let progress = Progress::new();
        let p = progress.clone();
        let mut off = 0;
        let source = Generic::new(std::fs::File::from(fd), Interest::WRITE, Mode::Level);
        let added = self.handle.insert_source(source, move |_, file, _state| {
            use std::io::{ErrorKind, Write};
            loop {
                // SAFETY: the file is not replaced or dropped here
                match unsafe { file.get_mut() }.write(&data[off..]) {
                    Ok(n) if n > 0 => {
                        off += n;
                        p.moved();
                        if off < data.len() {
                            continue;
                        }
                    }
                    Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                    Err(e) if e.kind() == ErrorKind::WouldBlock => return Ok(PostAction::Continue),
                    _ => {} // written, or the client closed its end
                }
                p.done();
                return Ok(PostAction::Remove);
            }
        });
        match added {
            Ok(token) => self.give_up_when_stalled(token, progress, || {}),
            Err(e) => eprintln!("wx11: clipboard: {e}"),
        }
    }

    /// Removes the source token once progress has not moved for
    /// clipboard_stall() (and runs gave_up), unless it finished first.
    fn give_up_when_stalled(
        &mut self,
        token: RegistrationToken,
        progress: Progress,
        gave_up: impl FnOnce() + 'static,
    ) {
        use smithay::reexports::calloop::timer::{TimeoutAction, Timer};

        let mut gave_up = Some(gave_up);
        let stall = clipboard_stall();
        let timer = Timer::from_duration(stall);
        let added = self
            .handle
            .insert_source(timer, move |_, _, state| match progress.since() {
                None => TimeoutAction::Drop,
                Some(idle) if idle < stall => TimeoutAction::ToDuration(stall - idle),
                Some(_) => {
                    progress.done();
                    state.handle.remove(token);
                    if let Some(f) = gave_up.take() {
                        f();
                    }
                    TimeoutAction::Drop
                }
            });
        if let Err(e) = added {
            eprintln!("wx11: clipboard: {e}");
        }
    }
}

fn app_key(ctx: &SecurityContext) -> AppKey {
    (
        ctx.sandbox_engine.clone().unwrap_or_default(),
        // without an app id, each sandbox instance is its own
        ctx.app_id
            .clone()
            .or_else(|| ctx.instance_id.clone())
            .unwrap_or_default(),
    )
}

fn client_app(client: &Client) -> Option<AppKey> {
    let data = client.get_data::<ClientState>()?;
    data.sandbox.as_ref().map(app_key)
}

fn sel(ty: SelectionTarget) -> Sel {
    match ty {
        SelectionTarget::Clipboard => Sel::Clipboard,
        SelectionTarget::Primary => Sel::Primary,
    }
}

impl PrimarySelectionHandler for State {
    fn primary_selection_state(&self) -> &PrimarySelectionState {
        &self.primary_selection
    }
}

impl SelectionHandler for State {
    type SelectionUserData = ();

    /// a Wayland client copied (or cleared its selection)
    fn new_selection(
        &mut self,
        ty: SelectionTarget,
        source: Option<SelectionSource>,
        _seat: Seat<State>,
    ) {
        let which = sel(ty);
        let mimes = source.map(|s| s.mime_types()).unwrap_or_default();
        self.x_offer.remove(&which);
        // the selection is held through the connection of the client
        // that set it (only the focused client can)
        let conn = self.clipboard_conn();
        let app = self
            .keyboard
            .current_focus()
            .and_then(|s| client_app(&s.client()?));
        if let Some(Held { conn: old, .. }) = self.wayland_selection.remove(&which) {
            if conn.as_ref().is_none_or(|c| !Rc::ptr_eq(c, &old)) {
                old.disown_clipboard(which);
            }
        }
        let Some(conn) = conn else {
            return;
        };
        if !mimes.is_empty() {
            conn.own_clipboard(which);
            self.wayland_selection.insert(
                which,
                Held {
                    mimes,
                    conn,
                    app,
                    copy: None,
                },
            );
        } else {
            conn.disown_clipboard(which);
        }
    }

    /// a Wayland client pastes what an X client copied
    fn send_selection(
        &mut self,
        ty: SelectionTarget,
        mime_type: String,
        fd: OwnedFd,
        _seat: Seat<State>,
        _user_data: &(),
    ) {
        let which = sel(ty);
        // asked through the pasting client's connection; none: the fd
        // closes, an empty paste
        if let Some(conn) = self.clipboard_conn() {
            if let Some(held) = self.wayland_selection.get(&which) {
                if let Some(copy) = &held.copy {
                    // X says whether this client may have it
                    if conn.selection_owner(which) == Some(held.conn.sel_win()) {
                        if let Some(slot) = copy.get(&mime_type).cloned() {
                            self.when_read(
                                &slot,
                                Box::new(move |state, data| {
                                    if let Some(data) = data {
                                        state.write_paste(fd, data.to_vec());
                                    }
                                }),
                            );
                        }
                    }
                    return;
                }
            }
            // text in UTF-8 whichever text type was asked for; anything
            // else by its MIME type, which X clients name the target with
            let target = if x::is_text(&mime_type) || TEXT_TYPES.contains(&mime_type.as_str()) {
                "UTF8_STRING".to_string()
            } else {
                mime_type
            };
            self.to_wayland
                .entry((which, key(&conn), target.clone()))
                .or_default()
                .push_back(fd);
            conn.request_clipboard(which, &target);
        }
    }
}

impl DataDeviceHandler for State {
    fn data_device_state(&self) -> &DataDeviceState {
        &self.data_device
    }
}

impl State {
    /// the X connection a Wayland client's drag goes out from, as for its
    /// copies (clipboard_conn): a sandboxed client's own, WX11's otherwise
    fn drag_conn(&mut self, source: &WlDataSource) -> Option<Rc<XSide>> {
        let client = source.client()?;
        let sandboxed = client
            .get_data::<ClientState>()
            .is_some_and(|c| c.sandbox.is_some());
        if sandboxed && self.confines() {
            return self.clients.get(&client.id()).map(|(c, _)| c.clone());
        }
        Some(self.x.clone())
    }

    /// the pointer moved during a Wayland client's drag. X reports the
    /// motion relative to the window the drag started in, wherever the
    /// pointer is, so look up what is under it.
    fn wl_drag_motion(&mut self, time: u32) {
        let Some(conn) = self.wl_drag.as_ref().map(|d| d.conn.clone()) else {
            return;
        };
        let Some(x::DndHit {
            x: rx,
            y: ry,
            target: hit,
        }) = conn.dnd_target_under_pointer()
        else {
            return;
        };
        // over one of our windows: Smithay shows the drag to its client
        let ours = hit.and_then(|(w, _)| self.surface_for_window(w).map(|s| (w, s)));
        let mut focus = None;
        let mut location = (rx as f64, ry as f64);
        if let Some((w, root)) = &ours {
            if let Some((lx, ly)) = conn.root_to_window(*w, rx, ry) {
                let (lx, ly) = frame::on_surface(root, (lx, ly), self.scale);
                let (s, (ox, oy)) = surface_under(root, lx, ly);
                focus = Some((s, (ox as f64, oy as f64).into()));
                location = (lx, ly);
            }
        }
        self.wl_drag_over_x(hit.filter(|_| ours.is_none()), rx, ry, time);
        let pointer = self.pointer.clone();
        pointer.motion(
            self,
            focus,
            &MotionEvent {
                location: location.into(),
                serial: SERIAL_COUNTER.next_serial(),
                time,
            },
        );
        pointer.frame(self);
    }

    /// the drag is over X window target (not ours; None: no drop target):
    /// XdndEnter, XdndPosition and XdndLeave as it moves
    fn wl_drag_over_x(&mut self, target: Option<(u32, u32)>, x: i32, y: i32, time: u32) {
        let Some(d) = self.wl_drag.as_mut() else {
            return;
        };
        // XDND before version 3 differs; we speak 3 to 5
        let target = target.filter(|&(_, version)| version >= 3);
        let old = d.target.map(|(w, _)| w);
        if let Some(w) = old.filter(|&w| Some(w) != target.map(|(t, _)| t)) {
            d.conn.dnd_source_leave(w);
            d.target = None;
        }
        let Some((w, version)) = target else {
            d.conn.flush();
            return;
        };
        if d.target.is_none() {
            // X clients ask for text by X names as well
            let mut types = d.mimes.clone();
            if d.mimes.iter().any(|m| x::is_text(m)) {
                for t in ["UTF8_STRING", "STRING", "TEXT"] {
                    if !types.iter().any(|m| m == t) {
                        types.push(t.to_string());
                    }
                }
            }
            // the target fetches the drop from XdndSelection
            d.conn.own_clipboard(Sel::Dnd);
            d.conn.dnd_source_enter(w, version, &types);
            d.target = Some((w, false));
            let held = Held {
                mimes: d.mimes.clone(),
                conn: d.conn.clone(),
                app: None,
                copy: None,
            };
            d.conn.dnd_source_position(w, x, y, time);
            d.conn.flush();
            self.wayland_selection.insert(Sel::Dnd, held);
            return;
        }
        d.conn.dnd_source_position(w, x, y, time);
        d.conn.flush();
    }

    /// the X window under the drag answered a position
    fn wl_drag_status(&mut self, conn: &Rc<XSide>, target: u32, accepted: bool) {
        let Some(d) = self.wl_drag.as_mut() else {
            return;
        };
        if !Rc::ptr_eq(&d.conn, conn) || d.target.map(|(w, _)| w) != Some(target) {
            return;
        }
        d.target = Some((target, accepted));
        // so the client can show whether a drop would be taken
        d.source
            .target(accepted.then(|| d.mimes.first().cloned()).flatten());
        if d.source.version() >= 3 {
            d.source.action(if accepted {
                DndAction::Copy
            } else {
                DndAction::empty()
            });
        }
    }

    /// A button went up during the drag. Over an X window that takes the
    /// drop, it is dropped there and the release is held back from
    /// Smithay until that window is done (true: held back).
    fn wl_drag_release(&mut self, button: u8, time: u32) -> bool {
        let Some(d) = self.wl_drag.as_mut() else {
            return false;
        };
        if d.held.is_some() {
            return true;
        }
        let Some((w, accepted)) = d.target else {
            return false;
        };
        if !accepted {
            // Smithay cancels the drag
            d.conn.dnd_source_leave(w);
            d.target = None;
            d.conn.flush();
            return false;
        }
        d.conn.dnd_source_drop(w, time);
        d.conn.flush();
        d.held = Some((button, time));
        // a target that never says it is done: the drop failed
        use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
        let source = d.source.clone();
        let added = self.handle.insert_source(
            Timer::from_duration(clipboard_stall()),
            move |_, _, state| {
                if state
                    .wl_drag
                    .as_ref()
                    .is_some_and(|d| d.source == source && d.held.is_some())
                {
                    state.wl_drag_complete(false);
                }
                TimeoutAction::Drop
            },
        );
        if let Err(e) = added {
            eprintln!("wx11: drag: {e}");
        }
        true
    }

    /// the X window the drag was dropped on is done with it (XdndFinished)
    fn wl_drag_finished(&mut self, conn: &Rc<XSide>, target: u32, accepted: bool) {
        if self.wl_drag.as_ref().is_some_and(|d| {
            Rc::ptr_eq(&d.conn, conn)
                && d.held.is_some()
                && d.target.map(|(w, _)| w) == Some(target)
        }) {
            self.wl_drag_complete(accepted);
        }
    }

    /// end a drop on an X window: tell the source how it went, then give
    /// Smithay the held-back release, which ends its grab
    fn wl_drag_complete(&mut self, accepted: bool) {
        let Some(d) = self.wl_drag.as_mut() else {
            return;
        };
        let Some((button, time)) = d.held.take() else {
            return;
        };
        if accepted && d.source.version() >= 3 {
            d.source.dnd_drop_performed();
            d.source.dnd_finished();
        }
        // dropped: no XdndLeave after that
        d.target = None;
        // Smithay sees no Wayland target and sends cancelled as well; a
        // client that got dnd_finished has destroyed the source by then
        self.pointer_button(button, false, time);
        self.wl_drag_end();
    }

    fn wl_drag_end(&mut self) {
        let Some(d) = self.wl_drag.take() else {
            return;
        };
        if let Some((w, _)) = d.target {
            d.conn.dnd_source_leave(w);
        }
        if self
            .wayland_selection
            .get(&Sel::Dnd)
            .is_some_and(|h| Rc::ptr_eq(&h.conn, &d.conn))
        {
            self.wayland_selection.remove(&Sel::Dnd);
            d.conn.disown_clipboard(Sel::Dnd);
        }
        d.conn.flush();
    }
}

/// a Wayland client's drag (see WlDrag)
impl ClientDndGrabHandler for State {
    fn started(
        &mut self,
        source: Option<WlDataSource>,
        _icon: Option<WlSurface>,
        _seat: Seat<Self>,
    ) {
        self.wl_drag_end();
        // without a source the drag stays within the client
        let Some(source) = source else {
            return;
        };
        let Some(conn) = self.drag_conn(&source) else {
            return;
        };
        let mimes = with_source_metadata(&source, |m| m.mime_types.clone()).unwrap_or_default();
        self.wl_drag = Some(WlDrag {
            source,
            conn,
            mimes,
            target: None,
            held: None,
        });
    }

    fn dropped(&mut self, _target: Option<WlSurface>, _validated: bool, _seat: Seat<Self>) {
        // a drop on an X window ends here only once it is over
        if self.wl_drag.as_ref().is_some_and(|d| d.held.is_none()) {
            self.wl_drag_end();
        }
    }
}

/// the Wayland client under an X client's drag (see XDrag)
impl ServerDndGrabHandler for State {
    fn accept(&mut self, mime_type: Option<String>, _seat: Seat<State>) {
        let Some(d) = self.x_drag.as_mut() else {
            return;
        };
        if d.accepted != mime_type && !d.dropped {
            d.accepted = mime_type;
            // XDND answers positions; the Wayland client's answer comes
            // later, so tell the source at once
            d.conn.dnd_status(d.window, d.source, d.accepted.is_some());
            d.conn.flush();
        }
    }

    /// the Wayland client takes the drop: fetch it from the X source
    fn send(&mut self, mime_type: String, fd: OwnedFd, _seat: Seat<State>) {
        let Some(d) = self.x_drag.as_ref() else {
            return;
        };
        let target = x_dnd_target(&d.types, &mime_type);
        let conn = d.conn.clone();
        self.to_wayland
            .entry((Sel::Dnd, key(&conn), target.clone()))
            .or_default()
            .push_back(fd);
        conn.request_clipboard(Sel::Dnd, &target);
        conn.flush();
    }

    fn finished(&mut self, _seat: Seat<State>) {
        self.x_drag_done(true);
    }

    fn cancelled(&mut self, _seat: Seat<State>) {
        self.x_drag_done(false);
    }
}

/// the MIME types Wayland clients are offered for an X drag's types: text
/// (if any), then each MIME type (text/uri-list for files, ...)
fn x_dnd_mimes(types: &[String]) -> Vec<String> {
    let mut mimes: Vec<String> = Vec::new();
    if types.iter().any(|t| x::is_text(t)) {
        mimes.extend(TEXT_TYPES.iter().map(|s| s.to_string()));
    }
    for t in types {
        if t.contains('/') && !mimes.contains(t) {
            mimes.push(t.clone());
        }
    }
    mimes
}

/// the X target to ask an X drag's source for, for a MIME type: itself if
/// offered, else text as UTF8_STRING (or the text type it has)
fn x_dnd_target(types: &[String], mime: &str) -> String {
    if types.iter().any(|t| t == mime) {
        return mime.to_string();
    }
    if x::is_text(mime) || TEXT_TYPES.contains(&mime) {
        if let Some(t) = [
            "UTF8_STRING",
            "text/plain;charset=utf-8",
            "TEXT",
            "STRING",
            "text/plain",
        ]
        .into_iter()
        .find(|t| types.iter().any(|x| x == t))
        {
            return t.to_string();
        }
    }
    mime.to_string()
}

impl State {
    /// an X client's drag came over one of our windows: start a drag for
    /// the Wayland clients, carrying what the X source offers
    fn x_drag_enter(&mut self, conn: &Rc<XSide>, window: u32, source: u32, types: Vec<String>) {
        self.x_drag_end_unfinished();
        let mimes = x_dnd_mimes(&types);
        if mimes.is_empty() {
            return; // nothing a Wayland client could take
        }
        self.x_drag = Some(XDrag {
            conn: conn.clone(),
            window,
            source,
            types,
            accepted: None,
            dropped: false,
        });
        let start = PointerGrabStartData {
            focus: None,
            button: 0x110, // BTN_LEFT
            location: (0.0, 0.0).into(),
        };
        let metadata = SourceMetadata {
            mime_types: mimes,
            dnd_action: DndAction::Copy,
        };
        let (dh, seat) = (self.dh.clone(), self.seat.clone());
        start_dnd(
            &dh,
            &seat,
            self,
            SERIAL_COUNTER.next_serial(),
            Some(start),
            None,
            metadata,
        );
    }

    fn x_drag_is(&self, source: u32) -> bool {
        self.x_drag
            .as_ref()
            .is_some_and(|d| d.source == source && !d.dropped)
    }

    /// the drag moved: move the Wayland pointer (the grab tells the
    /// clients), and answer
    fn x_drag_position(&mut self, window: u32, source: u32, x: i32, y: i32, time: u32) {
        if !self.x_drag_is(source) {
            return;
        }
        let Some(d) = self.x_drag.as_mut() else {
            return;
        };
        // the drag can move over another of our windows without a new
        // XdndEnter only within one X client's windows; follow it
        d.window = window;
        let conn = d.conn.clone();
        let (ox, oy) = conn.root_position(window);
        self.pointer_motion(window, (x - ox) as f64, (y - oy) as f64, time);
        if let Some(d) = self.x_drag.as_ref() {
            d.conn.dnd_status(d.window, d.source, d.accepted.is_some());
            d.conn.flush();
        }
    }

    /// the drag left our window: end the Wayland drag without a drop
    fn x_drag_leave(&mut self, source: u32) {
        if !self.x_drag_is(source) {
            return;
        }
        self.x_drag = None;
        self.end_server_drag(0);
    }

    /// dropped: the grab drops on the Wayland client under the pointer,
    /// which then asks for the data (send) and says when it is done
    /// (finished), or refuses (cancelled)
    fn x_drag_drop(&mut self, source: u32, time: u32) {
        if !self.x_drag_is(source) {
            return;
        }
        if let Some(d) = self.x_drag.as_mut() {
            d.dropped = true;
        }
        self.end_server_drag(time);
    }

    /// release the drag's grab: a drop on the client under the pointer
    /// (if it accepted), nothing otherwise
    fn end_server_drag(&mut self, time: u32) {
        let pointer = self.pointer.clone();
        // not a drop (left, or given up): no client is under it
        if self.x_drag.as_ref().is_none_or(|d| !d.dropped) {
            pointer.motion(
                self,
                None,
                &MotionEvent {
                    location: (0.0, 0.0).into(),
                    serial: SERIAL_COUNTER.next_serial(),
                    time,
                },
            );
        }
        pointer.button(
            self,
            &ButtonEvent {
                serial: SERIAL_COUNTER.next_serial(),
                time,
                button: 0x110,
                state: ButtonState::Released,
            },
        );
        pointer.frame(self);
    }

    /// the drop is over: tell the X source whether it was taken
    fn x_drag_done(&mut self, taken: bool) {
        if let Some(d) = self.x_drag.take_if(|d| d.dropped) {
            d.conn.dnd_finished(d.window, d.source, taken);
            d.conn.flush();
        }
    }

    /// a new drag while the last drop is still waiting for its client:
    /// that one is given up
    fn x_drag_end_unfinished(&mut self) {
        if let Some(d) = self.x_drag.take() {
            if d.dropped {
                d.conn.dnd_finished(d.window, d.source, false);
                d.conn.flush();
            } else {
                self.end_server_drag(0);
            }
        }
    }
}

impl BufferHandler for State {
    /// a dma-buf's pixmaps go with it
    fn buffer_destroyed(&mut self, buffer: &WlBuffer) {
        let id = buffer.id();
        let gone: Vec<_> = self
            .pixmaps
            .keys()
            .filter(|(b, _)| *b == id)
            .cloned()
            .collect();
        for key in gone {
            let (conn, pixmap) = self.pixmaps.remove(&key).unwrap();
            self.presented.remove(&(key.1, pixmap));
            for t in self.toplevels.values_mut() {
                if t.pixmap == Some(pixmap)
                    && t.x.as_ref().map(|c| Rc::as_ptr(c) as usize) == Some(key.1)
                {
                    t.pixmap = None;
                }
            }
            if let Some(conn) = conn.upgrade() {
                conn.free_pixmap(pixmap);
            }
        }
    }
}

impl DmabufHandler for State {
    fn dmabuf_state(&mut self) -> &mut DmabufState {
        &mut self.dmabuf_state
    }

    /// a client made a dma-buf buffer: it is taken if the X server can
    /// make a pixmap of it
    fn dmabuf_imported(
        &mut self,
        _global: &DmabufGlobal,
        dmabuf: Dmabuf,
        notifier: ImportNotifier,
    ) {
        let pixmap = dmabuf_depth(&dmabuf).and_then(|d| import_dmabuf(&self.x, &dmabuf, d));
        match pixmap {
            Some(p) => {
                self.x.free_pixmap(p);
                let _ = notifier.successful::<State>();
            }
            None => notifier.failed(),
        }
    }
}

impl ShmHandler for State {
    fn shm_state(&self) -> &ShmState {
        &self.shm
    }
}

impl XdgShellHandler for State {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        let id = surface.wl_surface().id();
        self.output.enter(surface.wl_surface());
        self.toplevels.insert(
            id,
            Toplevel {
                surface,
                window: None,
                size: (0, 0),
                x_size: (0, 0),
                pixels: Vec::new(),
                pixmap: None,
                pixmap_at: (0, 0),
                x: None,
                place: None,
                look: Look::default(),
                takes: None,
                resized: None,
                unsettled: false,
                chose: false,
            },
        );
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        let id = surface.wl_surface().id();
        if self.keyboard.current_focus().as_ref() == Some(surface.wl_surface()) {
            let keyboard = self.keyboard.clone();
            keyboard.set_focus(self, None, SERIAL_COUNTER.next_serial());
        }
        self.hide(&id);
        self.toplevels.remove(&id);
    }

    fn title_changed(&mut self, surface: ToplevelSurface) {
        let title = with_states(surface.wl_surface(), |states| {
            let d = states
                .data_map
                .get::<XdgToplevelSurfaceData>()
                .unwrap()
                .lock()
                .unwrap();
            d.title.clone().unwrap_or_default()
        });
        // (on the connection that makes the window: another one's request
        // could come before that)
        if let Some((conn, win)) = self.x_window(&surface) {
            conn.set_title(win, &title);
        }
    }

    fn app_id_changed(&mut self, surface: ToplevelSurface) {
        let app_id = with_states(surface.wl_surface(), |states| {
            let d = states
                .data_map
                .get::<XdgToplevelSurfaceData>()
                .unwrap()
                .lock()
                .unwrap();
            d.app_id.clone().unwrap_or_default()
        });
        if let Some((conn, win)) = self.x_window(&surface) {
            conn.set_app_id(win, &app_id);
        }
    }

    fn parent_changed(&mut self, surface: ToplevelSurface) {
        self.set_x_parent(&surface);
    }

    fn maximize_request(&mut self, surface: ToplevelSurface) {
        self.ask_state(&surface, xdg_toplevel::State::Maximized, true);
    }

    fn unmaximize_request(&mut self, surface: ToplevelSurface) {
        self.ask_state(&surface, xdg_toplevel::State::Maximized, false);
    }

    fn fullscreen_request(&mut self, surface: ToplevelSurface, _output: Option<WlOutput>) {
        self.ask_state(&surface, xdg_toplevel::State::Fullscreen, true);
    }

    fn unfullscreen_request(&mut self, surface: ToplevelSurface) {
        self.ask_state(&surface, xdg_toplevel::State::Fullscreen, false);
    }

    fn minimize_request(&mut self, surface: ToplevelSurface) {
        if let Some((conn, win)) = self.x_window(&surface) {
            conn.minimize(win);
        }
    }

    fn move_request(&mut self, surface: ToplevelSurface, _seat: WlSeat, _serial: Serial) {
        self.move_by_pointer(&surface, 8);
    }

    fn resize_request(
        &mut self,
        surface: ToplevelSurface,
        _seat: WlSeat,
        _serial: Serial,
        edges: xdg_toplevel::ResizeEdge,
    ) {
        use xdg_toplevel::ResizeEdge as E;
        // _NET_WM_MOVERESIZE counts clockwise from the top left
        let direction = match edges {
            E::TopLeft => 0,
            E::Top => 1,
            E::TopRight => 2,
            E::Right => 3,
            E::BottomRight => 4,
            E::Bottom => 5,
            E::BottomLeft => 6,
            E::Left => 7,
            _ => return,
        };
        self.move_by_pointer(&surface, direction);
    }

    fn new_popup(&mut self, surface: PopupSurface, positioner: PositionerState) {
        let geometry = self.place_popup(&surface, positioner);
        surface.with_pending_state(|s| s.geometry = geometry);
        self.output.enter(surface.wl_surface());
        let id = surface.wl_surface().id();
        self.popups.insert(
            id,
            Popup {
                surface,
                window: None,
                size: (0, 0),
                pixels: Vec::new(),
                x: None,
                grabbed: false,
                place: None,
                takes: None,
            },
        );
    }

    fn grab(&mut self, surface: PopupSurface, _seat: WlSeat, _serial: Serial) {
        let id = surface.wl_surface().id();
        let Some(popup) = self.popups.get_mut(&id) else {
            return;
        };
        popup.grabbed = true;
        if let (Some(win), Some(conn)) = (popup.window, &popup.x) {
            conn.grab_pointer(win);
        }
        // a grabbing popup (a menu) gets the keyboard
        let keyboard = self.keyboard.clone();
        keyboard.set_focus(
            self,
            Some(surface.wl_surface().clone()),
            SERIAL_COUNTER.next_serial(),
        );
    }

    fn reposition_request(
        &mut self,
        surface: PopupSurface,
        positioner: PositionerState,
        token: u32,
    ) {
        let geometry = self.place_popup(&surface, positioner);
        surface.with_pending_state(|s| {
            s.geometry = geometry;
            s.positioner = positioner;
        });
        surface.send_repositioned(token);
        let _ = surface.send_configure();
    }

    fn popup_destroyed(&mut self, surface: PopupSurface) {
        let id = surface.wl_surface().id();
        let had_keyboard = self.keyboard.current_focus().as_ref() == Some(surface.wl_surface());
        let back_to = self.root_toplevel(surface.wl_surface());
        self.hide_popup(&id);
        self.popups.remove(&id);
        if had_keyboard {
            let keyboard = self.keyboard.clone();
            keyboard.set_focus(self, back_to, SERIAL_COUNTER.next_serial());
        }
    }
}

// wl_compositor and wl_shm: see guard.rs
delegate_dmabuf!(State);
delegate_xdg_shell!(State);
delegate_output!(State);

impl OutputHandler for State {}
delegate_data_device!(State);
delegate_primary_selection!(State);
delegate_security_context!(State);

impl SecurityContextHandler for State {
    /// a sandbox made a listener for an application: its clients are
    /// marked, and get their X connection on --sandbox-display
    fn context_created(&mut self, source: SecurityContextListenerSource, context: SecurityContext) {
        let added = self.handle.insert_source(source, move |stream, _, state| {
            let added = ClientState::new(&stream, Some(context.clone()))
                .and_then(|data| state.dh.insert_client(stream, Arc::new(data)));
            if let Err(e) = added {
                eprintln!("wx11: cannot add a sandboxed client: {e}");
            }
        });
        if let Err(e) = added {
            eprintln!("wx11: security context: {e}");
        }
    }
}

/// How many sockets to try; as many as libwayland does for wayland-N.
const SOCKET_NAMES: u32 = 32;

/// The first free wx11-N. Not wayland-N: programs look for wayland-0 even
/// without WAYLAND_DISPLAY, and would take the X11 session for a Wayland one.
fn first_free_socket() -> Result<ListeningSocketSource, BindError> {
    for n in 0..SOCKET_NAMES {
        match ListeningSocketSource::with_name(&format!("wx11-{n}")) {
            Err(BindError::AlreadyInUse) => continue,
            other => return other,
        }
    }
    Err(BindError::AlreadyInUse)
}

fn usage() -> ! {
    eprintln!(
        "usage: wx11 [--display DISPLAY] [--socket NAME] [--sandbox-display DISPLAY]\n\
         [--sandbox-per-app [--sandbox-grant CAP,...]] [--scale N]\n\
         \n\
         Shows the windows of Wayland applications as X11 windows on the X\n\
         server DISPLAY (default: $DISPLAY). Listens on the Wayland socket NAME\n\
         in $XDG_RUNTIME_DIR (default: the first free wx11-N) and prints\n\
         WAYLAND_DISPLAY=NAME once it accepts clients. Each Wayland client gets\n\
         an X connection of its own; clients of a sandbox (wp_security_context_v1)\n\
         connect to the sandbox display instead, e.g. an XPrism namespace socket,\n\
         or with --sandbox-per-app get a namespace for each application.\n\
         --scale shows everything N times as large (0.5 to 8, e.g. 1.5);\n\
         by default that follows the desktop's Xft.dpi."
    );
    std::process::exit(2);
}

fn main() {
    let mut display_name: Option<String> = None;
    let mut socket_name: Option<String> = None;
    let mut sandbox_display: Option<String> = None;
    let mut per_app = false;
    let mut scale: Option<f64> = None;
    let mut sandbox_grants: Option<String> = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--display" | "-d" => display_name = Some(args.next().unwrap_or_else(|| usage())),
            "--socket" | "-s" => socket_name = Some(args.next().unwrap_or_else(|| usage())),
            "--sandbox-display" => sandbox_display = Some(args.next().unwrap_or_else(|| usage())),
            "--scale" => {
                let n = args.next().and_then(|a| scale::parse(&a));
                scale = Some(n.unwrap_or_else(|| usage()));
            }
            "--sandbox-per-app" => per_app = true,
            "--sandbox-grant" => sandbox_grants = Some(args.next().unwrap_or_else(|| usage())),
            "--help" | "-h" => usage(),
            _ => usage(),
        }
    }

    if per_app && sandbox_display.is_some() || !per_app && sandbox_grants.is_some() {
        usage();
    }

    let x = match XSide::connect(display_name.as_deref(), true, None) {
        Ok(x) => Rc::new(x),
        Err(e) => {
            eprintln!(
                "wx11: cannot connect to X server {}: {e}",
                display_name
                    .clone()
                    .or_else(|| std::env::var("DISPLAY").ok())
                    .unwrap_or_else(|| "(DISPLAY unset)".into())
            );
            std::process::exit(1);
        }
    };

    let follow_dpi = scale.is_none();
    let scale = scale.unwrap_or_else(|| scale::from_dpi(x.xft_dpi().unwrap_or(96.0)));

    let mut event_loop: EventLoop<State> = EventLoop::try_new().expect("event loop");
    let display: Display<State> = Display::new().expect("wayland display");
    let dh = display.handle();

    let socket = match socket_name {
        Some(name) => ListeningSocketSource::with_name(&name),
        None => first_free_socket(),
    };
    let socket = match socket {
        Ok(s) => s,
        Err(e) => {
            eprintln!("wx11: cannot create the Wayland socket: {e} (is XDG_RUNTIME_DIR set?)");
            std::process::exit(1);
        }
    };
    let name = socket.socket_name().to_string_lossy().into_owned();
    let handle = event_loop.handle();
    handle
        .insert_source(socket, |stream, _, state| {
            let added = ClientState::new(&stream, None)
                .and_then(|data| state.dh.insert_client(stream, Arc::new(data)));
            if let Err(e) = added {
                eprintln!("wx11: cannot add a client: {e}");
            }
        })
        .expect("socket source");
    handle
        .insert_source(
            Generic::new(display, Interest::READ, Mode::Level),
            |_, display, state| {
                // SAFETY: the display is not dropped while the loop runs
                unsafe {
                    display.get_mut().dispatch_clients(state).expect("dispatch");
                }
                Ok(PostAction::Continue)
            },
        )
        .expect("display source");
    handle
        .insert_source(
            Generic::new(x.fd(), Interest::READ, Mode::Level),
            |_, _, state| {
                state.handle_x_events();
                Ok(PostAction::Continue)
            },
        )
        .expect("X source");

    let mut seat_state = SeatState::new();
    let mut seat = seat_state.new_wl_seat(&dh, "seat0");
    let layout = x.keyboard_layout();
    let options = (!layout.options.is_empty()).then(|| layout.options.clone());
    let xkb = XkbConfig {
        rules: &layout.rules,
        model: &layout.model,
        layout: &layout.layout,
        variant: &layout.variant,
        options,
    };
    // the X server's layout; xkbcommon's defaults if it cannot be compiled
    let keyboard = seat
        .add_keyboard(xkb, 600, 25)
        .or_else(|e| {
            eprintln!("wx11: keyboard layout {layout:?}: {e}; using the default layout");
            seat.add_keyboard(XkbConfig::default(), 600, 25)
        })
        .expect("keyboard");
    let pointer = seat.add_pointer();
    let touch = x.has_touchscreen().then(|| touch::add_touch(&mut seat));
    // one output: the X screen. X decides where windows go, so its
    // position is 0,0 and its size the root window's; 60 Hz is a guess
    // that clients only use for pacing hints.
    dh.create_global::<State, ZwpTextInputManagerV3, _>(1, ());
    let output_manager = OutputManagerState::new_with_xdg_output::<State>(&dh);
    let output = Output::new(
        "X-0".into(),
        PhysicalProperties {
            size: x.screen_mm().into(),
            subpixel: Subpixel::Unknown,
            make: "XPrism".into(),
            model: "X screen".into(),
        },
    );
    let _ = output.create_global::<State>(&dh);
    let mode = OutputMode {
        size: x.screen_size().into(),
        refresh: 60_000,
    };
    output.change_current_state(
        Some(mode),
        Some(smithay::utils::Transform::Normal),
        Some(Scale::Fractional(scale)),
        Some((0, 0).into()),
    );
    output.set_preferred(mode);
    let mut state = State {
        scale,
        follow_dpi,
        _fractional_scale: FractionalScaleManagerState::new::<State>(&dh),
        _viewporter: ViewporterState::new::<State>(&dh),
        output,
        _output_manager: output_manager,
        seat_state,
        seat,
        data_device: DataDeviceState::new::<State>(&dh),
        handle: event_loop.handle(),
        wayland_selection: HashMap::new(),
        x_offer: HashMap::new(),
        x_drag: None,
        wl_drag: None,
        dmabuf_state: DmabufState::new(),
        _dmabuf_global: None,
        pixmaps: HashMap::new(),
        presented: HashMap::new(),
        present_serial: 0,
        lock: None,
        idle: idle::Idle::default(),
        im: im::Im::default(),
        _idle_inhibit: IdleInhibitManagerState::new::<State>(&dh),
        lock_refused: None,
        last_motion: None,
        _pointer_constraints: PointerConstraintsState::new::<State>(&dh),
        _relative_pointer: RelativePointerManagerState::new::<State>(&dh),
        to_wayland: HashMap::new(),
        primary_selection: PrimarySelectionState::new::<State>(&dh),
        keyboard,
        pointer,
        touch,
        touch_clients: HashMap::new(),
        contacts: HashMap::new(),
        cursor: CursorImageStatus::default_named(),
        cursor_window: None,
        button: 0,
        compositor: CompositorState::new::<State>(&dh),
        shm: ShmState::new::<State>(&dh, vec![]),
        xdg: XdgShellState::new::<State>(&dh),
        _xdg_decoration: XdgDecorationState::new::<State>(&dh),
        kde_decoration: KdeDecorationState::new::<State>(&dh, KdeDecorationMode::Server),
        // only clients outside a sandbox may create security contexts
        security_context: SecurityContextState::new::<State, _>(&dh, |client| {
            client
                .get_data::<ClientState>()
                .is_none_or(|c| c.sandbox.is_none())
        }),
        dh,
        x,
        clients: HashMap::new(),
        display_name,
        sandbox_display,
        sandbox_warned: false,
        per_app,
        sandbox_grants,
        namespaces: HashMap::new(),
        toplevels: HashMap::new(),
        popups: HashMap::new(),
        start: Instant::now(),
    };

    // dma-buf buffers, where the X server can take them (DRI3, Present)
    let formats = dmabuf_formats(&state.x);
    if !formats.is_empty() {
        let global = state
            .dmabuf_state
            .create_global::<State>(&state.dh, formats);
        state._dmabuf_global = Some(global);
    }

    println!("WAYLAND_DISPLAY={name}");
    use std::io::Write;
    let _ = std::io::stdout().flush();

    loop {
        if let Err(e) = event_loop.dispatch(Some(Duration::from_millis(100)), &mut state) {
            eprintln!("wx11: {e}");
            break;
        }
        // events x11rb read while waiting for a reply
        state.handle_x_events();
        state.settle();
        state.update_lock();
        state.update_idle();
        state.update_im();
        let _ = state.dh.flush_clients();
        state.drop_gone_clients();
        if !state.flush_x() {
            eprintln!("wx11: lost the X server");
            break;
        }
    }
}
