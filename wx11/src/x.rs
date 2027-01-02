// SPDX-License-Identifier: MIT
//
// The X side of WX11: one X window per Wayland toplevel.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::os::fd::{AsFd, OwnedFd};

use x11rb::connection::{Connection, RequestConnection};
use x11rb::properties::WmSizeHints;
use x11rb::protocol::screensaver::ConnectionExt as _;
use x11rb::protocol::shape::SK;
use x11rb::protocol::xfixes::{ConnectionExt as _, SelectionEventMask};
use x11rb::protocol::xinput::{self, ConnectionExt as _, XIEventMask};
use x11rb::protocol::xproto::{
    AtomEnum, ChangeWindowAttributesAux, ClientMessageEvent, ColormapAlloc, ConfigureWindowAux,
    ConnectionExt, CreateGCAux, CreateWindowAux, EventMask, GrabMode, GrabStatus, Gravity,
    ImageFormat, NotifyDetail, NotifyMode, PropMode, Property, Rectangle, VisualClass, WindowClass,
};
use x11rb::protocol::xproto::{SelectionNotifyEvent, SELECTION_NOTIFY_EVENT};
use x11rb::protocol::Event as XEvent;
use x11rb::rust_connection::{DefaultStream, RustConnection};
use x11rb::wrapper::ConnectionExt as _;
use x11rb_protocol::parse_display::parse_display;
use x11rb_protocol::xauth::get_auth;

use crate::frame::{Look, Pixels, Takes};

/// more atoms than any window manager lists in _NET_SUPPORTED
const MAX_SUPPORTED: u32 = 4096;

/// X places are 16 bits wide
fn offset(v: i32) -> i16 {
    v.clamp(i16::MIN.into(), i16::MAX.into()) as i16
}

/// what an input method's X events say
pub enum ImEvent {
    /// its window for messages
    Connected(u32),
    /// a part of a message; true: more follows
    Part(Vec<u8>, bool),
    /// a message is in this property
    Message(u32),
    Destroyed(u32),
}

pub enum Event {
    /// the window manager asks to close the window (WM_DELETE_WINDOW)
    Close(u32),
    /// X lost (part of) the window's contents
    Expose(u32),
    /// the window's size changed
    Resized(u32, u32, u32),
    /// the window got (true) or lost the keyboard focus
    Focus(u32, bool),
    /// a key went down or up: the event as it came (its second byte is the
    /// X keycode, which is the xkb keycode)
    Key(u32, [u8; 32]),
    /// the pointer entered the window, at x, y
    Enter(u32, f64, f64, u32),
    /// the pointer left the window
    Leave(u32, u32),
    /// the pointer moved to x, y in the window
    Motion(u32, f64, f64, u32),
    /// the pointer moved to x, y in the window it is locked in
    LockedMotion(f64, f64),
    /// while the pointer is locked: how the mouse moved, accelerated and
    /// as the device said; time
    RawMotion((f64, f64), (f64, f64), u32),
    TouchDown(u32, u32, f64, f64, u32),
    TouchMotion(u32, u32, f64, f64, u32),
    TouchUp(u32, u32, u32),
    TouchDevicesChanged,
    /// another X client owns CLIPBOARD now (None: nobody does)
    ClipboardOwner(Sel, Option<u32>),
    /// an X client asks for our CLIPBOARD (we own it for a Wayland client)
    ClipboardRequest(SelectionRequest),
    /// the X clipboard we asked for, in the target (an X atom name or a
    /// MIME type) we asked for it as (None: refused)
    ClipboardData(Sel, String, Option<Vec<u8>>),
    /// the types the X owner of a selection offers (its TARGETS, as atom
    /// names), after request_targets (None: it did not say)
    ClipboardTargets(Sel, Option<Vec<String>>),
    /// another X client took a selection we owned (SelectionClear)
    ClipboardLost(Sel),
    /// an X pointer button went down (true) or up, at x, y in the window
    Button(u32, u8, bool, f64, f64, u32),
    /// an X client drags something over one of our windows (XdndEnter):
    /// the window, the source window and the types it offers (atom names)
    DndEnter(u32, u32, Vec<String>),
    /// the drag moved to x, y on the root window (XdndPosition)
    DndPosition(u32, u32, i32, i32, u32),
    /// the drag from the source window left our window (XdndLeave)
    DndLeave(u32),
    /// it was dropped on our window, at a time (XdndDrop)
    DndDrop(u32, u32),
    /// an X window a Wayland client drags over answered: whether it
    /// takes the drop (XdndStatus to our source window)
    DndTargetStatus(u32, bool),
    /// an X window a Wayland client dropped on is done with the drop:
    /// whether it took it (XdndFinished to our source window)
    DndTargetFinished(u32, bool),
    /// the window manager changed _NET_WM_STATE: maximized, fullscreen
    State(u32, bool, bool),
    /// about the input method (xim.rs)
    Im(ImEvent),
    /// the list of input methods changed
    ImServersChanged,
    /// the X resources (RESOURCE_MANAGER on the root window) changed
    ResourcesChanged,
    /// the window manager says something else about itself
    WmChanged,
    /// the X server is done with a presented pixmap (PresentIdleNotify)
    PresentIdle(u32),
}

/// an axis of a pointer that says where it is, not how it moved
struct Absolute {
    range: f64,
    last: Option<f64>,
}

fn xi2_button(b: &xinput::ButtonPressEvent, pressed: bool) -> Event {
    Event::Button(
        b.event,
        b.detail as u8,
        pressed,
        f64::from(b.event_x) / 65536.0,
        f64::from(b.event_y) / 65536.0,
        b.time,
    )
}

fn fp3232(v: &xinput::Fp3232) -> f64 {
    f64::from(v.integral) + f64::from(v.frac) / 4294967296.0
}

/// the selections WX11 bridges: CLIPBOARD (copy and paste) and PRIMARY
/// (select, then middle-click)
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Sel {
    Clipboard,
    Primary,
    /// what an X client drags (XdndSelection)
    Dnd,
}

/// what an X client asked of the clipboard WX11 owns
pub struct SelectionRequest {
    pub which: Sel,
    requestor: u32,
    selection: u32,
    target: u32,
    property: u32,
    time: u32,
}

/// the kinds of clipboard data X clients ask for
pub enum ClipboardTarget {
    /// the list of targets
    Targets,
    /// text as UTF-8 (UTF8_STRING, TEXT)
    Utf8,
    /// text as Latin-1 (STRING)
    Latin1,
    /// another type, by its name: a MIME type such as image/png, which
    /// is what X clients name non-text targets with
    Named(String),
    /// something WX11 does not offer (a target without a name)
    Other,
}

/// an INCR transfer coming in: the selection, the target asked for and
/// the data so far
type Incoming = (Sel, String, Vec<u8>);

/// a large answer to an X client, given in chunks (ICCCM 2.7.2, INCR):
/// the next chunk goes when the client deletes the property
struct Outgoing {
    type_: u32,
    data: Vec<u8>,
    off: usize,
    started: std::time::Instant,
}

/// the keyboard layout the X server uses (_XKB_RULES_NAMES), for the
/// Wayland keymap: rules, model, layout, variant, options
#[derive(Default, Debug)]
pub struct KeyboardLayout {
    pub rules: String,
    pub model: String,
    pub layout: String,
    pub variant: String,
    pub options: String,
}

/// connect to the X socket at path with the credentials of auth_display:
/// x11rb could not tell which display's XAUTHORITY entry a bare socket
/// path needs (the socket decides the namespace, the cookie admission)
fn connect_path(
    path: &str,
    auth_display: Option<&str>,
) -> Result<RustConnection, Box<dyn std::error::Error>> {
    let stream = std::os::unix::net::UnixStream::connect(path)?;
    let (stream, (family, address)) = DefaultStream::from_unix_stream(stream)?;
    let display = parse_display(auth_display)?.display;
    let (name, data) = get_auth(family, &address, display)?.unwrap_or_default();
    Ok(RustConnection::connect_to_stream_with_auth_info(
        stream, 0, name, data,
    )?)
}

pub struct XSide {
    /// XInput 2.2: touch, and raw motion for a locked pointer
    touch: bool,
    /// by device: how to read raw events of the ones with absolute axes
    absolute: RefCell<HashMap<u16, [Option<Absolute>; 2]>>,
    conn: RustConnection,
    /// the X server has closed the connection, or is gone
    lost: Cell<bool>,
    /// XFixes: the shape of windows for input
    regions: bool,
    /// new windows, until they are mapped
    unmapped: RefCell<HashSet<u32>>,
    /// takes_shadows(), once asked
    shadows: Cell<Option<bool>>,
    /// DRI3 1.2 and Present 1.2: dma-buf buffers become pixmaps, shown
    /// with PresentPixmap
    gpu: bool,
    root: u32,
    depth: u8,
    visual: u32,
    /// a 32-bit TrueColor visual with alpha, a colormap and a GC for it,
    /// for Wayland buffers with alpha (argb8888); a GC only draws on
    /// drawables of its own depth
    argb: Option<(u32, u32, u32)>,
    /// the windows created with the ARGB visual
    deep: RefCell<HashSet<u32>>,
    gc: u32,
    wm_protocols: u32,
    wm_delete_window: u32,
    net_wm_name: u32,
    net_wm_pid: u32,
    utf8_string: u32,
    xkb_rules_names: u32,
    clipboard: u32,
    targets: u32,
    text: u32,
    wx11_selection: u32,
    wx11_primary: u32,
    xdnd: Xdnd,
    xim: XimAtoms,
    /// an InputOnly window that owns and requests selections
    sel_win: u32,
    incr: u32,
    /// INCR transfers coming in (ICCCM 2.7.2): by property, the selection
    /// and the chunks so far
    incoming: RefCell<HashMap<u32, Incoming>>,
    /// INCR transfers going out: by requestor window and property
    outgoing: RefCell<HashMap<(u32, u32), Outgoing>>,
    /// atoms by name and names by atom, as interned so far
    atoms: RefCell<HashMap<String, u32>>,
    names: RefCell<HashMap<u32, String>>,
    /// the target each answer property of sel_win was asked for in
    asked: RefCell<HashMap<u32, String>>,
}

