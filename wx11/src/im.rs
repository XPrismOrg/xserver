// SPDX-License-Identifier: MIT
//
// zwp_text_input_v3: Wayland clients use the X input method (xim.rs), for
// text that takes more than a key for each character: Chinese, Japanese,
// Korean. While a client has a text field active, its keys go to the input
// method over the client's own X connection; what it makes of them comes
// back as text, and the keys it does not want as keys. (Smithay's own
// text input only knows input methods that are Wayland clients.)
//
// The input method is the one that XMODIFIERS=@im=NAME names, or else the
// one that runs; XMODIFIERS=@im=none is none.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use smithay::input::keyboard::Keycode;
use smithay::reexports::wayland_protocols::wp::text_input::zv3::server::{
    zwp_text_input_manager_v3::{self, ZwpTextInputManagerV3},
    zwp_text_input_v3::{self, ContentHint, ContentPurpose, ZwpTextInputV3},
};
use smithay::reexports::wayland_server::backend::ClientId;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
};

use crate::scale::to_x;
use crate::x::XSide;
use crate::xim::{Did, Gone, RawKey, Xim};
use crate::{key, ConnKey, State};

/// the longest text for one Wayland event (they have 4096 bytes)
const MAX_TEXT: usize = 4000;

/// what a client says about its text field; None: nothing new
#[derive(Default)]
struct Pending {
    enable: Option<bool>,
    secret: Option<bool>,
    rectangle: Option<(i32, i32, i32, i32)>,
}

struct Input {
    object: ZwpTextInputV3,
    /// how many commits there were
    serial: u32,
    /// the surface it was told it is on
    entered: Option<WlSurface>,
    pending: Pending,
    enabled: bool,
    /// a password: not for the input method
    secret: bool,
    /// the cursor in the surface: x, y, width, height
    rectangle: (i32, i32, i32, i32),
}

/// where text is typed
#[derive(Clone, PartialEq)]
struct Active {
    object: ZwpTextInputV3,
    conn: ConnKey,
    window: u32,
}

#[derive(Default)]
pub struct Im {
    inputs: Vec<Input>,
    /// by X connection; None: no input method was found
    methods: HashMap<ConnKey, Option<Xim>>,
    active: Option<Active>,
    /// text for the client that it was not sent yet
    commit: String,
    preedit_changed: bool,
    /// the keys that are down, while the input method has them
    held: HashSet<u32>,
}

/// XMODIFIERS: which input method
enum Wanted {
    Any,
    Named(String),
    None,
}

fn wanted() -> Wanted {
    let modifiers = std::env::var("XMODIFIERS").unwrap_or_default();
    let name = modifiers.split('@').find_map(|m| m.strip_prefix("im="));
    match name {
        None | Some("") => Wanted::Any,
        Some("none") => Wanted::None,
        Some(name) => Wanted::Named(name.into()),
    }
}

impl GlobalDispatch<ZwpTextInputManagerV3, ()> for State {
    fn bind(
        _: &mut State,
        _: &DisplayHandle,
        _: &Client,
        resource: New<ZwpTextInputManagerV3>,
        _: &(),
        data_init: &mut DataInit<'_, State>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ZwpTextInputManagerV3, ()> for State {
    fn request(
        state: &mut State,
        _: &Client,
        _: &ZwpTextInputManagerV3,
        request: zwp_text_input_manager_v3::Request,
        _: &(),
        _: &DisplayHandle,
        data_init: &mut DataInit<'_, State>,
    ) {
        // (there is one seat)
        if let zwp_text_input_manager_v3::Request::GetTextInput { id, .. } = request {
            let object = data_init.init(id, ());
            state.im.inputs.push(Input {
                object,
                serial: 0,
                entered: None,
                pending: Pending::default(),
                enabled: false,
                secret: false,
                rectangle: (0, 0, 0, 0),
            });
        }
    }
}

impl Dispatch<ZwpTextInputV3, ()> for State {
    fn request(
        state: &mut State,
        _: &Client,
        object: &ZwpTextInputV3,
        request: zwp_text_input_v3::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, State>,
    ) {
        use zwp_text_input_v3::Request;
        let Some(i) = state.im.inputs.iter_mut().find(|i| &i.object == object) else {
            return;
        };
        match request {
            // enable starts anew; disable also takes back what came before
            Request::Enable => {
                i.pending = Pending {
                    enable: Some(true),
                    secret: Some(false),
                    rectangle: Some((0, 0, 0, 0)),
                }
            }
            Request::Disable => i.pending.enable = Some(false),
            Request::SetContentType { hint, purpose } => {
                let hidden = ContentHint::HiddenText | ContentHint::SensitiveData;
                i.pending.secret = Some(
                    hint.into_result().is_ok_and(|h| h.intersects(hidden))
                        || matches!(
                            purpose.into_result(),
                            Ok(ContentPurpose::Password | ContentPurpose::Pin)
                        ),
                );
            }
            Request::SetCursorRectangle {
                x,
                y,
                width,
                height,
            } => i.pending.rectangle = Some((x, y, width, height)),
            Request::Commit => {
                i.serial = i.serial.wrapping_add(1);
                let new = std::mem::take(&mut i.pending);
                i.enabled = new.enable.unwrap_or(i.enabled) && i.entered.is_some();
                i.secret = new.secret.unwrap_or(i.secret);
                i.rectangle = new.rectangle.unwrap_or(i.rectangle);
                // another field of the client: the last one enabled has it
                if new.enable == Some(true) && i.enabled {
                    let client = object.id();
                    for other in &mut state.im.inputs {
                        if &other.object != object && other.object.id().same_client_as(&client) {
                            other.enabled = false;
                        }
                    }
                }
            }
            // (what it deletes, and why text changed, X cannot say)
            _ => {}
        }
    }

