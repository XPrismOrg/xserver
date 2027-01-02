// SPDX-License-Identifier: MIT
//
// A minimal Wayland client for WX11's tests: one xdg_toplevel filled with
// a colour, from an shm buffer. Prints what happens on stdout, one line
// each: "drawn W H" once the compositor shows a frame, "configure W H"
// for a size asked for, "closed" when asked to close (then exits), and the
// input it gets: "keymap", "keyboard enter|leave", "key CODE pressed|released"
// (evdev codes), "modifiers DEPRESSED", "pointer enter X Y", "pointer leave",
// "motion X Y", "button CODE pressed|released", "axis vertical|horizontal V";
// "output W H" and "output size MMW MMH" for the wl_output, "surface
// enter output" when its window is on it.
//
// With --popup WxH+X+Y it opens a popup at X, Y of the window once that is
// drawn, or, with --grab, as a grabbing menu when the window is clicked:
// "popup configure X Y W H", "popup drawn", "popup done"; input events on
// the popup say "popup" ("pointer enter popup X Y", "keyboard enter popup").
//
// --security-context APP_ID acts as a sandbox would: it registers a
// wp_security_context_v1 listener for APP_ID, then runs through it.
//
// --alpha draws an argb8888 buffer; --color then takes AARRGGBB
// (premultiplied).
//
// --copy TEXT puts TEXT on the clipboard once the window has the keyboard
// ("copied"; "sent" when someone pasted it); --paste prints every clipboard
// text it is offered ("pasted TEXT"). With --primary both use the primary
// selection (zwp_primary_selection_v1) instead of the clipboard.
// --mime TYPE copies and pastes TYPE instead of UTF-8 text; a paste that is
// not text prints "pasted-bin LENGTH SUM" (SUM: the bytes added up).
// --copy-bytes N copies N bytes of a pattern (byte i is i * 7 % 251).
// --paste also prints each type it is offered ("offer TYPE").
// --drop takes drags dropped on the window in the --mime type (UTF-8 text
// by default): "drag enter TYPES" (the types, comma-separated), "drag
// leave", "dropped TEXT".
// --drag TEXT starts a drag of TEXT (in the --mime type) when a button
// goes down on the window, and prints what its source is told: "drag
// target TYPE" (or "drag target none"), "drag sent" (a drop target read
// it), "drag dropped", "drag finished", "drag cancelled".
// --paste-late MS waits MS milliseconds before reading a paste and then
// prints only its length ("pasted-late N"); --copy-stall never writes
// what it is asked to send, nor closes the pipe ("send stalled").
// --dmabuf CARD draws the window with dma-bufs (zwp_linux_dmabuf_v1):
// DRM dumb buffers of CARD (a /dev/dri/card node), linear. It prints
// "dmabuf created" for each new buffer, "dmabuf failed" if the compositor
// refused one (then it draws with shm), "no dmabuf" without the global,
// and "dmabuf released" when a buffer comes back. --frames N draws N more
// frames after the first (color 0000ff, the last one --color), reusing
// released buffers (at most two are made: a frame waits for one to come
// back). --dmabuf-bad gives the buffers a wrong stride. "dmabuf modifier
// M" says the modifier used: linear (0) if offered, else the implicit one.
// --lock locks the pointer to the window, --confine keeps it inside:
// "locked", "unlocked", "confined", "unconfined", and how the mouse moves,
// "relative DX DY RAWDX RAWDY". Pressing A gives it up, with --hint X,Y
// asking for the pointer to be there afterwards. --oneshot asks once only.
// --idle-inhibit keeps the screen on ("inhibiting"), until A is pressed.
// --text X,Y,W,H uses the input method (zwp_text_input_v3), with the cursor
// there in the window: "text enter", "text leave", "preedit CURSOR TEXT",
// "commit TEXT" ("preedit none": nothing is being composed), as they apply
// with each done. --password says that the field is one.
// --fractional draws at the scale it is told ("scale N", in 1/120;
// wp_fractional_scale_v1), --buffer-scale N with buffers N times as large.
// --checker makes every other pixel of the buffers black.
// "output scale N" is the wl_output's.
// --shadow L,R,T,B draws a black shadow around the window, which has --size,
// and calls only the window its geometry; input goes through the shadow.
// --step N keeps to sizes that are multiples of N, as a terminal does, and
// --min WxH and --max WxH tell the limits of the size. --decoration
// client|server asks for that title bar (xdg-decoration); "decoration client"
// and "decoration server" say what was agreed. "activated" comes with a
// configure of the active window.
//
//   wx11-test-client [--title T] [--app-id ID] [--color RRGGBB] [--size WxH]
//                    [--popup WxH+X+Y [--popup-color RRGGBB] [--grab] [--popup-slide]]
//                    [--copy TEXT | --copy-bytes N [--copy-stall]]
//                    [--paste [--paste-late MS]] [--drop] [--drag TEXT] [--mime TYPE]
//                    [--primary] [--alpha] [--cursor RRGGBB] [--move] [--maximize] [--fullscreen] [--minimize]
//                    [--security-context APP_ID]
//                    [--lock | --confine] [--oneshot] [--hint X,Y] [--idle-inhibit]
//                    [--fractional | --buffer-scale N] [--checker]
//                    [--text X,Y,W,H [--password]]
//                    [--shadow L,R,T,B] [--step N] [--min WxH] [--max WxH] [--decoration WHO]
//                    [--dmabuf CARD [--frames N] [--dmabuf-bad]]

use std::fs::File;
use std::io::Write;
use std::os::fd::AsFd;

use wayland_client::protocol::{
    wl_buffer, wl_callback, wl_compositor, wl_data_device, wl_data_device_manager, wl_data_offer,
    wl_data_source, wl_keyboard, wl_output, wl_pointer, wl_region, wl_registry, wl_seat, wl_shm,
    wl_shm_pool, wl_subcompositor, wl_subsurface, wl_surface, wl_touch,
};
use wayland_client::{
    delegate_noop, event_created_child, Connection, Dispatch, QueueHandle, WEnum,
};
use wayland_protocols::wp::fractional_scale::v1::client::{
    wp_fractional_scale_manager_v1, wp_fractional_scale_v1,
};
use wayland_protocols::wp::idle_inhibit::zv1::client::{
    zwp_idle_inhibit_manager_v1, zwp_idle_inhibitor_v1,
};
use wayland_protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_buffer_params_v1, zwp_linux_dmabuf_v1,
};
use wayland_protocols::wp::pointer_constraints::zv1::client::{
    zwp_confined_pointer_v1, zwp_locked_pointer_v1, zwp_pointer_constraints_v1,
};
use wayland_protocols::wp::primary_selection::zv1::client::{
    zwp_primary_selection_device_manager_v1, zwp_primary_selection_device_v1,
    zwp_primary_selection_offer_v1, zwp_primary_selection_source_v1,
};
use wayland_protocols::wp::relative_pointer::zv1::client::{
    zwp_relative_pointer_manager_v1, zwp_relative_pointer_v1,
};
use wayland_protocols::wp::security_context::v1::client::{
    wp_security_context_manager_v1, wp_security_context_v1,
};
use wayland_protocols::wp::text_input::zv3::client::{
    zwp_text_input_manager_v3, zwp_text_input_v3,
};
use wayland_protocols::wp::viewporter::client::{wp_viewport, wp_viewporter};
use wayland_protocols::xdg::decoration::zv1::client::{
    zxdg_decoration_manager_v1, zxdg_toplevel_decoration_v1,
};
use wayland_protocols::xdg::shell::client::{
    xdg_popup, xdg_positioner, xdg_surface, xdg_toplevel, xdg_wm_base,
};

/// --popup: size, position in the window, colour, grab
struct PopupSpec {
    size: (i32, i32),
    at: (i32, i32),
    color: u32,
    grab: bool,
    /// may be slid to stay on the screen (--popup-slide)
    slide: bool,
}

/// --subsurface: size, place in the window, colour, synchronized or not,
/// and the colour it changes to on its own after the first frame
struct SubSpec {
    size: (i32, i32),
    at: (i32, i32),
    color: u32,
    desync: bool,
    recolor: Option<u32>,
    input_none: bool,
}

/// --shadow, --step, --min, --max, --decoration
#[derive(Default)]
struct Window {
    /// left, right, top, bottom
    shadow: [i32; 4],
    step: i32,
    min: Option<(i32, i32)>,
    max: Option<(i32, i32)>,
    decoration: Option<zxdg_toplevel_decoration_v1::Mode>,
    manager: Option<zxdg_decoration_manager_v1::ZxdgDecorationManagerV1>,
}

impl Window {
    fn has_shadow(&self) -> bool {
        self.shadow != [0; 4]
    }

    /// the size of the surface for a window of this size
    fn surface(&self, (w, h): (i32, i32)) -> (i32, i32) {
        let [left, right, top, bottom] = self.shadow;
        (w + left + right, h + top + bottom)
    }