/// the atoms of the X input method protocol's transport
struct XimAtoms {
    servers: u32,
    xconnect: u32,
    protocol: u32,
    more: u32,
}

/// the atoms of the XDND protocol (drag and drop between X clients,
/// https://freedesktop.org/wiki/Specifications/XDND/), version 5
struct Xdnd {
    aware: u32,
    enter: u32,
    position: u32,
    status: u32,
    leave: u32,
    drop: u32,
    finished: u32,
    selection: u32,
    type_list: u32,
    action_copy: u32,
}

/// what is under the pointer during a drag: its root position, and the
/// innermost window there that takes drops, with its XDND version
pub struct DndHit {
    pub x: i32,
    pub y: i32,
    pub target: Option<(u32, u32)>,
}

/// the XDND version WX11 speaks
const XDND_VERSION: u32 = 5;

/// largest property WX11 writes in one request; more goes by INCR.
/// WX11_MAX_PROPERTY (bytes) lowers it, for tests.
fn max_property(conn: &RustConnection) -> usize {
    let limit = conn.maximum_request_bytes().saturating_sub(1024).max(4096);
    std::env::var("WX11_MAX_PROPERTY")
        .ok()
        .and_then(|v| v.parse().ok())
        .map_or(limit, |v: usize| v.clamp(1, limit))
}

/// most a pasted X selection may hold; a larger one is cut off
const MAX_INCOMING: usize = 64 << 20;