    fn destroyed(state: &mut State, _: ClientId, object: &ZwpTextInputV3, _: &()) {
        state.im.inputs.retain(|i| &i.object != object);
    }
}

impl State {
    /// bring the text inputs and the input method in line with the focus
    /// and what the clients want
    pub fn update_im(&mut self) {
        if self.im.inputs.is_empty() && self.im.methods.is_empty() {
            return;
        }
        let mut stuck = Vec::new();
        self.im.methods.retain(|conn, method| {
            let alive = self.clients.values().any(|(c, _)| key(c) == *conn);
            if alive && method.as_ref().is_some_and(Xim::is_stuck) {
                stuck.push(*conn);
            }
            alive
        });
        for conn in stuck {
            eprintln!("wx11: the input method does not answer");
            self.im_gone(conn);
        }
        self.forget_windows();

        let focus = self.keyboard.current_focus().filter(|s| s.is_alive());
        let window = focus.as_ref().and_then(|s| self.window_of_surface(s));
        let conn = window.and_then(|w| self.conn_of_window(w));
        let uses_text = focus.as_ref().is_some_and(|s| {
            let same = |i: &Input| i.object.id().same_client_as(&s.id());
            self.im.inputs.iter().any(same)
        });
        let method = match (&conn, uses_text) {
            (Some(conn), true) => self.method_for(conn),
            _ => None,
        };

        // which surface each input is on: the focused one, if there is an
        // input method
        for i in &mut self.im.inputs {
            let on = focus
                .as_ref()
                .filter(|s| method.is_some() && i.object.id().same_client_as(&s.id()));
            if i.entered.as_ref() == on {
                continue;
            }
            if let Some(old) = i.entered.take() {
                if old.is_alive() {
                    i.object.leave(&old);
                }
            }
            i.enabled = false;
            if let Some(new) = on {
                i.object.enter(new);
                i.entered = Some(new.clone());
            }
        }

        let input = self.im.inputs.iter().find(|i| i.enabled && !i.secret);
        let active = input
            .zip(window)
            .zip(method)
            .map(|((i, window), conn)| Active {
                object: i.object.clone(),
                conn,
                window,
            });
        let rectangle = input.map(|i| i.rectangle);
        let on = input
            .and_then(|i| i.entered.as_ref())
            .map(crate::frame::origin);
        let (ox, oy) = on.unwrap_or_default();
        if active != self.im.active {
            // what was typed before is the old one's
            self.send_text();
            self.im.preedit_changed = false;
            let old = std::mem::replace(&mut self.im.active, active.clone());
            if let Some(old) = old {
                let same_place = active
                    .as_ref()
                    .is_some_and(|a| (a.conn, a.window) == (old.conn, old.window));
                if let Some(Some(x)) = self.im.methods.get_mut(&old.conn).filter(|_| !same_place) {
                    x.set_focus(None);
                }
            }
        }
        let scale = self.scale;
        if let Some((a, (x, y, _, h))) = active.zip(rectangle) {
            if let Some(Some(method)) = self.im.methods.get_mut(&a.conn) {
                method.set_focus(Some(a.window));
                // candidates go below the line
                let at = |v: i32| to_x(v.into(), scale).clamp(-0x8000, 0x7fff) as i16;
                method.set_spot((
                    at(x.saturating_sub(ox)),
                    at(y.saturating_add(h).saturating_sub(oy)),
                ));
            }
        }
        self.send_text();
    }

    /// conn's input method, if it can be used (it is connected to if not)
    fn method_for(&mut self, conn: &Rc<XSide>) -> Option<ConnKey> {
        let id = key(conn);
        let method = self.im.methods.entry(id).or_insert_with(|| match wanted() {
            Wanted::None => None,
            Wanted::Any => Xim::start(conn, None),
            Wanted::Named(name) => Xim::start(conn, Some(&name)),
        });
        method.as_ref().filter(|m| m.is_ready()).map(|_| id)
    }

    /// an input method started, or another one
    pub fn im_servers_changed(&mut self) {
        self.im.methods.retain(|_, method| method.is_some());
    }