    /// the size this client takes when asked for (w, h)
    fn taken(&self, (w, h): (i32, i32)) -> (i32, i32) {
        let step = self.step.max(1);
        let keep = |v: i32| (v / step * step).max(step);
        (keep(w), keep(h))
    }
}

/// --lock, --confine, --oneshot, --hint
#[derive(Default)]
struct LockMe {
    lock: bool,
    confine: bool,
    oneshot: bool,
    hint: Option<(f64, f64)>,
    constraints: Option<zwp_pointer_constraints_v1::ZwpPointerConstraintsV1>,
    relative: Option<zwp_relative_pointer_manager_v1::ZwpRelativePointerManagerV1>,
    locked: Option<zwp_locked_pointer_v1::ZwpLockedPointerV1>,
    confined: Option<zwp_confined_pointer_v1::ZwpConfinedPointerV1>,
}

impl LockMe {
    fn start(
        &mut self,
        pointer: &wl_pointer::WlPointer,
        surface: &wl_surface::WlSurface,
        qh: &QueueHandle<App>,
    ) {
        if !(self.lock || self.confine) || self.locked.is_some() || self.confined.is_some() {
            return;
        }
        let (Some(constraints), Some(relative)) = (&self.constraints, &self.relative) else {
            return say("no pointer constraints".into());
        };
        relative.get_relative_pointer(pointer, qh, ());
        let lifetime = if self.oneshot {
            zwp_pointer_constraints_v1::Lifetime::Oneshot
        } else {
            zwp_pointer_constraints_v1::Lifetime::Persistent
        };
        if self.lock {
            let l = constraints.lock_pointer(surface, pointer, None, lifetime, qh, ());
            self.locked = Some(l);
        } else {
            let c = constraints.confine_pointer(surface, pointer, None, lifetime, qh, ());
            self.confined = Some(c);
        }
    }

    fn stop(&mut self, surface: Option<&wl_surface::WlSurface>) {
        if let (Some(l), Some((x, y)), Some(surface)) = (&self.locked, self.hint, surface) {
            l.set_cursor_position_hint(x, y);
            surface.commit();
        }
        if let Some(l) = &self.locked {
            l.destroy();
        }
        if let Some(c) = &self.confined {
            c.destroy();
        }
    }
}

impl Dispatch<zwp_locked_pointer_v1::ZwpLockedPointerV1, ()> for App {
    fn event(
        _: &mut App,
        _: &zwp_locked_pointer_v1::ZwpLockedPointerV1,
        event: zwp_locked_pointer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
        match event {
            zwp_locked_pointer_v1::Event::Locked => say("locked".into()),
            zwp_locked_pointer_v1::Event::Unlocked => say("unlocked".into()),
            _ => {}
        }
    }
}

impl Dispatch<zwp_confined_pointer_v1::ZwpConfinedPointerV1, ()> for App {
    fn event(
        _: &mut App,
        _: &zwp_confined_pointer_v1::ZwpConfinedPointerV1,
        event: zwp_confined_pointer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
        match event {
            zwp_confined_pointer_v1::Event::Confined => say("confined".into()),
            zwp_confined_pointer_v1::Event::Unconfined => say("unconfined".into()),
            _ => {}
        }
    }
}

impl Dispatch<zwp_relative_pointer_v1::ZwpRelativePointerV1, ()> for App {
    fn event(
        _: &mut App,
        _: &zwp_relative_pointer_v1::ZwpRelativePointerV1,
        event: zwp_relative_pointer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
        if let zwp_relative_pointer_v1::Event::RelativeMotion {
            dx,
            dy,
            dx_unaccel,
            dy_unaccel,
            ..
        } = event
        {
            say(format!("relative {dx} {dy} {dx_unaccel} {dy_unaccel}"));
        }
    }
}

delegate_noop!(App: ignore wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1);
delegate_noop!(App: ignore wp_viewporter::WpViewporter);
delegate_noop!(App: ignore zxdg_decoration_manager_v1::ZxdgDecorationManagerV1);
delegate_noop!(App: ignore wp_viewport::WpViewport);
delegate_noop!(App: ignore zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1);
delegate_noop!(App: ignore zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1);
delegate_noop!(App: ignore zwp_pointer_constraints_v1::ZwpPointerConstraintsV1);
delegate_noop!(App: ignore zwp_relative_pointer_manager_v1::ZwpRelativePointerManagerV1);

/// --text, --password
#[derive(Default)]
struct Text {
    cursor: Option<[i32; 4]>,
    password: bool,
    manager: Option<zwp_text_input_manager_v3::ZwpTextInputManagerV3>,
    commits: u32,
    /// until done: the composed text with its cursor, and the typed text
    preedit: Option<(String, i32)>,
    commit: Option<String>,
    composing: bool,
}

delegate_noop!(App: ignore zwp_text_input_manager_v3::ZwpTextInputManagerV3);

impl Dispatch<zwp_text_input_v3::ZwpTextInputV3, ()> for App {
    fn event(
        app: &mut App,
        input: &zwp_text_input_v3::ZwpTextInputV3,
        event: zwp_text_input_v3::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
        use zwp_text_input_v3::{ContentHint, ContentPurpose, Event};
        let t = &mut app.text;
        match event {
            Event::Enter { .. } => {
                input.enable();
                let [x, y, w, h] = t.cursor.unwrap();
                input.set_cursor_rectangle(x, y, w, h);
                if t.password {
                    input.set_content_type(ContentHint::None, ContentPurpose::Password);
                }
                input.commit();
                t.commits += 1;
                say("text enter".into());
            }
            Event::Leave { .. } => {
                input.disable();
                input.commit();
                t.commits += 1;
                say("text leave".into());
            }
            Event::PreeditString {
                text, cursor_begin, ..
            } => t.preedit = text.map(|t| (t, cursor_begin)),
            Event::CommitString { text } => t.commit = text,
            Event::Done { serial } => {
                if serial != t.commits {
                    say(format!("text serial {serial}, not {}", t.commits));
                }
                if let Some(text) = t.commit.take() {
                    say(format!("commit {text}"));
                }
                match t.preedit.take() {
                    Some((text, cursor)) => {
                        t.composing = true;
                        say(format!("preedit {cursor} {text}"));
                    }
                    None if t.composing => {
                        t.composing = false;
                        say("preedit none".into());
                    }
                    None => {}
                }
            }
            _ => {}
        }
    }
}

/// --fractional, --buffer-scale, --checker
struct Scaling {
    fractional: bool,
    /// in 1/120
    scale: i32,
    buffer_scale: i32,
    checker: bool,
    manager: Option<wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1>,
    viewporter: Option<wp_viewporter::WpViewporter>,
    viewports: Vec<(wl_surface::WlSurface, wp_viewport::WpViewport)>,
}

impl Scaling {
    /// the buffer size for a surface of w x h, which is told about it
    fn buffer(
        &mut self,
        surface: &wl_surface::WlSurface,
        (w, h): (i32, i32),
        qh: &QueueHandle<App>,
    ) -> (i32, i32) {
        if !self.fractional {
            let n = self.buffer_scale;
            if n > 1 {
                surface.set_buffer_scale(n);
            }
            return (w * n, h * n);
        }
        if !self.viewports.iter().any(|(s, _)| s == surface) {
            let v = self.viewporter.as_ref().expect("no wp_viewporter");
            let v = v.get_viewport(surface, qh, ());
            self.viewports.push((surface.clone(), v));
        }
        let (_, v) = self.viewports.iter().find(|(s, _)| s == surface).unwrap();
        v.set_destination(w, h);
        let px = |v: i32| (v * self.scale + 60) / 120;
        (px(w), px(h))
    }

    fn pixels(&self, (w, h): (i32, i32), color: u32) -> Vec<u8> {
        (0..w * h)
            .map(|i| match self.checker && (i % w + i / w) % 2 == 1 {
                true => color & 0xff00_0000,
                false => color,
            })
            .flat_map(u32::to_le_bytes)
            .collect()
    }
}

impl Dispatch<wp_fractional_scale_v1::WpFractionalScaleV1, ()> for App {
    fn event(
        app: &mut App,
        _: &wp_fractional_scale_v1::WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<App>,
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
            say(format!("scale {scale}"));
            let first = app.scaling.scale == 0;
            app.scaling.scale = scale as i32;
            if !first {
                app.draw(qh);
            }
        }
    }
}