impl XSide {
    /// connect to display (a display name or a socket path); with
    /// watch_clipboard, watch the CLIPBOARD owner (WX11's own connection).
    /// A socket path (an XPrism namespace socket) gets the credentials of
    /// auth_display, the display it belongs to.
    pub fn connect(
        display: Option<&str>,
        watch_clipboard: bool,
        auth_display: Option<&str>,
    ) -> Result<XSide, Box<dyn std::error::Error>> {
        let (conn, screen_num) = match display {
            Some(path) if path.starts_with('/') => (connect_path(path, auth_display)?, 0),
            _ => RustConnection::connect(display)?,
        };
        let screen = &conn.setup().roots[screen_num];
        let (root, depth, visual) = (screen.root, screen.root_depth, screen.root_visual);
        let argb_visual = screen
            .allowed_depths
            .iter()
            .filter(|d| d.depth == 32)
            .flat_map(|d| d.visuals.iter())
            .find(|v| v.class == VisualClass::TRUE_COLOR)
            .map(|v| v.visual_id);
        let atom = |name: &str| -> Result<u32, Box<dyn std::error::Error>> {
            Ok(conn.intern_atom(false, name.as_bytes())?.reply()?.atom)
        };
        let wm_protocols = atom("WM_PROTOCOLS")?;
        let wm_delete_window = atom("WM_DELETE_WINDOW")?;
        let net_wm_name = atom("_NET_WM_NAME")?;
        let net_wm_pid = atom("_NET_WM_PID")?;
        let utf8_string = atom("UTF8_STRING")?;
        let xkb_rules_names = atom("_XKB_RULES_NAMES")?;
        let clipboard = atom("CLIPBOARD")?;
        let targets = atom("TARGETS")?;
        let text = atom("TEXT")?;
        let wx11_selection = atom("WX11_SELECTION")?;
        let wx11_primary = atom("WX11_PRIMARY")?;
        let incr = atom("INCR")?;
        let xim = XimAtoms {
            servers: atom("XIM_SERVERS")?,
            xconnect: atom("_XIM_XCONNECT")?,
            protocol: atom("_XIM_PROTOCOL")?,
            more: atom("_XIM_MOREDATA")?,
        };
        let xdnd = Xdnd {
            aware: atom("XdndAware")?,
            enter: atom("XdndEnter")?,
            position: atom("XdndPosition")?,
            status: atom("XdndStatus")?,
            leave: atom("XdndLeave")?,
            drop: atom("XdndDrop")?,
            finished: atom("XdndFinished")?,
            selection: atom("XdndSelection")?,
            type_list: atom("XdndTypeList")?,
            action_copy: atom("XdndActionCopy")?,
        };
        let gc = conn.generate_id()?;
        conn.create_gc(gc, root, &CreateGCAux::new())?;
        let argb = match argb_visual {
            Some(v) => {
                let cmap = conn.generate_id()?;
                conn.create_colormap(ColormapAlloc::NONE, cmap, root, v)?;
                let pixmap = conn.generate_id()?;
                conn.create_pixmap(32, pixmap, root, 1, 1)?;
                let gc32 = conn.generate_id()?;
                conn.create_gc(gc32, pixmap, &CreateGCAux::new())?;
                conn.free_pixmap(pixmap)?;
                Some((v, cmap, gc32))
            }
            None => None,
        };
        let sel_win = conn.generate_id()?;
        conn.create_window(
            0,
            sel_win,
            root,
            -1,
            -1,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            0,
            // the chunks of INCR transfers arrive as property changes
            &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        )?;
        // (each connection has to ask for the version it uses)
        let xfixes = conn
            .xfixes_query_version(5, 0)
            .map_err(Into::into)
            .and_then(|cookie| cookie.reply());
        let regions = xfixes.is_ok();
        // hear about every change of the CLIPBOARD and PRIMARY owners
        if watch_clipboard {
            xfixes?;
            for selection in [clipboard, AtomEnum::PRIMARY.into()] {
                conn.xfixes_select_selection_input(
                    sel_win,
                    selection,
                    SelectionEventMask::SET_SELECTION_OWNER
                        | SelectionEventMask::SELECTION_WINDOW_DESTROY
                        | SelectionEventMask::SELECTION_CLIENT_CLOSE,
                )?;
            }
        }
        let gpu = Self::has_dri3_present(&conn);
        if watch_clipboard {
            // WX11's own connection: the desktop's scale (Xft.dpi)
            let mask = ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE);
            conn.change_window_attributes(root, &mask)?;
        }
        let touch = conn
            .xinput_xi_query_version(2, 2)
            .ok()
            .and_then(|cookie| cookie.reply().ok())
            .is_some_and(|version| (version.major_version, version.minor_version) >= (2, 2));
        if touch && watch_clipboard {
            let _ = conn.xinput_xi_select_events(
                root,
                &[xinput::EventMask {
                    deviceid: xinput::Device::ALL.into(),
                    mask: vec![XIEventMask::HIERARCHY],
                }],
            );
        }
        Ok(XSide {
            lost: Cell::new(false),
            regions,
            unmapped: RefCell::new(HashSet::new()),
            shadows: Cell::new(None),
            touch,
            absolute: RefCell::default(),
            gpu,
            conn,
            root,
            depth,
            visual,
            argb,
            deep: RefCell::new(HashSet::new()),
            gc,
            wm_protocols,
            wm_delete_window,
            net_wm_name,
            net_wm_pid,
            utf8_string,
            xkb_rules_names,
            clipboard,
            targets,
            text,
            wx11_selection,
            wx11_primary,
            xdnd,
            xim,
            sel_win,
            incr,
            incoming: RefCell::new(HashMap::new()),
            outgoing: RefCell::new(HashMap::new()),
            atoms: RefCell::new(HashMap::new()),
            names: RefCell::new(HashMap::new()),
            asked: RefCell::new(HashMap::new()),
        })
    }

    /// the window this connection owns and requests selections with
    /// DRI3 1.2 (PixmapFromBuffers with modifiers) and Present 1.2; an
    /// XPrism namespace may hide them from a confined client
    fn has_dri3_present(conn: &RustConnection) -> bool {
        use x11rb::protocol::{dri3, present};
        let has = |name| conn.extension_information(name).ok().flatten().is_some();
        if !has(dri3::X11_EXTENSION_NAME) || !has(present::X11_EXTENSION_NAME) {
            return false;
        }
        let dri3 = dri3::ConnectionExt::dri3_query_version(conn, 1, 2)
            .ok()
            .and_then(|c| c.reply().ok())
            .is_some_and(|r| (r.major_version, r.minor_version) >= (1, 2));
        let present = present::ConnectionExt::present_query_version(conn, 1, 2)
            .ok()
            .and_then(|c| c.reply().ok())
            .is_some_and(|r| (r.major_version, r.minor_version) >= (1, 2));
        dri3 && present
    }

    /// whether win was made with the ARGB visual (depth 32)
    pub fn is_deep(&self, win: u32) -> bool {
        self.deep.borrow().contains(&win)
    }

    /// whether dma-buf buffers can be shown through this connection
    pub fn has_gpu(&self) -> bool {
        self.gpu
    }

    /// The format modifiers the X server takes for pixmaps of depth (24:
    /// xrgb8888, 32: argb8888) at 32 bits per pixel; empty if it names
    /// none (then only the implicit modifier), None without DRI3 or
    /// without an ARGB visual for 32.
    pub fn dmabuf_modifiers(&self, depth: u8) -> Option<Vec<u64>> {
        use x11rb::protocol::dri3::ConnectionExt as _;
        if !self.gpu || (depth == 32 && self.argb.is_none()) {
            return None;
        }
        let r = self
            .conn
            .dri3_get_supported_modifiers(self.root, depth, 32)
            .ok()?
            .reply()
            .ok()?;
        let mut mods = r.window_modifiers;
        for m in r.screen_modifiers {
            if !mods.contains(&m) {
                mods.push(m);
            }
        }
        Some(mods)
    }

    /// A pixmap of depth (24 or 32) over a client's dma-buf: planes are
    /// (fd, stride, offset). None if the X server refuses it.
    pub fn import_dmabuf(
        &self,
        w: u32,
        h: u32,
        depth: u8,
        modifier: u64,
        planes: &[(std::os::fd::BorrowedFd<'_>, u32, u32)],
    ) -> Option<u32> {
        use x11rb::protocol::dri3::ConnectionExt as _;
        if !self.gpu || planes.is_empty() || planes.len() > 4 || w > 32767 || h > 32767 {
            return None;
        }
        let mut fds = Vec::new();
        let mut layout = [(0u32, 0u32); 4];
        for (i, (fd, stride, offset)) in planes.iter().enumerate() {
            fds.push(fd.try_clone_to_owned().ok()?);
            layout[i] = (*stride, *offset);
        }
        let pixmap = self.conn.generate_id().ok()?;
        let [(s0, o0), (s1, o1), (s2, o2), (s3, o3)] = layout;
        self.conn
            .dri3_pixmap_from_buffers(
                pixmap, self.root, w as u16, h as u16, s0, o0, s1, o1, s2, o2, s3, o3, depth, 32,
                modifier, fds,
            )
            .ok()?
            .check()
            .ok()?;
        Some(pixmap)
    }

    pub fn free_pixmap(&self, pixmap: u32) {
        let _ = self.conn.free_pixmap(pixmap);
    }

    /// show pixmap in window (PresentPixmap); PresentIdle with serial
    /// says when the pixmap may be drawn into again
    /// (x, y): the pixel of it at the window's 0,0
    pub fn present(&self, window: u32, pixmap: u32, (x, y): (i32, i32), serial: u32) {
        use x11rb::protocol::present::ConnectionExt as _;
        let _ = self.conn.present_pixmap(
            window,
            pixmap,
            serial,
            x11rb::NONE,
            x11rb::NONE,
            offset(-x),
            offset(-y),
            x11rb::NONE,
            x11rb::NONE,
            x11rb::NONE,
            0,
            0,
            0,
            0,
            &[],
        );
    }

    /// a pixmap's pixels (BGRA rows), as put_image takes them
    pub fn pixmap_pixels(&self, pixmap: u32, w: u32, h: u32) -> Option<Vec<u8>> {
        let r = self
            .conn
            .get_image(ImageFormat::Z_PIXMAP, pixmap, 0, 0, w as u16, h as u16, !0)
            .ok()?
            .reply()
            .ok()?;
        (r.data.len() >= (w * h * 4) as usize).then_some(r.data)
    }

    /// copy a pixmap into window (an Expose repaint)
    pub fn copy_pixmap(&self, pixmap: u32, (x, y): (i32, i32), window: u32, w: u32, h: u32) {
        let gc = match self.argb {
            Some((_, _, gc32)) if self.deep.borrow().contains(&window) => gc32,
            _ => self.gc,
        };
        let _ = self.conn.copy_area(
            pixmap,
            window,
            gc,
            offset(x),
            offset(y),
            0,
            0,
            w as u16,
            h as u16,
        );
    }

    pub fn sel_win(&self) -> u32 {
        self.sel_win
    }

    /// read and delete property on sel_win: (type, value)
    fn take_property(&self, property: u32) -> Option<(u32, Vec<u8>)> {
        self.conn
            .get_property(true, self.sel_win, property, AtomEnum::ANY, 0, u32::MAX / 4)
            .ok()?
            .reply()
            .ok()
            .map(|r| (r.type_, r.value))
    }

    fn selection_atom(&self, which: Sel) -> u32 {
        match which {
            Sel::Clipboard => self.clipboard,
            Sel::Primary => AtomEnum::PRIMARY.into(),
            Sel::Dnd => self.xdnd.selection,
        }
    }

    fn which(&self, atom: u32) -> Option<Sel> {
        if atom == self.clipboard {
            Some(Sel::Clipboard)
        } else if atom == u32::from(AtomEnum::PRIMARY) {
            Some(Sel::Primary)
        } else if atom == self.xdnd.selection {
            Some(Sel::Dnd)
        } else {
            None
        }
    }

    /// own a selection on behalf of a Wayland client
    /// the owner this connection sees: in a namespace without the
    /// clipboard grant, not the session's
    pub fn selection_owner(&self, which: Sel) -> Option<u32> {
        let cookie = self.conn.get_selection_owner(self.selection_atom(which));
        Some(cookie.ok()?.reply().ok()?.owner)
    }

    pub fn own_clipboard(&self, which: Sel) {
        let _ = self.conn.set_selection_owner(
            self.sel_win,
            self.selection_atom(which),
            x11rb::CURRENT_TIME,
        );
    }

    /// give a selection up, if we own it
    pub fn disown_clipboard(&self, which: Sel) {
        let atom = self.selection_atom(which);
        let owner = self
            .conn
            .get_selection_owner(atom)
            .ok()
            .and_then(|c| c.reply().ok())
            .map(|r| r.owner);
        if owner == Some(self.sel_win) {
            let _ = self
                .conn
                .set_selection_owner(x11rb::NONE, atom, x11rb::CURRENT_TIME);
        }
    }

    /// the atom called name (0 if the server refused)
    pub fn atom(&self, name: &str) -> u32 {
        if let Some(&a) = self.atoms.borrow().get(name) {
            return a;
        }
        let a = self
            .conn
            .intern_atom(false, name.as_bytes())
            .ok()
            .and_then(|c| c.reply().ok())
            .map_or(0, |r| r.atom);
        if a != 0 {
            self.atoms.borrow_mut().insert(name.to_string(), a);
            self.names.borrow_mut().insert(a, name.to_string());
        }
        a
    }

    /// the name of atom (None if it has none)
    pub fn atom_name(&self, atom: u32) -> Option<String> {
        if atom == 0 {
            return None;
        }
        if let Some(n) = self.names.borrow().get(&atom) {
            return Some(n.clone());
        }
        let name = self
            .conn
            .get_atom_name(atom)
            .ok()
            .and_then(|c| c.reply().ok())
            .map(|r| String::from_utf8_lossy(&r.name).into_owned())?;
        self.names.borrow_mut().insert(atom, name.clone());
        self.atoms.borrow_mut().insert(name.clone(), atom);
        Some(name)
    }

    /// the property of sel_win an answer for (which, target) comes in: one
    /// per selection and target, so answers to requests still out do not
    /// overwrite each other
    fn answer_property(&self, which: Sel, target: &str) -> u32 {
        if target == "UTF8_STRING" {
            // the property earlier versions used
            return match which {
                Sel::Clipboard => self.wx11_selection,
                Sel::Primary => self.wx11_primary,
                Sel::Dnd => self.atom("WX11_XdndSelection"),
            };
        }
        let sel = match which {
            Sel::Clipboard => "CLIPBOARD",
            Sel::Primary => "PRIMARY",
            Sel::Dnd => "XdndSelection",
        };
        self.atom(&format!("WX11_{sel}_{target}"))
    }

    /// ask the X owner of a selection for it as target (an atom name:
    /// UTF8_STRING for text, or a MIME type); the answer comes as
    /// Event::ClipboardData
    pub fn request_clipboard(&self, which: Sel, target: &str) {
        let atom = self.atom(target);
        let property = self.answer_property(which, target);
        if atom == 0 || property == 0 {
            return;
        }
        self.asked.borrow_mut().insert(property, target.to_string());
        let _ = self.conn.convert_selection(
            self.sel_win,
            self.selection_atom(which),
            atom,
            property,
            x11rb::CURRENT_TIME,
        );
    }

    /// ask the X owner of a selection what types it offers; the answer
    /// comes as Event::ClipboardTargets
    pub fn request_targets(&self, which: Sel) {
        let property = self.answer_property(which, "TARGETS");
        let _ = self.conn.convert_selection(
            self.sel_win,
            self.selection_atom(which),
            self.targets,
            property,
            x11rb::CURRENT_TIME,
        );
    }

    pub fn clipboard_target(&self, req: &SelectionRequest) -> ClipboardTarget {
        if req.target == self.targets {
            ClipboardTarget::Targets
        } else if req.target == self.utf8_string || req.target == self.text {
            ClipboardTarget::Utf8
        } else if req.target == u32::from(AtomEnum::STRING) {
            ClipboardTarget::Latin1
        } else {
            match self.atom_name(req.target) {
                Some(name) => ClipboardTarget::Named(name),
                None => ClipboardTarget::Other,
            }
        }
    }

    /// ICCCM: an old client may give no property; use the target
    fn reply_property(req: &SelectionRequest) -> u32 {
        if req.property == x11rb::NONE {
            req.target
        } else {
            req.property
        }
    }

    fn notify(&self, req: &SelectionRequest, stored: bool) {
        let event = SelectionNotifyEvent {
            response_type: SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: req.time,
            requestor: req.requestor,
            selection: req.selection,
            target: req.target,
            property: if stored {
                Self::reply_property(req)
            } else {
                x11rb::NONE
            },
        };
        let _ = self
            .conn
            .send_event(false, req.requestor, EventMask::NO_EVENT, event);
    }

    /// answer TARGETS: TARGETS, the text targets if text is offered, and
    /// each MIME type
    pub fn answer_targets(&self, req: &SelectionRequest, mimes: &[String]) {
        let mut atoms = vec![self.targets];
        if mimes.iter().any(|m| is_text(m)) {
            atoms.extend([self.utf8_string, self.text, AtomEnum::STRING.into()]);
        }
        for m in mimes {
            let a = self.atom(m);
            if a != 0 && !atoms.contains(&a) {
                atoms.push(a);
            }
        }
        let stored = self
            .conn
            .change_property32(
                PropMode::REPLACE,
                req.requestor,
                Self::reply_property(req),
                AtomEnum::ATOM,
                &atoms,
            )
            .is_ok();
        self.notify(req, stored);
    }

    /// answer a request with data in its target (UTF-8 text converted to
    /// Latin-1 for STRING), in chunks (INCR) if it is large; None refuses
    pub fn answer_clipboard(&self, req: &SelectionRequest, data: Option<&[u8]>) {
        let Some(data) = data else {
            return self.notify(req, false);
        };
        let (type_, data): (u32, std::borrow::Cow<[u8]>) = match self.clipboard_target(req) {
            ClipboardTarget::Utf8 => (self.utf8_string, data.into()),
            ClipboardTarget::Latin1 => (
                AtomEnum::STRING.into(),
                String::from_utf8_lossy(data)
                    .chars()
                    .map(|c| if (c as u32) < 256 { c as u8 } else { b'?' })
                    .collect::<Vec<u8>>()
                    .into(),
            ),
            ClipboardTarget::Named(_) => (req.target, data.into()),
            _ => return self.notify(req, false),
        };
        let property = Self::reply_property(req);
        if data.len() <= max_property(&self.conn) {
            let stored = self
                .conn
                .change_property8(PropMode::REPLACE, req.requestor, property, type_, &data)
                .is_ok();
            return self.notify(req, stored);
        }
        // INCR: the size first; each delete of the property asks for the
        // next chunk. A requestor that never deletes it is dropped after
        // a while (when the next transfer starts).
        self.outgoing
            .borrow_mut()
            .retain(|_, o| o.started.elapsed() < std::time::Duration::from_secs(60));
        let watch = self.conn.change_window_attributes(
            req.requestor,
            &ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        );
        let stored = watch.is_ok()
            && self
                .conn
                .change_property32(
                    PropMode::REPLACE,
                    req.requestor,
                    property,
                    self.incr,
                    &[data.len().min(u32::MAX as usize) as u32],
                )
                .is_ok();
        if stored {
            self.outgoing.borrow_mut().insert(
                (req.requestor, property),
                Outgoing {
                    type_,
                    data: data.into_owned(),
                    off: 0,
                    started: std::time::Instant::now(),
                },
            );
        }
        self.notify(req, stored);
    }

    /// the requestor of an INCR transfer deleted the property: the next
    /// chunk, or the empty one that ends it
    fn incr_next(&self, window: u32, property: u32) {
        let mut outgoing = self.outgoing.borrow_mut();
        let Some(o) = outgoing.get_mut(&(window, property)) else {
            return;
        };
        let n = (o.data.len() - o.off).min(max_property(&self.conn));
        let _ = self.conn.change_property8(
            PropMode::REPLACE,
            window,
            property,
            o.type_,
            &o.data[o.off..o.off + n],
        );
        o.off += n;
        if n == 0 {
            outgoing.remove(&(window, property));
            // stop hearing about the window unless another transfer to it
            // is still going
            if !outgoing.keys().any(|(w, _)| *w == window) {
                let _ = self.conn.change_window_attributes(
                    window,
                    &ChangeWindowAttributesAux::new().event_mask(EventMask::NO_EVENT),
                );
            }
        }
    }

    /// the keyboard layout set on the X server, empty fields if unknown
    pub fn keyboard_layout(&self) -> KeyboardLayout {
        let value = self
            .conn
            .get_property(
                false,
                self.root,
                self.xkb_rules_names,
                AtomEnum::STRING,
                0,
                1024,
            )
            .ok()
            .and_then(|c| c.reply().ok())
            .map(|r| r.value)
            .unwrap_or_default();
        let mut f = value
            .split(|&b| b == 0)
            .map(|s| String::from_utf8_lossy(s).into_owned());
        KeyboardLayout {
            rules: f.next().unwrap_or_default(),
            model: f.next().unwrap_or_default(),
            layout: f.next().unwrap_or_default(),
            variant: f.next().unwrap_or_default(),
            options: f.next().unwrap_or_default(),
        }
    }

    pub fn fd(&self) -> OwnedFd {
        self.conn
            .stream()
            .as_fd()
            .try_clone_to_owned()
            .expect("X connection fd")
    }

    /// send what is queued; false once the connection is gone
    /// send the requests; false once the connection is lost
    pub fn flush(&self) -> bool {
        if self.conn.flush().is_err() {
            self.lost.set(true);
        }
        !self.lost()
    }

    /// Reading finds this too: with nothing to send, flush() alone would
    /// never notice.
    pub fn lost(&self) -> bool {
        self.lost.get()
    }

    /// the event mask of every window WX11 shows
    fn event_mask() -> EventMask {
        EventMask::STRUCTURE_NOTIFY
            | EventMask::FOCUS_CHANGE
            | EventMask::KEY_PRESS
            | EventMask::KEY_RELEASE
            | EventMask::BUTTON_PRESS
            | EventMask::BUTTON_RELEASE
            | EventMask::POINTER_MOTION
            | EventMask::ENTER_WINDOW
            | EventMask::LEAVE_WINDOW
            | EventMask::EXPOSURE
            // _NET_WM_STATE
            | EventMask::PROPERTY_CHANGE
    }

    /// Selecting touch on a window suppresses X11's emulated button events.
    pub fn select_touch(&self, window: u32, enabled: bool) {
        if self.touch {
            let mask = if enabled {
                vec![XIEventMask::TOUCH_BEGIN | XIEventMask::TOUCH_UPDATE | XIEventMask::TOUCH_END]
            } else {
                Vec::new()
            };
            if let Ok(cookie) = self.conn.xinput_xi_select_events(
                window,
                &[xinput::EventMask {
                    deviceid: xinput::Device::ALL_MASTER.into(),
                    mask,
                }],
            ) {
                let _ = cookie.check();
            }
        }
    }

    pub fn has_touchscreen(&self) -> bool {
        self.touch
            && self
                .conn
                .xinput_xi_query_device(xinput::Device::ALL)
                .ok()
                .and_then(|cookie| cookie.reply().ok())
                .is_some_and(|reply| {
                    reply.infos.iter().any(|device| {
                        device.enabled
                            && device.type_ == xinput::DeviceType::SLAVE_POINTER
                            && device.classes.iter().any(|class| {
                                matches!(&class.data, xinput::DeviceClassData::Touch(t)
                                    if t.mode == xinput::TouchMode::DIRECT)
                            })
                    })
                })
    }

    /// an override-redirect window at x, y on the root (a popup: the
    /// window manager does not manage it)
    pub fn create_popup(&self, x: i32, y: i32, w: u32, h: u32, alpha: bool) -> u32 {
        let win = self.conn.generate_id().expect("X resource id");
        let (depth, visual, aux) = self.window_kind(win, alpha);
        let _ = self.conn.create_window(
            depth,
            win,
            self.root,
            x as i16,
            y as i16,
            w.max(1) as u16,
            h.max(1) as u16,
            0,
            WindowClass::INPUT_OUTPUT,
            visual,
            &aux.override_redirect(1),
        );
        let _ = self.conn.map_window(win);
        win
    }

    /// where window's origin is on the root window
    /// the screen's size in pixels
    pub fn screen_size(&self) -> (i32, i32) {
        let screen = &self.conn.setup().roots[0];
        (
            screen.width_in_pixels as i32,
            screen.height_in_pixels as i32,
        )
    }

    /// the window of the input method called name, or of any that runs
    pub fn xim_server(&self, name: Option<&str>) -> Option<u32> {
        let list = self
            .conn
            .get_property(false, self.root, self.xim.servers, AtomEnum::ATOM, 0, 64)
            .ok()?
            .reply()
            .ok()?;
        let list: Vec<u32> = list.value32().map(|v| v.collect()).unwrap_or_default();
        list.into_iter()
            .filter(|a| {
                let found = self.atom_name(*a);
                let found = found.as_deref().and_then(|f| f.strip_prefix("@server="));
                found.is_some_and(|f| name.is_none_or(|n| n == f))
            })
            .find_map(|a| {
                let owner = self.conn.get_selection_owner(a).ok()?.reply().ok()?.owner;
                (owner != x11rb::NONE).then_some(owner)
            })
    }

    /// ask an input method for a window to talk to; it answers on sel_win
    pub fn xim_connect(&self, server: u32) {
        self.watch_window(server);
        // the transport's version 0.0: properties for long messages
        let data = [self.sel_win, 0, 0, 0, 0];
        let event = ClientMessageEvent::new(32, server, self.xim.xconnect, data);
        let _ = self
            .conn
            .send_event(false, server, EventMask::NO_EVENT, event);
    }

    /// hear when another client's window is destroyed
    pub fn watch_window(&self, window: u32) {
        let mask = ChangeWindowAttributesAux::new().event_mask(EventMask::STRUCTURE_NOTIFY);
        let _ = self.conn.change_window_attributes(window, &mask);
    }

    /// send a message to an input method's window
    pub fn xim_send(&self, to: u32, message: &[u8], property: u32) {
        let event = if message.len() <= 20 {
            let mut data = [0; 20];
            data[..message.len()].copy_from_slice(message);
            ClientMessageEvent::new(8, to, self.xim.protocol, data)
        } else {
            let property = self.atom(&format!("_WX11_XIM_{property}"));
            let _ = self.conn.change_property8(
                PropMode::APPEND,
                to,
                property,
                AtomEnum::STRING,
                message,
            );
            let data = [message.len() as u32, property, 0, 0, 0];
            ClientMessageEvent::new(32, to, self.xim.protocol, data)
        };
        let _ = self.conn.send_event(false, to, EventMask::NO_EVENT, event);
    }

    /// a message that an input method left in a property of sel_win
    pub fn xim_message(&self, property: u32) -> Option<Vec<u8>> {
        self.take_property(property)
            .map(|(_, v)| v)
            .filter(|v| !v.is_empty())
    }

    /// Xft.dpi in the X resources: how large the desktop wants text
    pub fn xft_dpi(&self) -> Option<f64> {
        let reply = self
            .conn
            .get_property(
                false,
                self.root,
                AtomEnum::RESOURCE_MANAGER,
                AtomEnum::STRING,
                0,
                1 << 16,
            )
            .ok()?
            .reply()
            .ok()?;
        String::from_utf8_lossy(&reply.value)
            .lines()
            .filter_map(|l| l.split_once(':'))
            .find(|(name, _)| name.trim() == "Xft.dpi")
            .and_then(|(_, dpi)| dpi.trim().parse().ok())
    }

    /// the screen's size in millimetres, as the X server reports it
    pub fn screen_mm(&self) -> (i32, i32) {
        let screen = &self.conn.setup().roots[0];
        (
            screen.width_in_millimeters as i32,
            screen.height_in_millimeters as i32,
        )
    }

    pub fn root_position(&self, win: u32) -> (i32, i32) {
        self.conn
            .translate_coordinates(win, self.root, 0, 0)
            .ok()
            .and_then(|c| c.reply().ok())
            .map(|r| (r.dst_x as i32, r.dst_y as i32))
            .unwrap_or((0, 0))
    }

    pub fn move_resize(&self, win: u32, x: i32, y: i32, w: u32, h: u32) {
        let _ = self
            .conn
            .configure_window(win, &ConfigureWindowAux::new().x(x).y(y).width(w).height(h));
    }

    /// grab the pointer for a popup: our own windows still get their
    /// events, clicks anywhere else come to win (outside its area)
    pub fn grab_pointer(&self, win: u32) -> bool {
        let mask = EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE | EventMask::POINTER_MOTION;
        self.conn
            .grab_pointer(
                true,
                win,
                mask,
                GrabMode::ASYNC,
                GrabMode::ASYNC,
                x11rb::NONE,
                x11rb::NONE,
                x11rb::CURRENT_TIME,
            )
            .ok()
            .and_then(|c| c.reply().ok())
            .is_some_and(|r| r.status == GrabStatus::SUCCESS)
    }

    /// keep the pointer in win (a game's window); its events go on as usual
    pub fn confine_pointer(&self, win: u32) -> bool {
        let mask = EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE | EventMask::POINTER_MOTION;
        self.conn
            .grab_pointer(
                true,
                win,
                mask,
                GrabMode::ASYNC,
                GrabMode::ASYNC,
                win,
                x11rb::NONE,
                x11rb::CURRENT_TIME,
            )
            .ok()
            .and_then(|c| c.reply().ok())
            .is_some_and(|r| r.status == GrabStatus::SUCCESS)
    }

    /// the master pointer, as XInput 2 knows it
    fn master_pointer(&self) -> Option<u16> {
        let reply = self.conn.xinput_xi_get_client_pointer(x11rb::NONE).ok()?;
        reply.reply().ok().filter(|r| r.set).map(|r| r.deviceid)
    }

    /// take all pointer input, for win, with how the mouse moves: raw events
    /// go to the owner of an XInput 2 grab
    pub fn lock_pointer(&self, win: u32) -> bool {
        if !self.touch {
            return false; // no XInput 2
        }
        self.absolute.borrow_mut().clear();
        let mask = XIEventMask::BUTTON_PRESS
            | XIEventMask::BUTTON_RELEASE
            | XIEventMask::MOTION
            | XIEventMask::RAW_MOTION;
        self.master_pointer()
            .and_then(|device| {
                self.conn
                    .xinput_xi_grab_device(
                        win,
                        x11rb::CURRENT_TIME,
                        x11rb::NONE,
                        device,
                        GrabMode::ASYNC,
                        GrabMode::ASYNC,
                        xinput::GrabOwner::NO_OWNER,
                        &[u32::from(mask)],
                    )
                    .ok()
            })
            .and_then(|c| c.reply().ok())
            .is_some_and(|r| r.status == GrabStatus::SUCCESS)
    }

    pub fn unlock_pointer(&self) {
        if let Some(device) = self.master_pointer() {
            let _ = self
                .conn
                .xinput_xi_ungrab_device(x11rb::CURRENT_TIME, device);
        }
    }

    /// until the X server has done all that was asked
    pub fn wait(&self) {
        let _ = self.conn.sync();
    }

    /// keep the screen on (or no longer); the server counts these, and
    /// forgets them with the connection
    pub fn suspend_screen_saver(&self, suspend: bool) {
        let _ = self.conn.screensaver_suspend(suspend.into());
    }

    pub fn warp_pointer(&self, win: u32, x: i32, y: i32) {
        let _ = self
            .conn
            .warp_pointer(x11rb::NONE, win, 0, 0, 0, 0, x as i16, y as i16);
    }

    /// the x and y of a raw event as movement in pixels: tablets, and the
    /// mice of virtual machines, say where they are instead
    fn raw_motion(&self, e: &xinput::RawMotionEvent) -> Option<Event> {
        let mut values = e.axisvalues.iter().zip(&e.axisvalues_raw);
        let mut absolute = self.absolute.borrow_mut();
        let axes = absolute
            .entry(e.sourceid)
            .or_insert_with(|| self.absolute_axes(e.sourceid));
        let (w, h) = self.screen_size();
        let mut moved = [(0.0, 0.0); 2];
        for (bit, (axis, pixels)) in axes.iter_mut().zip([w, h]).enumerate() {
            if e.valuator_mask.first()? & (1 << bit) == 0 {
                continue;
            }
            let (v, r) = values.next()?;
            let (v, r) = (fp3232(v), fp3232(r));
            moved[bit] = match axis {
                None => (v, r),
                Some(a) => {
                    let d = a
                        .last
                        .map_or(0.0, |last| (r - last) / a.range * f64::from(pixels));
                    a.last = Some(r);
                    (d, d)
                }
            };
        }
        let [x, y] = moved;
        (moved != [(0.0, 0.0); 2]).then_some(Event::RawMotion((x.0, y.0), (x.1, y.1), e.time))
    }

    /// the x and y axes of a device that says where it is
    fn absolute_axes(&self, device: u16) -> [Option<Absolute>; 2] {
        let mut axes = [None, None];
        let reply = self
            .conn
            .xinput_xi_query_device(device)
            .ok()
            .and_then(|c| c.reply().ok());
        for info in reply.iter().flat_map(|r| &r.infos) {
            for class in &info.classes {
                if let xinput::DeviceClassData::Valuator(v) = &class.data {
                    let range = fp3232(&v.max) - fp3232(&v.min);
                    if v.number < 2 && v.mode == xinput::ValuatorMode::ABSOLUTE && range > 0.0 {
                        axes[usize::from(v.number)] = Some(Absolute { range, last: None });
                    }
                }
            }
        }
        axes
    }

    pub fn ungrab_pointer(&self) {
        let _ = self.conn.ungrab_pointer(x11rb::CURRENT_TIME);
    }

    /// depth, visual and attributes of a new window: with alpha the ARGB
    /// visual (which needs its own colormap and border), if the server
    /// has one; win is remembered as 32-bit
    fn window_kind(&self, win: u32, alpha: bool) -> (u8, u32, CreateWindowAux) {
        let aux = CreateWindowAux::new()
            .background_pixel(0)
            .border_pixel(0)
            // what is there stays until the client has drawn the new size
            .bit_gravity(Gravity::NORTH_WEST)
            .event_mask(Self::event_mask());
        match self.argb {
            Some((visual, cmap, _)) if alpha => {
                self.deep.borrow_mut().insert(win);
                (32, visual, aux.colormap(cmap))
            }
            _ => (self.depth, self.visual, aux),
        }
    }

    /// a top-level window, shown by map_new; pid is the Wayland client's process
    /// (_NET_WM_PID), if known
    pub fn create_window(
        &self,
        w: u32,
        h: u32,
        title: &str,
        app_id: &str,
        alpha: bool,
        pid: Option<u32>,
    ) -> u32 {
        let win = self.conn.generate_id().expect("X resource id");
        let (depth, visual, aux) = self.window_kind(win, alpha);
        let _ = self.conn.create_window(
            depth,
            win,
            self.root,
            0,
            0,
            w.max(1) as u16,
            h.max(1) as u16,
            0,
            WindowClass::INPUT_OUTPUT,
            visual,
            &aux,
        );
        let _ = self.conn.change_property32(
            PropMode::REPLACE,
            win,
            self.wm_protocols,
            AtomEnum::ATOM,
            &[self.wm_delete_window],
        );
        // when a presented dma-buf may be drawn into again
        if self.gpu {
            use x11rb::protocol::present::{ConnectionExt as _, EventMask as PresentMask};
            if let Ok(eid) = self.conn.generate_id() {
                let _ = self
                    .conn
                    .present_select_input(eid, win, PresentMask::IDLE_NOTIFY);
            }
        }
        // WM_HINTS: flags InputHint, input True, so that window managers
        // give the window the keyboard focus
        let _ = self.conn.change_property32(
            PropMode::REPLACE,
            win,
            AtomEnum::WM_HINTS,
            AtomEnum::WM_HINTS,
            &[1, 1, 0, 0, 0, 0, 0, 0, 0],
        );
        if !app_id.is_empty() {
            // WM_CLASS: instance and class, both the app id
            let class = format!("{app_id}\0{app_id}\0");
            let _ = self.conn.change_property8(
                PropMode::REPLACE,
                win,
                AtomEnum::WM_CLASS,
                AtomEnum::STRING,
                class.as_bytes(),
            );
        }
        if let Some(pid) = pid {
            let _ = self.conn.change_property32(
                PropMode::REPLACE,
                win,
                self.net_wm_pid,
                AtomEnum::CARDINAL,
                &[pid],
            );
        }
        // a drop target for X clients' drags (XDND)
        let _ = self.conn.change_property32(
            PropMode::REPLACE,
            win,
            self.xdnd.aware,
            AtomEnum::ATOM,
            &[XDND_VERSION],
        );
        self.set_title(win, title);
        self.unmapped.borrow_mut().insert(win);
        win
    }

    /// During a drag from a Wayland client: where the pointer is on the
    /// root window, and the innermost window under it that takes XDND
    /// drops (has XdndAware), with that window's version. Our own
    /// windows are among them.
    pub fn dnd_target_under_pointer(&self) -> Option<DndHit> {
        let p = self.conn.query_pointer(self.root).ok()?.reply().ok()?;
        let (rx, ry) = (p.root_x as i32, p.root_y as i32);
        let mut found = None;
        let mut win = p.child;
        // the window manager's frame, then the client window inside it
        for _ in 0..16 {
            if win == x11rb::NONE {
                break;
            }
            let aware = self
                .conn
                .get_property(false, win, self.xdnd.aware, AtomEnum::ATOM, 0, 1)
                .ok()
                .and_then(|c| c.reply().ok())
                .and_then(|r| r.value32().and_then(|mut v| v.next()));
            if let Some(version) = aware {
                found = Some((win, version));
                break;
            }
            win = self
                .conn
                .query_pointer(win)
                .ok()
                .and_then(|c| c.reply().ok())
                .map_or(x11rb::NONE, |r| r.child);
        }
        Some(DndHit {
            x: rx,
            y: ry,
            target: found,
        })
    }

    /// root coordinates in window win
    pub fn root_to_window(&self, win: u32, x: i32, y: i32) -> Option<(f64, f64)> {
        let r = self
            .conn
            .translate_coordinates(self.root, win, x as i16, y as i16)
            .ok()?
            .reply()
            .ok()?;
        Some((r.dst_x as f64, r.dst_y as f64))
    }

    /// an XDND message from our source window (sel_win) to a target
    fn xdnd_to_target(&self, target: u32, type_: u32, data: [u32; 5]) {
        let event = x11rb::protocol::xproto::ClientMessageEvent::new(32, target, type_, data);
        let _ = self
            .conn
            .send_event(false, target, EventMask::NO_EVENT, event);
    }

    /// a Wayland client's drag came over X window target: offer types
    /// (MIME types or X targets) from our source window
    pub fn dnd_source_enter(&self, target: u32, version: u32, types: &[String]) {
        let atoms: Vec<u32> = types
            .iter()
            .map(|t| self.atom(t))
            .filter(|&a| a != 0)
            .collect();
        let _ = self.conn.change_property32(
            PropMode::REPLACE,
            self.sel_win,
            self.xdnd.type_list,
            AtomEnum::ATOM,
            &atoms,
        );
        let mut first = [0u32; 3];
        for (slot, a) in first.iter_mut().zip(&atoms) {
            *slot = *a;
        }
        let version = version.min(XDND_VERSION);
        let more = u32::from(atoms.len() > 3);
        self.xdnd_to_target(
            target,
            self.xdnd.enter,
            [
                self.sel_win,
                (version << 24) | more,
                first[0],
                first[1],
                first[2],
            ],
        );
    }

    /// the drag moved to x, y on the root window, over target
    pub fn dnd_source_position(&self, target: u32, x: i32, y: i32, time: u32) {
        let xy = ((x as u32 & 0xffff) << 16) | (y as u32 & 0xffff);
        self.xdnd_to_target(
            target,
            self.xdnd.position,
            [self.sel_win, 0, xy, time, self.xdnd.action_copy],
        );
    }

    /// the drag left target
    pub fn dnd_source_leave(&self, target: u32) {
        self.xdnd_to_target(target, self.xdnd.leave, [self.sel_win, 0, 0, 0, 0]);
    }

    /// the drag was dropped on target; it fetches XdndSelection from us
    pub fn dnd_source_drop(&self, target: u32, time: u32) {
        self.xdnd_to_target(target, self.xdnd.drop, [self.sel_win, 0, time, 0, 0]);
    }

    /// an XDND message to the drag's source window
    fn xdnd_send(&self, source: u32, type_: u32, data: [u32; 5]) {
        let event = x11rb::protocol::xproto::ClientMessageEvent::new(32, source, type_, data);
        let _ = self
            .conn
            .send_event(false, source, EventMask::NO_EVENT, event);
    }

    /// answer XdndPosition: whether window takes the drop (as a copy)
    pub fn dnd_status(&self, window: u32, source: u32, accept: bool) {
        // bit 1: send every position, not only outside a rectangle
        let flags = u32::from(accept) | 2;
        let action = if accept { self.xdnd.action_copy } else { 0 };
        self.xdnd_send(source, self.xdnd.status, [window, flags, 0, 0, action]);
    }

    /// the drop on window is over (taken or not)
    pub fn dnd_finished(&self, window: u32, source: u32, accepted: bool) {
        let action = if accepted { self.xdnd.action_copy } else { 0 };
        self.xdnd_send(
            source,
            self.xdnd.finished,
            [window, u32::from(accepted), action, 0, 0],
        );
    }

    /// the types an XdndEnter offers: up to three in the message, or all
    /// in the source's XdndTypeList
    fn dnd_types(&self, source: u32, data: [u32; 5]) -> Vec<String> {
        let atoms: Vec<u32> = if data[1] & 1 != 0 {
            self.conn
                .get_property(false, source, self.xdnd.type_list, AtomEnum::ATOM, 0, 1024)
                .ok()
                .and_then(|c| c.reply().ok())
                .and_then(|r| r.value32().map(|v| v.collect()))
                .unwrap_or_default()
        } else {
            data[2..].to_vec()
        };
        atoms
            .into_iter()
            .filter_map(|a| self.atom_name(a))
            .collect()
    }

    /// WM_CLASS: instance and class, both the app id
    pub fn set_app_id(&self, win: u32, app_id: &str) {
        if app_id.is_empty() {
            return;
        }
        let class = format!("{app_id}\0{app_id}\0");
        let _ = self.conn.change_property8(
            PropMode::REPLACE,
            win,
            AtomEnum::WM_CLASS,
            AtomEnum::STRING,
            class.as_bytes(),
        );
    }

    /// WM_TRANSIENT_FOR: a dialog stays above its parent
    pub fn set_parent(&self, win: u32, parent: Option<u32>) {
        let _ = match parent {
            Some(parent) => self.conn.change_property32(
                PropMode::REPLACE,
                win,
                AtomEnum::WM_TRANSIENT_FOR,
                AtomEnum::WINDOW,
                &[parent],
            ),
            None => self
                .conn
                .delete_property(win, AtomEnum::WM_TRANSIENT_FOR.into()),
        };
    }

    /// a message to the window manager about win
    fn tell_wm(&self, win: u32, type_: &str, data: [u32; 5]) {
        let event = ClientMessageEvent::new(32, win, self.atom(type_), data);
        let _ = self.conn.send_event(
            false,
            self.root,
            EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
            event,
        );
    }

    /// ask the window manager to maximize or fullscreen win, or to stop
    pub fn set_state(&self, win: u32, add: bool, maximize: bool) {
        let (a, b) = if maximize {
            (
                self.atom("_NET_WM_STATE_MAXIMIZED_VERT"),
                self.atom("_NET_WM_STATE_MAXIMIZED_HORZ"),
            )
        } else {
            (self.atom("_NET_WM_STATE_FULLSCREEN"), 0)
        };
        // source indication 1: a normal application
        self.tell_wm(win, "_NET_WM_STATE", [u32::from(add), a, b, 1, 0]);
    }

    pub fn minimize(&self, win: u32) {
        // ICCCM 4.1.4: IconicState
        self.tell_wm(win, "WM_CHANGE_STATE", [3, 0, 0, 0, 0]);
    }

    /// let the window manager move or resize win with the pointer, whose
    /// button is down (_NET_WM_MOVERESIZE; direction 8 moves)
    pub fn move_resize_by_pointer(&self, win: u32, direction: u32, button: u32) {
        let Some(p) = self
            .conn
            .query_pointer(self.root)
            .ok()
            .and_then(|c| c.reply().ok())
        else {
            return;
        };
        // the button press grabbed the pointer for us; the WM needs it
        let _ = self.conn.ungrab_pointer(x11rb::CURRENT_TIME);
        let at = |v: i16| i32::from(v) as u32;
        self.tell_wm(
            win,
            "_NET_WM_MOVERESIZE",
            [at(p.root_x), at(p.root_y), direction, button, 1],
        );
    }

    /// (maximized, fullscreen), from win's _NET_WM_STATE
    fn wm_state(&self, win: u32) -> Option<(bool, bool)> {
        let reply = self
            .conn
            .get_property(
                false,
                win,
                self.atom("_NET_WM_STATE"),
                AtomEnum::ATOM,
                0,
                64,
            )
            .ok()?
            .reply()
            .ok()?;
        let atoms: Vec<u32> = reply.value32().map(Iterator::collect).unwrap_or_default();
        let has = |name: &str| atoms.contains(&self.atom(name));
        Some((
            has("_NET_WM_STATE_MAXIMIZED_VERT") && has("_NET_WM_STATE_MAXIMIZED_HORZ"),
            has("_NET_WM_STATE_FULLSCREEN"),
        ))
    }

    /// the cursor over win: a premultiplied BGRA picture and its hotspot,
    /// or None for the one the window would inherit
    pub fn set_cursor(&self, win: u32, image: Option<(u16, u16, &[u8], u16, u16)>) {
        let cursor = image.and_then(|image| self.make_cursor(image));
        let _ = self.conn.change_window_attributes(
            win,
            &ChangeWindowAttributesAux::new().cursor(cursor.unwrap_or(x11rb::NONE)),
        );
        // the window keeps it
        if let Some(cursor) = cursor {
            let _ = self.conn.free_cursor(cursor);
        }
    }

    fn make_cursor(&self, (w, h, pixels, hx, hy): (u16, u16, &[u8], u16, u16)) -> Option<u32> {
        use x11rb::protocol::render::{ConnectionExt as _, CreatePictureAux, PictType};
        let (_, _, gc32) = self.argb?;
        let format = self
            .conn
            .render_query_pict_formats()
            .ok()?
            .reply()
            .ok()?
            .formats
            .iter()
            .find(|f| {
                f.type_ == PictType::DIRECT
                    && f.depth == 32
                    && f.direct.alpha_shift == 24
                    && f.direct.red_shift == 16
            })?
            .id;
        let pixmap = self.conn.generate_id().ok()?;
        let picture = self.conn.generate_id().ok()?;
        let cursor = self.conn.generate_id().ok()?;
        self.conn.create_pixmap(32, pixmap, self.root, w, h).ok()?;
        self.conn
            .put_image(
                ImageFormat::Z_PIXMAP,
                pixmap,
                gc32,
                w,
                h,
                0,
                0,
                0,
                32,
                pixels,
            )
            .ok()?;
        self.conn
            .render_create_picture(picture, pixmap, format, &CreatePictureAux::new())
            .ok()?;
        self.conn
            .render_create_cursor(cursor, picture, hx, hy)
            .ok()?;
        let _ = self.conn.render_free_picture(picture);
        let _ = self.conn.free_pixmap(pixmap);
        Some(cursor)
    }

    pub fn set_title(&self, win: u32, title: &str) {
        let _ = self.conn.change_property8(
            PropMode::REPLACE,
            win,
            self.net_wm_name,
            self.utf8_string,
            title.as_bytes(),
        );
        // WM_NAME for older window managers (Latin-1; others are replaced)
        let latin1: Vec<u8> = title
            .chars()
            .map(|c| if (c as u32) < 256 { c as u8 } else { b'?' })
            .collect();
        let _ = self.conn.change_property8(
            PropMode::REPLACE,
            win,
            AtomEnum::WM_NAME,
            AtomEnum::STRING,
            &latin1,
        );
    }

    /// show a new window, now that the window manager can read all about it
    pub fn map_new(&self, win: u32) {
        if self.unmapped.borrow_mut().remove(&win) {
            let _ = self.conn.map_window(win);
        }
    }

    /// Does the window manager know that a part of a window may be its
    /// shadow (_GTK_FRAME_EXTENTS in _NET_SUPPORTED)? For WX11's own
    /// connection, which hears when another one starts (WmChanged).
    pub fn takes_shadows(&self) -> bool {
        if let Some(known) = self.shadows.get() {
            return known;
        }
        let wanted = self.atom("_GTK_FRAME_EXTENTS");
        let reply = self
            .conn
            .get_property(
                false,
                self.root,
                self.atom("_NET_SUPPORTED"),
                AtomEnum::ATOM,
                0,
                MAX_SUPPORTED,
            )
            .ok()
            .and_then(|cookie| cookie.reply().ok());
        let known = reply.is_some_and(|r| {
            r.value32()
                .is_some_and(|mut atoms| atoms.any(|a| a == wanted))
        });
        self.shadows.set(Some(known));
        known
    }

    /// the window manager changed
    pub fn forget_wm(&self) {
        self.shadows.set(None);
    }

    /// title bar, shadow and limits of the size
    pub fn set_look(&self, win: u32, look: &Look) {
        let cardinals = |name: &str, type_: u32, values: &[u32]| {
            let _ =
                self.conn
                    .change_property32(PropMode::REPLACE, win, self.atom(name), type_, values);
        };
        // flags (2: decorations), functions, decorations, input mode, status
        let motif = self.atom("_MOTIF_WM_HINTS");
        cardinals(
            "_MOTIF_WM_HINTS",
            motif,
            &[2, 0, u32::from(!look.own_frame), 0, 0],
        );
        let extents = self.atom("_GTK_FRAME_EXTENTS");
        if look.margins == [0; 4] {
            let _ = self.conn.delete_property(win, extents);
        } else {
            let type_ = AtomEnum::CARDINAL.into();
            cardinals("_GTK_FRAME_EXTENTS", type_, &look.margins);
        }
        let pair = |size: Option<(u32, u32)>| size.map(|(w, h)| (w as i32, h as i32));
        let hints = WmSizeHints {
            min_size: pair(look.min),
            max_size: pair(look.max),
            ..WmSizeHints::default()
        };
        let _ = hints.set_normal_hints(&self.conn, win);
    }

    /// where a window takes input (None: everywhere)
    pub fn set_input(&self, win: u32, takes: Option<&[Takes]>) {
        if !self.regions {
            return;
        }
        let Some(takes) = takes else {
            let _ = self
                .conn
                .xfixes_set_window_shape_region(win, SK::INPUT, 0, 0, x11rb::NONE);
            return;
        };
        let rectangle = |(x, y, w, h): Pixels| Rectangle {
            x: offset(x),
            y: offset(y),
            width: w.min(u16::MAX.into()) as u16,
            height: h.min(u16::MAX.into()) as u16,
        };
        let new = |areas: &[Rectangle]| -> Option<u32> {
            let region = self.conn.generate_id().ok()?;
            self.conn.xfixes_create_region(region, areas).ok()?;
            Some(region)
        };
        let free = |region: u32| {
            let _ = self.conn.xfixes_destroy_region(region);
        };
        let Some(all) = new(&[]) else {
            return;
        };
        for (area, parts) in takes {
            let whole = rectangle(*area);
            let Some(one) = new(match parts {
                Some(_) => &[],
                None => std::slice::from_ref(&whole),
            }) else {
                break;
            };
            for (add, part) in parts.iter().flatten() {
                let Some(part) = new(&[rectangle(*part)]) else {
                    break;
                };
                let _ = match add {
                    true => self.conn.xfixes_union_region(one, part, one),
                    false => self.conn.xfixes_subtract_region(one, part, one),
                };
                free(part);
            }
            // (no surface takes input beside itself)
            if let Some(whole) = new(&[whole]) {
                let _ = self.conn.xfixes_intersect_region(one, whole, one);
                free(whole);
            }
            let _ = self.conn.xfixes_union_region(all, one, all);
            free(one);
        }
        let _ = self
            .conn
            .xfixes_set_window_shape_region(win, SK::INPUT, 0, 0, all);
        free(all);
    }

    pub fn resize(&self, win: u32, w: u32, h: u32) {
        let _ = self
            .conn
            .configure_window(win, &ConfigureWindowAux::new().width(w).height(h));
    }

    pub fn destroy_window(&self, win: u32) {
        self.deep.borrow_mut().remove(&win);
        self.unmapped.borrow_mut().remove(&win);
        let _ = self.conn.destroy_window(win);
    }

    /// draw BGRX pixels into the window, in as many requests as needed
    pub fn put_image(&self, win: u32, w: u32, h: u32, pixels: &[u8]) {
        // argb8888 and the ARGB visual are both premultiplied BGRA
        let (depth, gc) = match self.argb {
            Some((_, _, gc32)) if self.deep.borrow().contains(&win) => (32, gc32),
            _ => (self.depth, self.gc),
        };
        let stride = w as usize * 4;
        let max = self.conn.maximum_request_bytes().saturating_sub(64);
        let rows = (max / stride).clamp(1, h as usize);
        let mut y = 0;
        while y < h as usize {
            let n = rows.min(h as usize - y);
            let _ = self.conn.put_image(
                ImageFormat::Z_PIXMAP,
                win,
                gc,
                w as u16,
                n as u16,
                0,
                y as i16,
                0,
                depth,
                &pixels[y * stride..(y + n) * stride],
            );
            y += n;
        }
    }

    pub fn events(&self) -> Vec<Event> {
        let mut out = Vec::new();
        loop {
            let ev = match self.conn.poll_for_event() {
                Ok(Some(ev)) => ev,
                Ok(None) => break,
                Err(_) => {
                    self.lost.set(true);
                    break;
                }
            };
            match ev {
                XEvent::XfixesSelectionNotify(s) if self.which(s.selection).is_some() => {
                    let owner = (s.owner != x11rb::NONE).then_some(s.owner);
                    if owner != Some(self.sel_win) {
                        out.push(Event::ClipboardOwner(
                            self.which(s.selection).unwrap(),
                            owner,
                        ));
                    }
                }
                XEvent::SelectionRequest(r) if self.which(r.selection).is_some() => {
                    out.push(Event::ClipboardRequest(SelectionRequest {
                        which: self.which(r.selection).unwrap(),
                        requestor: r.requestor,
                        selection: r.selection,
                        target: r.target,
                        property: r.property,
                        time: r.time,
                    }))
                }
                XEvent::SelectionNotify(n)
                    if n.requestor == self.sel_win && self.which(n.selection).is_some() =>
                {
                    let which = self.which(n.selection).unwrap();
                    // the target asked for, by the property it was asked
                    // into: some owners answer with another target
                    let target = self
                        .asked
                        .borrow()
                        .get(&n.property)
                        .cloned()
                        .or_else(|| self.atom_name(n.target))
                        .unwrap_or_default();
                    let got = (n.property != x11rb::NONE)
                        .then(|| self.take_property(n.property))
                        .flatten();
                    match got {
                        Some((_, v)) if n.target == self.targets => {
                            let names = v
                                .as_chunks::<4>()
                                .0
                                .iter()
                                .map(|b| u32::from_ne_bytes(*b))
                                .filter_map(|a| self.atom_name(a))
                                .collect();
                            out.push(Event::ClipboardTargets(which, Some(names)));
                        }
                        None if n.target == self.targets => {
                            out.push(Event::ClipboardTargets(which, None))
                        }
                        // large: chunks follow, each as a new value of the
                        // property (deleting it, above, asked for the first)
                        Some((ty, _)) if ty == self.incr => {
                            self.incoming
                                .borrow_mut()
                                .insert(n.property, (which, target, Vec::new()));
                        }
                        got => out.push(Event::ClipboardData(which, target, got.map(|(_, v)| v))),
                    }
                }
                XEvent::PropertyNotify(p)
                    if p.window == self.sel_win
                        && p.state == Property::NEW_VALUE
                        && self.incoming.borrow().contains_key(&p.atom) =>
                {
                    let chunk = self.take_property(p.atom).map(|(_, v)| v);
                    let mut incoming = self.incoming.borrow_mut();
                    let (which, _, data) = incoming.get_mut(&p.atom).unwrap();
                    let which = *which;
                    match chunk {
                        // the empty chunk ends the transfer
                        Some(c) if !c.is_empty() => {
                            let room = MAX_INCOMING.saturating_sub(data.len());
                            data.extend_from_slice(&c[..c.len().min(room)]);
                        }
                        Some(_) => {
                            let (_, target, data) = incoming.remove(&p.atom).unwrap();
                            out.push(Event::ClipboardData(which, target, Some(data)));
                        }
                        None => {
                            let (_, target, _) = incoming.remove(&p.atom).unwrap();
                            out.push(Event::ClipboardData(which, target, None));
                        }
                    }
                }
                XEvent::PropertyNotify(p)
                    if p.window == self.root && p.atom == u32::from(AtomEnum::RESOURCE_MANAGER) =>
                {
                    out.push(Event::ResourcesChanged)
                }
                XEvent::PropertyNotify(p)
                    if p.window == self.root && p.atom == self.atom("_NET_SUPPORTED") =>
                {
                    out.push(Event::WmChanged)
                }
                XEvent::PropertyNotify(p)
                    if p.window == self.root && p.atom == self.xim.servers =>
                {
                    out.push(Event::ImServersChanged)
                }
                // an X client took a chunk of an INCR answer
                XEvent::PropertyNotify(p) if p.state == Property::DELETE => {
                    self.incr_next(p.window, p.atom)
                }
                XEvent::SelectionClear(c) if c.owner == self.sel_win => {
                    if let Some(which) = self.which(c.selection) {
                        out.push(Event::ClipboardLost(which));
                    }
                }
                XEvent::ClientMessage(m) if m.format == 32 && m.type_ == self.xdnd.enter => {
                    let d = m.data.as_data32();
                    // versions before 3 differ; we answer in our own
                    if d[1] >> 24 >= 3 {
                        out.push(Event::DndEnter(m.window, d[0], self.dnd_types(d[0], d)));
                    }
                }
                XEvent::ClientMessage(m) if m.format == 32 && m.type_ == self.xdnd.position => {
                    let d = m.data.as_data32();
                    let (x, y) = ((d[2] >> 16) as i16, (d[2] & 0xffff) as i16);
                    out.push(Event::DndPosition(m.window, d[0], x as i32, y as i32, d[3]));
                }
                XEvent::ClientMessage(m) if m.format == 32 && m.type_ == self.xdnd.leave => {
                    out.push(Event::DndLeave(m.data.as_data32()[0]))
                }
                XEvent::ClientMessage(m) if m.format == 32 && m.type_ == self.xdnd.drop => {
                    let d = m.data.as_data32();
                    out.push(Event::DndDrop(d[0], d[2]))
                }
                // answers to drags WX11 makes on behalf of a Wayland client
                XEvent::ClientMessage(m)
                    if m.format == 32
                        && m.window == self.sel_win
                        && m.type_ == self.xdnd.status =>
                {
                    let d = m.data.as_data32();
                    out.push(Event::DndTargetStatus(d[0], d[1] & 1 != 0))
                }
                XEvent::ClientMessage(m)
                    if m.format == 32
                        && m.window == self.sel_win
                        && m.type_ == self.xdnd.finished =>
                {
                    let d = m.data.as_data32();
                    out.push(Event::DndTargetFinished(d[0], d[1] & 1 != 0))
                }
                XEvent::ClientMessage(m)
                    if m.type_ == self.wm_protocols
                        && m.data.as_data32()[0] == self.wm_delete_window =>
                {
                    out.push(Event::Close(m.window))
                }
                XEvent::PropertyNotify(p) if p.atom == self.atom("_NET_WM_STATE") => {
                    if let Some((max, full)) = self.wm_state(p.window) {
                        out.push(Event::State(p.window, max, full));
                    }
                }
                XEvent::PresentIdleNotify(e) => out.push(Event::PresentIdle(e.pixmap)),
                // the last of a series of exposures: repaint once
                XEvent::Expose(e) if e.count == 0 => out.push(Event::Expose(e.window)),
                XEvent::ConfigureNotify(c) => {
                    out.push(Event::Resized(c.window, c.width as u32, c.height as u32))
                }
                // focus moves between windows (not pointer-only details)
                XEvent::FocusIn(f) if f.detail != NotifyDetail::POINTER => {
                    out.push(Event::Focus(f.event, true))
                }
                XEvent::FocusOut(f) if f.detail != NotifyDetail::POINTER => {
                    out.push(Event::Focus(f.event, false))
                }
                XEvent::KeyPress(k) => out.push(Event::Key(k.event, (&k).into())),
                XEvent::ClientMessage(m)
                    if m.window == self.sel_win && m.type_ == self.xim.xconnect =>
                {
                    if m.format == 32 {
                        out.push(Event::Im(ImEvent::Connected(m.data.as_data32()[0])))
                    }
                }
                XEvent::ClientMessage(m)
                    if m.window == self.sel_win
                        && (m.type_ == self.xim.protocol || m.type_ == self.xim.more) =>
                {
                    out.push(Event::Im(match m.format {
                        8 => {
                            let more = m.type_ == self.xim.more;
                            ImEvent::Part(m.data.as_data8().to_vec(), more)
                        }
                        _ => ImEvent::Message(m.data.as_data32()[1]),
                    }))
                }
                XEvent::DestroyNotify(d) => out.push(Event::Im(ImEvent::Destroyed(d.window))),
                XEvent::KeyRelease(k) => out.push(Event::Key(k.event, (&k).into())),
                XEvent::XinputTouchBegin(t) => out.push(Event::TouchDown(
                    t.event,
                    t.detail,
                    f64::from(t.event_x) / 65536.0,
                    f64::from(t.event_y) / 65536.0,
                    t.time,
                )),
                XEvent::XinputTouchUpdate(t) => out.push(Event::TouchMotion(
                    t.event,
                    t.detail,
                    f64::from(t.event_x) / 65536.0,
                    f64::from(t.event_y) / 65536.0,
                    t.time,
                )),
                XEvent::XinputTouchEnd(t) => out.push(Event::TouchUp(t.event, t.detail, t.time)),
                // (while the pointer is locked: nothing else selects these)
                XEvent::XinputRawMotion(e) => out.extend(self.raw_motion(&e)),
                XEvent::XinputMotion(m) => out.push(Event::LockedMotion(
                    f64::from(m.event_x) / 65536.0,
                    f64::from(m.event_y) / 65536.0,
                )),
                XEvent::XinputButtonPress(b) => out.push(xi2_button(&b, true)),
                XEvent::XinputButtonRelease(b) => out.push(xi2_button(&b, false)),
                XEvent::XinputHierarchy(_) => out.push(Event::TouchDevicesChanged),
                XEvent::ButtonPress(b) => out.push(Event::Button(
                    b.event,
                    b.detail,
                    true,
                    b.event_x as f64,
                    b.event_y as f64,
                    b.time,
                )),
                XEvent::ButtonRelease(b) => out.push(Event::Button(
                    b.event,
                    b.detail,
                    false,
                    b.event_x as f64,
                    b.event_y as f64,
                    b.time,
                )),
                XEvent::MotionNotify(m) => out.push(Event::Motion(
                    m.event,
                    m.event_x as f64,
                    m.event_y as f64,
                    m.time,
                )),
                // crossings caused by grabbing or ungrabbing are not the
                // pointer moving (a popup's grab starts with one)
                XEvent::EnterNotify(e) if e.mode == NotifyMode::NORMAL => out.push(Event::Enter(
                    e.event,
                    e.event_x as f64,
                    e.event_y as f64,
                    e.time,
                )),
                XEvent::LeaveNotify(e) if e.mode == NotifyMode::NORMAL => {
                    out.push(Event::Leave(e.event, e.time))
                }
                _ => {}
            }
        }
        out
    }
}

/// a MIME type or X target for text
pub fn is_text(name: &str) -> bool {
    matches!(name, "UTF8_STRING" | "TEXT" | "STRING" | "text/plain")
        || name.starts_with("text/plain;")
}