    /// contexts of windows that are no more
    fn forget_windows(&mut self) {
        let mut gone = Vec::new();
        for (conn, method) in &self.im.methods {
            for window in method.iter().flat_map(|m| m.windows()) {
                if self.conn_of_window(window).is_none() {
                    gone.push((*conn, window));
                }
            }
        }
        for (conn, window) in gone {
            if let Some(Some(method)) = self.im.methods.get_mut(&conn) {
                method.forget(window);
            }
        }
    }

    /// the connection's input method ended: keys go to the client again,
    /// and so do those it still had
    fn im_gone(&mut self, conn: ConnKey) {
        let Some(Some(mut method)) = self.im.methods.insert(conn, None) else {
            return;
        };
        let here = self.im.active.as_ref().is_some_and(|a| a.conn == conn);
        let keys = method.unanswered();
        drop(method);
        if here {
            self.im.preedit_changed = true;
            self.send_text();
            self.im.active = None;
            for k in keys {
                let time = u32::from_ne_bytes([k[4], k[5], k[6], k[7]]);
                self.key_from_im(k[1].into(), k[0] & 0x7f == 2, time, false);
            }
        }
    }

    /// is the input method to have this key first?
    pub fn im_takes_key(&mut self, window: u32, key: &RawKey) -> bool {
        // (the key may have brought the focus, see State::key)
        let Some(active) = self.im.active.clone().filter(|a| a.window == window) else {
            return false;
        };
        let Some(Some(method)) = self.im.methods.get_mut(&active.conn) else {
            return false;
        };
        let pressed = key[0] & 0x7f == 2;
        if pressed {
            self.im.held.insert(key[1].into());
        } else {
            self.im.held.remove(&key[1].into());
        }
        // a key the client never saw pressed is not released either
        method.key(key) || !pressed && !self.client_has_key(key[1].into())
    }

    fn client_has_key(&self, code: u32) -> bool {
        self.keyboard.pressed_keys().contains(&Keycode::new(code))
    }

    /// a key that came back; releases: the input method hears of those too
    fn key_from_im(&mut self, code: u32, pressed: bool, time: u32, releases: bool) {
        if !pressed && !self.client_has_key(code) {
            return;
        }
        self.send_key(code, pressed, time);
        // released in the meantime: else it would repeat for ever
        if pressed && !releases && !self.im.held.contains(&code) {
            self.send_key(code, false, time);
        }
    }

    /// an event of the connection that is about its input method
    pub fn im_event(&mut self, conn: &Rc<XSide>, event: crate::x::ImEvent) {
        use crate::x::ImEvent;
        let id = key(conn);
        let Some(Some(method)) = self.im.methods.get_mut(&id) else {
            return;
        };
        let did = match event {
            ImEvent::Connected(window) => {
                method.connected(window);
                return;
            }
            ImEvent::Destroyed(window) if method.has_window(window) => Err(Gone),
            ImEvent::Destroyed(_) => return,
            ImEvent::Part(data, more) => method.part(&data, more),
            ImEvent::Message(property) => match conn.xim_message(property) {
                Some(data) => method.messages(&data),
                None => return,
            },
        };
        let releases = method.wants_releases();
        let Ok(did) = did else {
            return self.im_gone(id);
        };
        let here = self.im.active.as_ref().is_some_and(|a| a.conn == id);
        for what in did {
            match what {
                Did::Ready => {} // (update_im goes on)
                _ if !here => {}
                Did::Commit(text) => self.im.commit.push_str(&text),
                Did::Preedit => self.im.preedit_changed = true,
                Did::Key(code, pressed, time) => {
                    // in the order it was typed
                    self.send_text();
                    self.key_from_im(code, pressed, time, releases);
                }
            }
        }
    }

    /// tell the client what was typed, and what is being composed
    fn send_text(&mut self) {
        if self.im.commit.is_empty() && !self.im.preedit_changed {
            return;
        }
        // (a NUL cannot be sent)
        let mut commit = std::mem::take(&mut self.im.commit).replace('\0', "");
        // text was typed, and nothing said yet of what was composed: that
        // is most likely what it was made of, and not to be seen again
        let composed = std::mem::take(&mut self.im.preedit_changed);
        let Some(active) = &self.im.active else {
            return;
        };
        let Some(input) = self.im.inputs.iter().find(|i| i.object == active.object) else {
            return;
        };
        let method = self.im.methods.get(&active.conn).and_then(Option::as_ref);
        let (preedit, cursor) = method
            .filter(|m| composed && m.shows_preedit())
            .map(|m| m.preedit())
            .unwrap_or_default();
        while commit.len() > MAX_TEXT {
            let rest = commit.split_off(commit.floor_char_boundary(MAX_TEXT));
            input.object.commit_string(Some(commit));
            input.object.done(input.serial);
            commit = rest;
        }
        if !preedit.is_empty() && !preedit.contains('\0') {
            let end = preedit.floor_char_boundary(MAX_TEXT);
            let cursor = cursor.min(end) as i32;
            let text = preedit[..end].to_string();
            input.object.preedit_string(Some(text), cursor, cursor);
        }
        if !commit.is_empty() {
            input.object.commit_string(Some(commit));
        }
        input.object.done(input.serial);
    }
}