struct App {
    scaling: Scaling,
    window: Window,
    text: Text,
    subcompositor: Option<wl_subcompositor::WlSubcompositor>,
    sub_spec: Option<SubSpec>,
    sub: Option<(wl_surface::WlSurface, wl_subsurface::WlSubsurface)>,
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
    seat: Option<wl_seat::WlSeat>,
    want_touch: bool,
    touch: Option<wl_touch::WlTouch>,
    surface: Option<wl_surface::WlSurface>,
    xdg_surface: Option<xdg_surface::XdgSurface>,
    size: (i32, i32),
    asked: Option<(i32, i32)>,
    color: u32,
    exit: bool,
    popup_spec: Option<PopupSpec>,
    popup: Option<(
        wl_surface::WlSurface,
        xdg_surface::XdgSurface,
        xdg_popup::XdgPopup,
    )>,
    popup_opened: bool,
    data_manager: Option<wl_data_device_manager::WlDataDeviceManager>,
    data_device: Option<wl_data_device::WlDataDevice>,
    copy: Option<String>,
    paste: bool,
    /// --drop
    drop_target: bool,
    /// --drag TEXT
    drag: Option<String>,
    /// the types of the newest data offer
    offer_mimes: Vec<String>,
    drag_offer: Option<wl_data_offer::WlDataOffer>,
    alpha: bool,
    primary: bool,
    /// --cursor RRGGBB
    cursor: Option<u32>,
    /// --move: drag the window by its surface
    move_me: bool,
    lock: LockMe,
    idle_inhibit: bool,
    idle_manager: Option<zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1>,
    inhibitor: Option<zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1>,
    toplevel: Option<xdg_toplevel::XdgToplevel>,
    primary_manager:
        Option<zwp_primary_selection_device_manager_v1::ZwpPrimarySelectionDeviceManagerV1>,
    primary_device: Option<zwp_primary_selection_device_v1::ZwpPrimarySelectionDeviceV1>,
    /// --dmabuf
    dmabuf: Option<Dmabufs>,
    dmabuf_global: Option<zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1>,
    /// --frames: frames still to draw
    frames: u32,
}

const DRM_FORMAT_XRGB8888: u32 = 0x3432_5258; // "XR24"
const DRM_FORMAT_ARGB8888: u32 = 0x3432_5241; // "AR24"
const DRM_FORMAT_MOD_LINEAR: u64 = 0;
const DRM_FORMAT_MOD_INVALID: u64 = 0x00ff_ffff_ffff_ffff;

/// --dmabuf: the card, the modifiers offered for our format, the buffers
struct Dmabufs {
    path: String,
    /// opened once the compositor offers dma-bufs
    card: Option<File>,
    /// a frame waiting for a buffer to come back (at most two are made)
    pending: Option<((i32, i32), u32)>,
    bad: bool,
    modifiers: Vec<u64>,
    bufs: Vec<DumbBuffer>,
    /// the compositor refused one: shm from then on
    failed: bool,
}

/// a DRM dumb buffer, mapped, and its wl_buffer once created
struct DumbBuffer {
    size: (i32, i32),
    pitch: u32,
    map: *mut u8,
    len: usize,
    fd: std::os::fd::OwnedFd,
    buffer: Option<wl_buffer::WlBuffer>,
    busy: bool,
}

/// user data of the wl_buffers of dma-bufs (found by object in bufs)
struct DmabufTag;

fn drm_ioctl<T>(card: &File, request: libc::c_ulong, arg: &mut T) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    loop {
        let r = unsafe { libc::ioctl(card.as_raw_fd(), request as _, arg as *mut T) };
        if r == 0 {
            return Ok(());
        }
        let e = std::io::Error::last_os_error();
        if e.kind() != std::io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
}

impl DumbBuffer {
    fn new(card: &File, (w, h): (i32, i32)) -> std::io::Result<DumbBuffer> {
        use std::os::fd::FromRawFd;
        // struct drm_mode_create_dumb: height, width, bpp, flags; out:
        // handle, pitch, size
        #[repr(C)]
        struct CreateDumb {
            height: u32,
            width: u32,
            bpp: u32,
            flags: u32,
            handle: u32,
            pitch: u32,
            size: u64,
        }
        #[repr(C)]
        struct MapDumb {
            handle: u32,
            pad: u32,
            offset: u64,
        }
        #[repr(C)]
        struct PrimeHandle {
            handle: u32,
            flags: u32,
            fd: i32,
        }
        let mut create = CreateDumb {
            height: h as u32,
            width: w as u32,
            bpp: 32,
            flags: 0,
            handle: 0,
            pitch: 0,
            size: 0,
        };
        drm_ioctl(card, 0xC020_64B2, &mut create)?; // DRM_IOCTL_MODE_CREATE_DUMB
        let mut map = MapDumb {
            handle: create.handle,
            pad: 0,
            offset: 0,
        };
        drm_ioctl(card, 0xC010_64B3, &mut map)?; // DRM_IOCTL_MODE_MAP_DUMB
        let mut prime = PrimeHandle {
            handle: create.handle,
            flags: libc::O_CLOEXEC as u32 | libc::O_RDWR as u32,
            fd: -1,
        };
        drm_ioctl(card, 0xC00C_642D, &mut prime)?; // DRM_IOCTL_PRIME_HANDLE_TO_FD
        use std::os::fd::AsRawFd;
        let len = create.size as usize;
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                card.as_raw_fd(),
                map.offset as libc::off_t,
            )
        };
        if ptr == libc::MAP_FAILED {
            return Err(std::io::Error::last_os_error());
        }
        Ok(DumbBuffer {
            size: (w, h),
            pitch: create.pitch,
            map: ptr as *mut u8,
            len,
            fd: unsafe { std::os::fd::OwnedFd::from_raw_fd(prime.fd) },
            buffer: None,
            busy: false,
        })
    }

    fn fill(&mut self, color: u32) {
        let (w, h) = (self.size.0 as usize, self.size.1 as usize);
        let px = color.to_le_bytes();
        for y in 0..h {
            let row = unsafe {
                std::slice::from_raw_parts_mut(self.map.add(y * self.pitch as usize), w * 4)
            };
            for p in row.as_chunks_mut::<4>().0 {
                *p = px;
            }
        }
        debug_assert!(h * self.pitch as usize <= self.len);
    }
}

const TEXT: &str = "text/plain;charset=utf-8";

/// --mime: the type copied and pasted
static MIME: std::sync::OnceLock<String> = std::sync::OnceLock::new();
fn mime() -> String {
    MIME.get().cloned().unwrap_or_else(|| TEXT.to_string())
}

/// --copy-bytes N: the pattern copied
fn pattern(n: usize) -> Vec<u8> {
    (0..n).map(|i| (i * 7 % 251) as u8).collect()
}
static COPY_BYTES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// --paste-late: milliseconds before reading a paste, 0 for at once
static PASTE_LATE_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// --copy-stall
static COPY_STALL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// a source's Send: write the text, or with --copy-stall keep the pipe
/// open without writing
fn send_copy(fd: std::os::fd::OwnedFd, text: &str) {
    if COPY_STALL.load(std::sync::atomic::Ordering::Relaxed) {
        std::mem::forget(fd);
        say("send stalled".into());
        return;
    }
    let n = COPY_BYTES.load(std::sync::atomic::Ordering::Relaxed);
    let data = if n > 0 {
        pattern(n)
    } else {
        text.as_bytes().to_vec()
    };
    // in a thread: a large copy fills the pipe before the reader drains it
    std::thread::spawn(move || {
        let _ = File::from(fd).write_all(&data);
        say("sent".into());
    });
}

fn say(line: String) {
    let mut out = std::io::stdout();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

impl App {
    fn draw(&mut self, qh: &QueueHandle<App>) {
        let surface = self.surface.clone().unwrap();
        if let (Some(spec), None) = (&self.sub_spec, &self.sub) {
            let sc = self.subcompositor.as_ref().expect("no wl_subcompositor");
            let child = self.compositor.as_ref().unwrap().create_surface(qh, ());
            let sub = sc.get_subsurface(&child, &surface, qh, ());
            sub.set_position(spec.at.0, spec.at.1);
            if spec.desync {
                sub.set_desync();
            }
            if spec.input_none {
                let region = self.compositor.as_ref().unwrap().create_region(qh, ());
                child.set_input_region(Some(&region));
                region.destroy();
            }
            // synchronized: shown with the parent's next commit
            let (size, color) = (spec.size, spec.color);
            self.fill(&child, size, color, qh);
            child.commit();
            self.sub = Some((child, sub));
        }
        if let Some(xs) = self
            .xdg_surface
            .clone()
            .filter(|_| self.window.has_shadow())
        {
            let [left, _, top, _] = self.window.shadow;
            xs.set_window_geometry(left, top, self.size.0, self.size.1);
            let region = self.compositor.as_ref().unwrap().create_region(qh, ());
            region.add(left, top, self.size.0, self.size.1);
            surface.set_input_region(Some(&region));
            region.destroy();
        }
        self.paint(&surface, self.size, self.color, false, qh);
    }

    /// attach a buffer of color to surface (no commit)
    fn fill(
        &mut self,
        surface: &wl_surface::WlSurface,
        size: (i32, i32),
        color: u32,
        qh: &QueueHandle<App>,
    ) {
        let (w, h) = self.scaling.buffer(surface, size, qh);
        let stride = w * 4;
        let len = (stride * h) as usize;
        let file = shm_file(len);
        let data = self.scaling.pixels((w, h), color);
        (&file).write_all(&data).expect("shm write");
        let pool = self
            .shm
            .as_ref()
            .unwrap()
            .create_pool(file.as_fd(), len as i32, qh, ());
        let buffer = pool.create_buffer(0, w, h, stride, wl_shm::Format::Xrgb8888, qh, ());
        pool.destroy();
        surface.attach(Some(&buffer), 0, 0);
        surface.damage_buffer(0, 0, w, h);
    }

    fn is_main(&self, surface: &wl_surface::WlSurface) -> bool {
        self.surface.as_ref() == Some(surface)
    }

    /// --dmabuf: fill a free dumb buffer (made if none is) and show it;
    /// a new buffer is shown once the compositor made its wl_buffer
    fn paint_dmabuf(&mut self, size: (i32, i32), color: u32, qh: &QueueHandle<App>) {
        let format = if self.alpha {
            DRM_FORMAT_ARGB8888
        } else {
            DRM_FORMAT_XRGB8888
        };
        let Some(global) = self.dmabuf_global.clone() else {
            return;
        };
        let d = self.dmabuf.as_mut().unwrap();
        let free = d
            .bufs
            .iter()
            .position(|b| !b.busy && b.size == size && b.buffer.is_some());
        let i = match free {
            Some(i) => i,
            // two in use: the next frame waits for one to come back
            None if d.bufs.len() >= 2 => {
                d.pending = Some((size, color));
                return;
            }
            None => {
                let b = DumbBuffer::new(d.card.as_ref().unwrap(), size).expect("dumb buffer");
                d.bufs.push(b);
                d.bufs.len() - 1
            }
        };
        let b = &mut d.bufs[i];
        b.fill(color);
        b.busy = true;
        if b.buffer.is_some() {
            self.show_dmabuf(i, qh);
            return;
        }
        let modifier = if d.modifiers.contains(&DRM_FORMAT_MOD_LINEAR) {
            DRM_FORMAT_MOD_LINEAR
        } else {
            DRM_FORMAT_MOD_INVALID
        };
        say(format!("dmabuf modifier {modifier:#x}"));
        let stride = if d.bad { 4 } else { b.pitch };
        let params = global.create_params(qh, i);
        params.add(
            b.fd.as_fd(),
            0,
            0,
            stride,
            (modifier >> 32) as u32,
            modifier as u32,
        );
        params.create(
            size.0,
            size.1,
            format,
            zwp_linux_buffer_params_v1::Flags::empty(),
        );
    }

    fn show_dmabuf(&mut self, i: usize, qh: &QueueHandle<App>) {
        let surface = self.surface.clone().unwrap();
        let b = &self.dmabuf.as_ref().unwrap().bufs[i];
        let (w, h) = b.size;
        surface.attach(b.buffer.as_ref(), 0, 0);
        surface.damage_buffer(0, 0, w, h);
        surface.frame(qh, (w, h, false));
        surface.commit();
    }

    fn is_sub(&self, surface: &wl_surface::WlSurface) -> bool {
        self.sub.as_ref().is_some_and(|(s, _)| s == surface)
    }

    /// fill surface with color; the frame callback says which surface
    fn paint(
        &mut self,
        surface: &wl_surface::WlSurface,
        (w, h): (i32, i32),
        color: u32,
        popup: bool,
        qh: &QueueHandle<App>,
    ) {
        if !popup && self.dmabuf.as_ref().is_some_and(|d| !d.failed) && self.is_main(surface) {
            self.paint_dmabuf((w, h), color, qh);
            return;
        }
        let shown = (w, h);
        let shadow = !popup && self.window.has_shadow();
        let all = match shadow {
            true => self.window.surface(shown),
            false => shown,
        };
        let (w, h) = self.scaling.buffer(surface, all, qh);
        let stride = w * 4;
        let len = (stride * h) as usize;
        let file = shm_file(len);
        {
            let mut data = self.scaling.pixels((w, h), color);
            if shadow {
                // half transparent black around the window (not scaled)
                let [left, right, top, bottom] = self.window.shadow;
                for (i, pixel) in data.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                    let (x, y) = (i as i32 % w, i as i32 / w);
                    if x < left || y < top || x >= w - right || y >= h - bottom {
                        *pixel = [0, 0, 0, 0x80];
                    }
                }
            }
            (&file).write_all(&data).expect("shm write");
        }
        let shm = self.shm.as_ref().unwrap();
        let pool = shm.create_pool(file.as_fd(), len as i32, qh, ());
        let format = if self.alpha {
            wl_shm::Format::Argb8888
        } else {
            wl_shm::Format::Xrgb8888
        };
        let buffer = pool.create_buffer(0, w, h, stride, format, qh, ());
        pool.destroy();
        surface.attach(Some(&buffer), 0, 0);
        surface.damage_buffer(0, 0, w, h);
        surface.frame(qh, (shown.0, shown.1, popup));
        surface.commit();
    }

    /// open the --popup, grabbing with serial if given
    fn open_popup(&mut self, qh: &QueueHandle<App>, grab: Option<u32>) {
        let Some(spec) = &self.popup_spec else {
            return;
        };
        if self.popup_opened {
            return;
        }
        self.popup_opened = true;
        let wm = self.wm_base.as_ref().unwrap();
        let positioner = wm.create_positioner(qh, ());
        positioner.set_size(spec.size.0, spec.size.1);
        positioner.set_anchor_rect(spec.at.0, spec.at.1, 1, 1);
        positioner.set_anchor(xdg_positioner::Anchor::TopLeft);
        positioner.set_gravity(xdg_positioner::Gravity::BottomRight);
        if spec.slide {
            positioner.set_constraint_adjustment(
                xdg_positioner::ConstraintAdjustment::SlideX
                    | xdg_positioner::ConstraintAdjustment::SlideY,
            );
        }
        let surface = self.compositor.as_ref().unwrap().create_surface(qh, ());
        let xs = wm.get_xdg_surface(&surface, qh, true);
        let popup = xs.get_popup(self.xdg_surface.as_ref(), &positioner, qh, ());
        positioner.destroy();
        if let (Some(serial), Some(seat)) = (grab, &self.seat) {
            popup.grab(seat, serial);
        }
        surface.commit();
        self.popup = Some((surface, xs, popup));
    }

    fn is_popup(&self, surface: &wl_surface::WlSurface) -> bool {
        self.popup.as_ref().is_some_and(|(s, _, _)| s == surface)
    }
}

fn shm_file(len: usize) -> File {
    let dir = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into());
    let path = format!("{dir}/wx11-test-client-{}-{len}", std::process::id());
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(&path)
        .expect("shm file");
    let _ = std::fs::remove_file(&path);
    file
}

impl Dispatch<wl_registry::WlRegistry, ()> for App {
    fn event(
        app: &mut App,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<App>,
    ) {
        if let wl_registry::Event::Global {
            name, interface, ..
        } = event
        {
            match interface.as_str() {
                "wl_compositor" => app.compositor = Some(registry.bind(name, 4, qh, ())),
                "wl_shm" => app.shm = Some(registry.bind(name, 1, qh, ())),
                "wl_subcompositor" => app.subcompositor = Some(registry.bind(name, 1, qh, ())),
                "xdg_wm_base" => app.wm_base = Some(registry.bind(name, 1, qh, ())),
                "zwp_pointer_constraints_v1" => {
                    app.lock.constraints = Some(registry.bind(name, 1, qh, ()))
                }
                "wp_fractional_scale_manager_v1" => {
                    app.scaling.manager = Some(registry.bind(name, 1, qh, ()))
                }
                "zwp_text_input_manager_v3" => {
                    app.text.manager = Some(registry.bind(name, 1, qh, ()))
                }
                "zxdg_decoration_manager_v1" => {
                    app.window.manager = Some(registry.bind(name, 1, qh, ()))
                }
                "wp_viewporter" => app.scaling.viewporter = Some(registry.bind(name, 1, qh, ())),
                "zwp_idle_inhibit_manager_v1" => {
                    app.idle_manager = Some(registry.bind(name, 1, qh, ()))
                }
                "zwp_relative_pointer_manager_v1" => {
                    app.lock.relative = Some(registry.bind(name, 1, qh, ()))
                }
                "wl_seat" => app.seat = Some(registry.bind(name, 5, qh, ())),
                "wl_output" => {
                    let _: wl_output::WlOutput = registry.bind(name, 2, qh, ());
                }
                "wl_data_device_manager" => app.data_manager = Some(registry.bind(name, 3, qh, ())),
                // version 3: the formats come as modifier events
                "zwp_linux_dmabuf_v1" if app.dmabuf.is_some() => {
                    app.dmabuf_global = Some(registry.bind(name, 3, qh, ()))
                }
                "zwp_primary_selection_device_manager_v1" => {
                    app.primary_manager = Some(registry.bind(name, 1, qh, ()))
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for App {
    fn event(
        _: &mut App,
        wm: &xdg_wm_base::XdgWmBase,
        event: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm.pong(serial);
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, bool> for App {
    fn event(
        app: &mut App,
        xs: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        popup: &bool,
        _: &Connection,
        qh: &QueueHandle<App>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            xs.ack_configure(serial);
            if *popup {
                let spec = app.popup_spec.as_ref().unwrap();
                let surface = app.popup.as_ref().unwrap().0.clone();
                app.paint(&surface, spec.size, spec.color, true, qh);
                return;
            }
            if let Some((w, h)) = app.asked.take() {
                if w > 0 && h > 0 {
                    app.size = app.window.taken((w, h));
                }
            }
            app.draw(qh);
        }
    }
}

impl Dispatch<xdg_toplevel::XdgToplevel, ()> for App {
    fn event(
        app: &mut App,
        _: &xdg_toplevel::XdgToplevel,
        event: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
        match event {
            xdg_toplevel::Event::Configure {
                width,
                height,
                states,
            } => {
                // 1 maximized, 2 fullscreen, 4 activated
                for s in states.as_chunks::<4>().0 {
                    match u32::from_ne_bytes(*s) {
                        1 => say("maximized".into()),
                        2 => say("fullscreen".into()),
                        4 => say("activated".into()),
                        _ => {}
                    }
                }
                if width > 0 && height > 0 {
                    say(format!("configure {width} {height}"));
                }
                app.asked = Some((width, height));
            }
            xdg_toplevel::Event::Close => {
                say("closed".into());
                app.exit = true;
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_callback::WlCallback, (i32, i32, bool)> for App {
    fn event(
        app: &mut App,
        _: &wl_callback::WlCallback,
        event: wl_callback::Event,
        &(w, h, popup): &(i32, i32, bool),
        _: &Connection,
        qh: &QueueHandle<App>,
    ) {
        if let wl_callback::Event::Done { .. } = event {
            if popup {
                say("popup drawn".into());
                return;
            }
            say(format!("drawn {w} {h}"));
            // --frames: the next one (the last in --color)
            if app.frames > 0 {
                app.frames -= 1;
                let color = if app.frames == 0 {
                    app.color
                } else {
                    0x0000_00ff
                };
                let surface = app.surface.clone().unwrap();
                app.paint(&surface, (w, h), color, false, qh);
            }
            // --sub-recolor: the desynchronized subsurface changes alone
            let recolor = app
                .sub_spec
                .as_mut()
                .and_then(|s| s.recolor.take().map(|c| (c, s.size)));
            if let (Some((color, size)), Some((child, _))) = (recolor, app.sub.clone()) {
                app.fill(&child, size, color, qh);
                child.commit();
                say("sub recolored".into());
            }
            if app.popup_spec.as_ref().is_some_and(|p| !p.grab) {
                app.open_popup(qh, None);
            }
        }
    }
}

impl Dispatch<zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1, ()> for App {
    fn event(
        _: &mut App,
        _: &zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1,
        event: zxdg_toplevel_decoration_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
        if let zxdg_toplevel_decoration_v1::Event::Configure { mode } = event {
            match mode.into_result() {
                Ok(zxdg_toplevel_decoration_v1::Mode::ClientSide) => {
                    say("decoration client".into())
                }
                _ => say("decoration server".into()),
            }
        }
    }
}

impl Dispatch<xdg_popup::XdgPopup, ()> for App {
    fn event(
        app: &mut App,
        _: &xdg_popup::XdgPopup,
        event: xdg_popup::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
        match event {
            xdg_popup::Event::Configure {
                x,
                y,
                width,
                height,
            } => say(format!("popup configure {x} {y} {width} {height}")),
            xdg_popup::Event::PopupDone => {
                say("popup done".into());
                if let Some((surface, xs, popup)) = app.popup.take() {
                    popup.destroy();
                    xs.destroy();
                    surface.destroy();
                }
                app.popup_opened = false;
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for App {
    fn event(
        app: &mut App,
        seat: &wl_seat::WlSeat,
        event: wl_seat::Event,
        _: &(),
        connection: &Connection,
        qh: &QueueHandle<App>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = event
        {
            if caps.contains(wl_seat::Capability::Keyboard) {
                seat.get_keyboard(qh, ());
            }
            if caps.contains(wl_seat::Capability::Pointer) {
                seat.get_pointer(qh, ());
            }
            if app.want_touch {
                if caps.contains(wl_seat::Capability::Touch) {
                    if app.touch.is_none() {
                        app.touch = Some(seat.get_touch(qh, ()));
                        connection.display().sync(qh, TouchReady);
                    }
                } else if let Some(touch) = app.touch.take() {
                    touch.release();
                    say("touch unavailable".into());
                }
            }
        }
    }
}

struct TouchReady;

impl Dispatch<wl_callback::WlCallback, TouchReady> for App {
    fn event(
        _: &mut App,
        _: &wl_callback::WlCallback,
        event: wl_callback::Event,
        _: &TouchReady,
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
        if let wl_callback::Event::Done { .. } = event {
            say("touch ready".into());
        }
    }
}

impl Dispatch<wl_touch::WlTouch, ()> for App {
    fn event(
        app: &mut App,
        _: &wl_touch::WlTouch,
        event: wl_touch::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
        match event {
            wl_touch::Event::Down {
                surface, id, x, y, ..
            } => {
                let target = if app.sub.as_ref().is_some_and(|(s, _)| *s == surface) {
                    "subsurface"
                } else if app.is_popup(&surface) {
                    "popup"
                } else {
                    "toplevel"
                };
                say(format!("touch down {id} {target} {x:.0} {y:.0}"));
            }
            wl_touch::Event::Motion { id, x, y, .. } => {
                say(format!("touch motion {id} {x:.0} {y:.0}"))
            }
            wl_touch::Event::Up { id, .. } => say(format!("touch up {id}")),
            wl_touch::Event::Frame => say("touch frame".into()),
            wl_touch::Event::Cancel => say("touch cancel".into()),
            _ => {}
        }
    }
}

fn pressed(state: WEnum<wl_keyboard::KeyState>) -> &'static str {
    match state {
        WEnum::Value(wl_keyboard::KeyState::Pressed) => "pressed",
        _ => "released",
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for App {
    fn event(
        app: &mut App,
        _: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<App>,
    ) {
        match event {
            wl_keyboard::Event::Keymap { size, .. } if size > 0 => say("keymap".into()),
            wl_keyboard::Event::Enter { surface, .. } if app.is_popup(&surface) => {
                say("keyboard enter popup".into())
            }
            wl_keyboard::Event::Enter { .. } if app.idle_inhibit && app.inhibitor.is_none() => {
                say("keyboard enter".into());
                if let (Some(m), Some(s)) = (&app.idle_manager, &app.surface) {
                    app.inhibitor = Some(m.create_inhibitor(s, qh, ()));
                    say("inhibiting".into());
                }
            }
            wl_keyboard::Event::Enter { serial, .. } => {
                say("keyboard enter".into());
                // copy once we may: with the serial of the focus
                if app.primary {
                    if let (Some(text), Some(manager), Some(device)) =
                        (app.copy.take(), &app.primary_manager, &app.primary_device)
                    {
                        let source = manager.create_source(qh, text);
                        source.offer(mime());
                        device.set_selection(Some(&source), serial);
                        say("copied".into());
                    }
                } else if let (Some(text), Some(manager), Some(device)) =
                    (app.copy.take(), &app.data_manager, &app.data_device)
                {
                    let source = manager.create_data_source(qh, text);
                    source.offer(mime());
                    device.set_selection(Some(&source), serial);
                    say("copied".into());
                }
            }
            wl_keyboard::Event::Leave { .. } => say("keyboard leave".into()),
            wl_keyboard::Event::Key { key, state, .. } => {
                say(format!("key {key} {}", pressed(state)));
                if key == 30 {
                    app.lock.stop(app.surface.as_ref());
                    if let Some(i) = app.inhibitor.take() {
                        i.destroy();
                    }
                }
            }
            wl_keyboard::Event::Modifiers { mods_depressed, .. } => {
                say(format!("modifiers {mods_depressed}"))
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for App {
    fn event(
        app: &mut App,
        pointer: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<App>,
    ) {
        match event {
            wl_pointer::Event::Enter {
                serial,
                surface,
                surface_x,
                surface_y,
            } => {
                app.set_cursor(pointer, serial, qh);
                app.lock.start(pointer, &surface, qh);
                let what = if app.is_popup(&surface) {
                    " popup"
                } else if app.is_sub(&surface) {
                    " sub"
                } else {
                    ""
                };
                say(format!("pointer enter{what} {surface_x} {surface_y}"))
            }
            wl_pointer::Event::Leave { .. } => say("pointer leave".into()),
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => say(format!("motion {surface_x} {surface_y}")),
            wl_pointer::Event::Button {
                serial,
                button,
                state,
                ..
            } => {
                let s = match state {
                    WEnum::Value(wl_pointer::ButtonState::Pressed) => "pressed",
                    _ => "released",
                };
                say(format!("button {button:#x} {s}"));
                if s == "pressed" && app.popup_spec.as_ref().is_some_and(|p| p.grab) {
                    app.open_popup(qh, Some(serial));
                }
                if s == "pressed" && app.move_me {
                    if let (Some(top), Some(seat)) = (&app.toplevel, &app.seat) {
                        top._move(seat, serial);
                    }
                }
                if s == "pressed" {
                    app.start_drag(qh, serial);
                }
            }
            wl_pointer::Event::Axis { axis, value, .. } => {
                let a = match axis {
                    WEnum::Value(wl_pointer::Axis::VerticalScroll) => "vertical",
                    _ => "horizontal",
                };
                say(format!("axis {a} {value}"))
            }
            _ => {}
        }
    }
}

/// the source of a --drag
struct DragText(String);

impl App {
    /// --cursor: an 8x8 cursor of one colour, hotspot 2,3
    fn set_cursor(&mut self, pointer: &wl_pointer::WlPointer, serial: u32, qh: &QueueHandle<App>) {
        let Some(color) = self.cursor else {
            return;
        };
        let surface = self.compositor.as_ref().unwrap().create_surface(qh, ());
        pointer.set_cursor(serial, Some(&surface), 2, 3);
        self.fill(&surface, (8, 8), color, qh);
        surface.commit();
        say("cursor set".into());
    }

    /// --drag: drag the text from our surface
    fn start_drag(&mut self, qh: &QueueHandle<App>, serial: u32) {
        let (Some(text), Some(manager), Some(device), Some(surface)) = (
            self.drag.clone(),
            &self.data_manager,
            &self.data_device,
            &self.surface,
        ) else {
            return;
        };
        let source = manager.create_data_source(qh, DragText(text));
        source.offer(mime());
        source.set_actions(wl_data_device_manager::DndAction::Copy);
        device.start_drag(Some(&source), surface, None, serial);
        say("drag started".into());
    }
}

impl Dispatch<wl_data_source::WlDataSource, DragText> for App {
    fn event(
        _: &mut App,
        source: &wl_data_source::WlDataSource,
        event: wl_data_source::Event,
        text: &DragText,
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
        match event {
            wl_data_source::Event::Target { mime_type } => say(format!(
                "drag target {}",
                mime_type.as_deref().unwrap_or("none")
            )),
            wl_data_source::Event::Send { fd, .. } => {
                send_copy(fd, &text.0);
                say("drag sent".into());
            }
            wl_data_source::Event::DndDropPerformed => say("drag dropped".into()),
            wl_data_source::Event::DndFinished => {
                say("drag finished".into());
                source.destroy();
            }
            wl_data_source::Event::Cancelled => {
                say("drag cancelled".into());
                source.destroy();
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_data_source::WlDataSource, String> for App {
    fn event(
        _: &mut App,
        _: &wl_data_source::WlDataSource,
        event: wl_data_source::Event,
        text: &String,
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
        if let wl_data_source::Event::Send { fd, .. } = event {
            send_copy(fd, text);
        }
    }
}

impl Dispatch<wl_data_device::WlDataDevice, ()> for App {
    fn event(
        app: &mut App,
        _: &wl_data_device::WlDataDevice,
        event: wl_data_device::Event,
        _: &(),
        conn: &Connection,
        _: &QueueHandle<App>,
    ) {
        match &event {
            wl_data_device::Event::DataOffer { .. } => app.offer_mimes.clear(),
            wl_data_device::Event::Enter {
                serial,
                id: Some(offer),
                ..
            } if app.drop_target => {
                say(format!("drag enter {}", app.offer_mimes.join(",")));
                let want = mime();
                if app.offer_mimes.contains(&want) {
                    offer.accept(*serial, Some(want));
                    offer.set_actions(
                        wl_data_device_manager::DndAction::Copy,
                        wl_data_device_manager::DndAction::Copy,
                    );
                } else {
                    offer.accept(*serial, None);
                }
                app.drag_offer = Some(offer.clone());
            }
            wl_data_device::Event::Leave if app.drop_target => say("drag leave".into()),
            wl_data_device::Event::Drop if app.drop_target => {
                if let Some(offer) = app.drag_offer.take() {
                    use std::io::Read;
                    let (mut reader, writer) = std::io::pipe().expect("pipe");
                    offer.receive(mime(), writer.as_fd());
                    drop(writer);
                    let _ = conn.flush();
                    let mut text = Vec::new();
                    let _ = reader.read_to_end(&mut text);
                    offer.finish();
                    offer.destroy();
                    let _ = conn.flush();
                    say(format!("dropped {}", String::from_utf8_lossy(&text)));
                }
            }
            _ => {}
        }
        let wl_data_device::Event::Selection { id: Some(offer) } = event else {
            return;
        };
        if !app.paste || app.primary {
            return;
        }
        let (reader, writer) = std::io::pipe().expect("pipe");
        offer.receive(mime(), writer.as_fd());
        drop(writer);
        let _ = conn.flush();
        print_pasted(reader);
    }

    event_created_child!(App, wl_data_device::WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (wl_data_offer::WlDataOffer, ()),
    ]);
}

/// the first connection of a sandboxed run: only the security context
struct Sandbox {
    manager: Option<wp_security_context_manager_v1::WpSecurityContextManagerV1>,
}

impl Dispatch<wl_registry::WlRegistry, ()> for Sandbox {
    fn event(
        sb: &mut Sandbox,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Sandbox>,
    ) {
        if let wl_registry::Event::Global {
            name, interface, ..
        } = event
        {
            if interface == "wp_security_context_manager_v1" {
                sb.manager = Some(registry.bind(name, 1, qh, ()));
            }
        }
    }
}

delegate_noop!(Sandbox: ignore wp_security_context_manager_v1::WpSecurityContextManagerV1);
delegate_noop!(Sandbox: ignore wp_security_context_v1::WpSecurityContextV1);

/// register a security context listener for app_id (engine "wx11-test")
/// and connect through it
fn sandboxed(first: &Connection, app_id: &str) -> (Connection, std::io::PipeWriter) {
    let mut queue = first.new_event_queue();
    let qh = queue.handle();
    first.display().get_registry(&qh, ());
    let mut sb = Sandbox { manager: None };
    queue.roundtrip(&mut sb).expect("roundtrip");
    let Some(manager) = sb.manager.take() else {
        eprintln!("wx11-test-client: no wp_security_context_manager_v1");
        std::process::exit(1);
    };
    let dir = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into());
    let path = format!("{dir}/wx11-sandbox-{}", std::process::id());
    let _ = std::fs::remove_file(&path);
    let listener = std::os::unix::net::UnixListener::bind(&path).expect("sandbox socket");
    let (close_r, close_w) = std::io::pipe().expect("pipe");
    let ctx = manager.create_listener(listener.as_fd(), close_r.as_fd(), &qh, ());
    ctx.set_sandbox_engine("wx11-test".into());
    ctx.set_app_id(app_id.into());
    ctx.commit();
    queue.roundtrip(&mut sb).expect("roundtrip");
    let stream = std::os::unix::net::UnixStream::connect(&path).expect("sandbox connect");
    let _ = std::fs::remove_file(&path);
    let conn = Connection::from_socket(stream).expect("sandboxed connection");
    (conn, close_w)
}

/// read what the pipe brings and say "pasted TEXT" (in a thread: the
/// compositor writes it while we go on)
fn print_pasted(reader: std::io::PipeReader) {
    std::thread::spawn(move || {
        use std::io::Read;
        let late = PASTE_LATE_MS.load(std::sync::atomic::Ordering::Relaxed);
        if late > 0 {
            std::thread::sleep(std::time::Duration::from_millis(late));
        }
        let mut text = Vec::new();
        let mut reader = reader;
        let _ = reader.read_to_end(&mut text);
        if late > 0 {
            say(format!("pasted-late {}", text.len()));
        } else if !mime().starts_with("text/") {
            let sum: u64 = text.iter().map(|&b| b as u64).sum();
            say(format!("pasted-bin {} {}", text.len(), sum));
        } else {
            say(format!("pasted {}", String::from_utf8_lossy(&text)));
        }
    });
}

impl Dispatch<zwp_primary_selection_device_v1::ZwpPrimarySelectionDeviceV1, ()> for App {
    fn event(
        app: &mut App,
        _: &zwp_primary_selection_device_v1::ZwpPrimarySelectionDeviceV1,
        event: zwp_primary_selection_device_v1::Event,
        _: &(),
        conn: &Connection,
        _: &QueueHandle<App>,
    ) {
        let zwp_primary_selection_device_v1::Event::Selection { id: Some(offer) } = event else {
            return;
        };
        if !app.paste || !app.primary {
            return;
        }
        let (reader, writer) = std::io::pipe().expect("pipe");
        offer.receive(mime(), writer.as_fd());
        drop(writer);
        let _ = conn.flush();
        print_pasted(reader);
    }

    event_created_child!(App, zwp_primary_selection_device_v1::ZwpPrimarySelectionDeviceV1, [
        zwp_primary_selection_device_v1::EVT_DATA_OFFER_OPCODE =>
            (zwp_primary_selection_offer_v1::ZwpPrimarySelectionOfferV1, ()),
    ]);
}

impl Dispatch<zwp_primary_selection_source_v1::ZwpPrimarySelectionSourceV1, String> for App {
    fn event(
        _: &mut App,
        _: &zwp_primary_selection_source_v1::ZwpPrimarySelectionSourceV1,
        event: zwp_primary_selection_source_v1::Event,
        text: &String,
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
        if let zwp_primary_selection_source_v1::Event::Send { fd, .. } = event {
            send_copy(fd, text);
        }
    }
}

delegate_noop!(App: ignore zwp_primary_selection_offer_v1::ZwpPrimarySelectionOfferV1);
delegate_noop!(App: ignore zwp_primary_selection_device_manager_v1::ZwpPrimarySelectionDeviceManagerV1);
impl Dispatch<wl_data_offer::WlDataOffer, ()> for App {
    fn event(
        app: &mut App,
        _: &wl_data_offer::WlDataOffer,
        event: wl_data_offer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
        if let wl_data_offer::Event::Offer { mime_type } = event {
            if app.paste {
                say(format!("offer {mime_type}"));
            }
            app.offer_mimes.push(mime_type);
        }
    }
}
delegate_noop!(App: ignore wl_data_device_manager::WlDataDeviceManager);
delegate_noop!(App: ignore wl_compositor::WlCompositor);
delegate_noop!(App: ignore wl_subcompositor::WlSubcompositor);
delegate_noop!(App: ignore wl_subsurface::WlSubsurface);
delegate_noop!(App: ignore wl_region::WlRegion);
delegate_noop!(App: ignore xdg_positioner::XdgPositioner);
delegate_noop!(App: ignore wl_shm::WlShm);
delegate_noop!(App: ignore wl_shm_pool::WlShmPool);
delegate_noop!(App: ignore wl_buffer::WlBuffer);

impl Dispatch<zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1, ()> for App {
    fn event(
        app: &mut App,
        _: &zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
        event: zwp_linux_dmabuf_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
        let want = if app.alpha {
            DRM_FORMAT_ARGB8888
        } else {
            DRM_FORMAT_XRGB8888
        };
        if let zwp_linux_dmabuf_v1::Event::Modifier {
            format,
            modifier_hi,
            modifier_lo,
        } = event
        {
            if format == want {
                let m = (modifier_hi as u64) << 32 | modifier_lo as u64;
                app.dmabuf.as_mut().unwrap().modifiers.push(m);
            }
        }
    }
}

impl Dispatch<zwp_linux_buffer_params_v1::ZwpLinuxBufferParamsV1, usize> for App {
    fn event(
        app: &mut App,
        params: &zwp_linux_buffer_params_v1::ZwpLinuxBufferParamsV1,
        event: zwp_linux_buffer_params_v1::Event,
        &i: &usize,
        _: &Connection,
        qh: &QueueHandle<App>,
    ) {
        params.destroy();
        match event {
            zwp_linux_buffer_params_v1::Event::Created { buffer } => {
                say("dmabuf created".into());
                app.dmabuf.as_mut().unwrap().bufs[i].buffer = Some(buffer);
                app.show_dmabuf(i, qh);
            }
            zwp_linux_buffer_params_v1::Event::Failed => {
                say("dmabuf failed".into());
                let d = app.dmabuf.as_mut().unwrap();
                d.failed = true;
                let (size, color) = (d.bufs[i].size, app.color);
                let surface = app.surface.clone().unwrap();
                app.paint(&surface, size, color, false, qh);
            }
            _ => {}
        }
    }

    event_created_child!(App, zwp_linux_buffer_params_v1::ZwpLinuxBufferParamsV1, [
        zwp_linux_buffer_params_v1::EVT_CREATED_OPCODE => (wl_buffer::WlBuffer, DmabufTag),
    ]);
}

impl Dispatch<wl_buffer::WlBuffer, DmabufTag> for App {
    fn event(
        app: &mut App,
        buffer: &wl_buffer::WlBuffer,
        event: wl_buffer::Event,
        _: &DmabufTag,
        _: &Connection,
        qh: &QueueHandle<App>,
    ) {
        if let wl_buffer::Event::Release = event {
            let d = app.dmabuf.as_mut().unwrap();
            if let Some(b) = d
                .bufs
                .iter_mut()
                .find(|b| b.buffer.as_ref() == Some(buffer))
            {
                b.busy = false;
                say("dmabuf released".into());
            }
            if let Some((size, color)) = d.pending.take() {
                app.paint_dmabuf(size, color, qh);
            }
        }
    }
}

/// "output W H" for the current mode, "output size MMW MMH"
impl Dispatch<wl_output::WlOutput, ()> for App {
    fn event(
        _: &mut App,
        _: &wl_output::WlOutput,
        event: wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
        match event {
            wl_output::Event::Mode {
                flags: WEnum::Value(f),
                width,
                height,
                ..
            } if f.contains(wl_output::Mode::Current) => say(format!("output {width} {height}")),
            wl_output::Event::Geometry {
                physical_width,
                physical_height,
                ..
            } => say(format!("output size {physical_width} {physical_height}")),
            wl_output::Event::Scale { factor } => say(format!("output scale {factor}")),
            _ => {}
        }
    }
}

/// "surface enter output" when the window is said to be on the output
impl Dispatch<wl_surface::WlSurface, ()> for App {
    fn event(
        _: &mut App,
        _: &wl_surface::WlSurface,
        event: wl_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
        if let wl_surface::Event::Enter { .. } = event {
            say("surface enter output".into());
        }
    }
}

fn main() {
    let mut title = "wx11 test".to_string();
    let mut app_id = String::new();
    let mut color = 0x00ff_0000u32;
    let mut size = (64, 48);
    let mut popup_spec = None;
    let mut copy = None;
    let mut paste = false;
    let mut drop_target = false;
    let mut drag = None;
    let mut alpha = false;
    let mut security_context = None;
    let mut primary = false;
    let mut cursor = None;
    let mut move_me = false;
    let mut lock = LockMe::default();
    let mut idle_inhibit = false;
    let mut fractional = false;
    let mut text = Text::default();
    let mut checker = false;
    let mut buffer_scale = 1;
    let mut maximize = false;
    let mut fullscreen = false;
    let mut minimize = false;
    let mut sub_spec = None;
    let mut touch = false;
    let mut dmabuf = None;
    let mut frames = 0;
    let mut window = Window::default();
    let mut args = std::env::args().skip(1).peekable();
    while let Some(a) = args.next() {
        // --grab takes no value
        let v = if [
            "--grab",
            "--popup-slide",
            "--paste",
            "--move",
            "--lock",
            "--confine",
            "--oneshot",
            "--idle-inhibit",
            "--fractional",
            "--password",
            "--checker",
            "--maximize",
            "--fullscreen",
            "--minimize",
            "--drop",
            "--alpha",
            "--primary",
            "--copy-stall",
            "--dmabuf-bad",
            "--sub-desync",
            "--sub-no-input",
            "--touch",
        ]
        .contains(&a.as_str())
        {
            String::new()
        } else {
            args.next().unwrap_or_default()
        };
        match a.as_str() {
            "--title" => title = v,
            "--touch" => touch = true,
            "--app-id" => app_id = v,
            "--color" => color = u32::from_str_radix(&v, 16).expect("--color RRGGBB"),
            "--size" => {
                let (w, h) = v.split_once('x').expect("--size WxH");
                size = (w.parse().expect("width"), h.parse().expect("height"));
            }
            "--popup" => {
                let (wh, xy) = v.split_once('+').expect("--popup WxH+X+Y");
                let (w, h) = wh.split_once('x').expect("--popup WxH+X+Y");
                let (x, y) = xy.split_once('+').expect("--popup WxH+X+Y");
                popup_spec = Some(PopupSpec {
                    size: (w.parse().expect("width"), h.parse().expect("height")),
                    at: (x.parse().expect("x"), y.parse().expect("y")),
                    color: 0x0000_00ff,
                    grab: false,
                    slide: false,
                });
            }
            "--popup-color" => {
                popup_spec.as_mut().expect("--popup first").color =
                    u32::from_str_radix(&v, 16).expect("--popup-color RRGGBB")
            }
            "--subsurface" => {
                let (wh, xy) = v.split_once('+').expect("--subsurface WxH+X+Y");
                let (w, h) = wh.split_once('x').expect("--subsurface WxH+X+Y");
                let (x, y) = xy.split_once('+').expect("--subsurface WxH+X+Y");
                sub_spec = Some(SubSpec {
                    size: (w.parse().expect("width"), h.parse().expect("height")),
                    at: (x.parse().expect("x"), y.parse().expect("y")),
                    color: 0x0000_ff00,
                    desync: false,
                    recolor: None,
                    input_none: false,
                });
            }
            "--sub-color" => {
                sub_spec.as_mut().expect("--subsurface first").color =
                    u32::from_str_radix(&v, 16).expect("--sub-color RRGGBB")
            }
            "--sub-recolor" => {
                sub_spec.as_mut().expect("--subsurface first").recolor =
                    Some(u32::from_str_radix(&v, 16).expect("--sub-recolor RRGGBB"))
            }
            "--sub-desync" => {
                sub_spec.as_mut().expect("--subsurface first").desync = true;
                continue;
            }
            "--sub-no-input" => {
                sub_spec.as_mut().expect("--subsurface first").input_none = true;
                continue;
            }
            "--copy" => copy = Some(v),
            "--mime" => {
                let _ = MIME.set(v);
            }
            "--copy-bytes" => {
                COPY_BYTES.store(
                    v.parse().expect("--copy-bytes N"),
                    std::sync::atomic::Ordering::Relaxed,
                );
                copy.get_or_insert_with(String::new);
            }
            "--paste-late" => PASTE_LATE_MS.store(
                v.parse().expect("--paste-late MS"),
                std::sync::atomic::Ordering::Relaxed,
            ),
            "--copy-stall" => {
                COPY_STALL.store(true, std::sync::atomic::Ordering::Relaxed);
                continue;
            }
            "--security-context" => security_context = Some(v),
            "--dmabuf" => {
                dmabuf = Some(Dmabufs {
                    path: v,
                    card: None,
                    pending: None,
                    bad: false,
                    modifiers: Vec::new(),
                    bufs: Vec::new(),
                    failed: false,
                });
            }
            "--dmabuf-bad" => {
                dmabuf.as_mut().expect("--dmabuf first").bad = true;
                continue;
            }
            "--shadow" => {
                let sides: Vec<i32> = v.split(',').filter_map(|n| n.parse().ok()).collect();
                window.shadow = sides.try_into().expect("--shadow L,R,T,B");
            }
            "--step" => window.step = v.parse().expect("--step N"),
            "--min" | "--max" => {
                let (w, h) = v.split_once('x').expect("--min, --max WxH");
                let size = Some((w.parse().expect("width"), h.parse().expect("height")));
                match a.as_str() {
                    "--min" => window.min = size,
                    _ => window.max = size,
                }
            }
            "--decoration" => {
                window.decoration = Some(match v.as_str() {
                    "client" => zxdg_toplevel_decoration_v1::Mode::ClientSide,
                    "server" => zxdg_toplevel_decoration_v1::Mode::ServerSide,
                    _ => panic!("--decoration client|server"),
                })
            }
            "--frames" => frames = v.parse().expect("--frames N"),
            "--drop" => drop_target = true,
            "--drag" => drag = Some(v),
            "--cursor" => cursor = Some(u32::from_str_radix(&v, 16).expect("--cursor RRGGBB")),
            "--move" => {
                move_me = true;
                continue;
            }
            "--lock" => {
                lock.lock = true;
                continue;
            }
            "--confine" => {
                lock.confine = true;
                continue;
            }
            "--oneshot" => {
                lock.oneshot = true;
                continue;
            }
            "--text" => {
                let v: Vec<i32> = v.split(',').map(|n| n.parse().unwrap()).collect();
                text.cursor = Some(v.try_into().expect("--text X,Y,W,H"));
            }
            "--password" => {
                text.password = true;
                continue;
            }
            "--fractional" => {
                fractional = true;
                continue;
            }
            "--checker" => {
                checker = true;
                continue;
            }
            "--idle-inhibit" => {
                idle_inhibit = true;
                continue;
            }
            "--buffer-scale" => buffer_scale = v.parse().expect("--buffer-scale N"),
            "--hint" => {
                let (x, y) = v.split_once(',').expect("--hint X,Y");
                lock.hint = Some((x.parse().expect("X"), y.parse().expect("Y")));
            }
            "--maximize" => {
                maximize = true;
                continue;
            }
            "--fullscreen" => {
                fullscreen = true;
                continue;
            }
            "--minimize" => {
                minimize = true;
                continue;
            }
            "--paste" => {
                paste = true;
                continue;
            }
            "--alpha" => {
                alpha = true;
                continue;
            }
            "--primary" => {
                primary = true;
                continue;
            }
            "--grab" => {
                popup_spec.as_mut().expect("--popup first").grab = true;
                continue;
            }
            "--popup-slide" => {
                popup_spec.as_mut().expect("--popup first").slide = true;
                continue;
            }
            _ => {
                eprintln!("usage: wx11-test-client [--title T] [--app-id ID] [--color RRGGBB] [--size WxH] [--popup WxH+X+Y [--popup-color RRGGBB] [--grab] [--popup-slide]] [--copy TEXT | --copy-bytes N [--copy-stall]] [--paste [--paste-late MS]] [--drop] [--drag TEXT] [--mime TYPE] [--primary] [--alpha] [--security-context APP_ID] [--subsurface WxH+X+Y [--sub-color RRGGBB] [--sub-desync] [--sub-recolor RRGGBB] [--sub-no-input]] [--dmabuf CARD [--frames N] [--dmabuf-bad]]");
                std::process::exit(2);
            }
        }
    }

    let first = Connection::connect_to_env().expect("cannot connect to the Wayland display");
    // a sandboxed run keeps the first connection and the context's close
    // pipe open: the listener lives as long as they do
    let (conn, _keep) = match &security_context {
        Some(app) => {
            let (conn, keep) = sandboxed(&first, app);
            (conn, Some((first.clone(), keep)))
        }
        None => (first.clone(), None),
    };
    let mut queue = conn.new_event_queue();
    let qh = queue.handle();
    conn.display().get_registry(&qh, ());
    let mut app = App {
        subcompositor: None,
        sub_spec,
        sub: None,
        compositor: None,
        shm: None,
        wm_base: None,
        seat: None,
        want_touch: touch,
        touch: None,
        surface: None,
        xdg_surface: None,
        size,
        asked: None,
        color,
        exit: false,
        popup_spec,
        popup: None,
        popup_opened: false,
        data_manager: None,
        data_device: None,
        copy,
        paste,
        drop_target,
        drag,
        offer_mimes: Vec::new(),
        drag_offer: None,
        alpha,
        primary,
        cursor,
        move_me,
        lock,
        text,
        window,
        scaling: Scaling {
            fractional,
            scale: 0,
            buffer_scale,
            checker,
            manager: None,
            viewporter: None,
            viewports: Vec::new(),
        },
        idle_inhibit,
        idle_manager: None,
        inhibitor: None,
        toplevel: None,
        primary_manager: None,
        primary_device: None,
        dmabuf,
        dmabuf_global: None,
        frames,
    };
    queue.roundtrip(&mut app).expect("roundtrip");
    let (Some(compositor), Some(wm_base)) = (app.compositor.clone(), app.wm_base.clone()) else {
        eprintln!("wx11-test-client: the compositor lacks wl_compositor or xdg_wm_base");
        std::process::exit(1);
    };
    if app.shm.is_none() {
        eprintln!("wx11-test-client: the compositor lacks wl_shm");
        std::process::exit(1);
    }
    if app.dmabuf.is_some() {
        if app.dmabuf_global.is_none() {
            say("no dmabuf".into());
            app.dmabuf.as_mut().unwrap().failed = true;
        } else {
            queue.roundtrip(&mut app).expect("roundtrip"); // the formats
            let d = app.dmabuf.as_mut().unwrap();
            let card = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&d.path);
            d.card = Some(card.expect("--dmabuf CARD"));
        }
    }
    if let (Some(manager), Some(seat)) = (&app.data_manager, &app.seat) {
        app.data_device = Some(manager.get_data_device(seat, &qh, ()));
    }
    if let (Some(manager), Some(seat)) = (&app.primary_manager, &app.seat) {
        app.primary_device = Some(manager.get_device(seat, &qh, ()));
    }
    if app.text.cursor.is_some() {
        let manager = app.text.manager.as_ref();
        let manager = manager.expect("no zwp_text_input_manager_v3");
        manager.get_text_input(app.seat.as_ref().unwrap(), &qh, ());
    }
    let surface = compositor.create_surface(&qh, ());
    if fractional {
        let manager = app.scaling.manager.as_ref();
        let manager = manager.expect("no wp_fractional_scale_manager_v1");
        manager.get_fractional_scale(&surface, &qh, ());
    }
    let xs = wm_base.get_xdg_surface(&surface, &qh, false);
    let top = xs.get_toplevel(&qh, ());
    top.set_title(title);
    if !app_id.is_empty() {
        top.set_app_id(app_id);
    }
    if maximize {
        top.set_maximized();
    }
    if fullscreen {
        top.set_fullscreen(None);
    }
    if let Some((w, h)) = app.window.min {
        top.set_min_size(w, h);
    }
    if let Some((w, h)) = app.window.max {
        top.set_max_size(w, h);
    }
    if let Some(mode) = app.window.decoration {
        let manager = app.window.manager.as_ref();
        let manager = manager.expect("no zxdg_decoration_manager_v1");
        let decoration = manager.get_toplevel_decoration(&top, &qh, ());
        decoration.set_mode(mode);
    }
    surface.commit();
    app.surface = Some(surface);
    app.xdg_surface = Some(xs);
    app.toplevel = Some(top.clone());
    if minimize {
        // once the window is there
        for _ in 0..3 {
            queue.roundtrip(&mut app).expect("roundtrip");
        }
        top.set_minimized();
    }

    while !app.exit {
        if queue.blocking_dispatch(&mut app).is_err() {
            break;
        }
    }
}
