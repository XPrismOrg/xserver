// SPDX-License-Identifier: MIT
//
// The client side of the X Input Method protocol ("The Input Method
// Protocol", version 1.0, over its X transport): how X applications use
// input methods such as fcitx5 and ibus. A connection sends the keys typed
// to the input method and hears what text they make, or gets them back.
// im.rs connects this to Wayland's text input.

use std::collections::{HashMap, VecDeque};
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use crate::ctext;
use crate::x::XSide;

/// what the input method did
pub enum Did {
    /// it can be used now
    Ready,
    /// text was typed
    Commit(String),
    /// the text being composed changed (Xim::preedit)
    Preedit,
    /// a key it does not want: pressed or released
    Key(u32, bool, u32),
}

/// the connection is of no use any more
pub struct Gone;

/// a key event as the X server sent it
pub type RawKey = [u8; 32];

/// an input method that does not answer for so long is given up on
const PATIENCE: Duration = Duration::from_secs(3);
/// more than the keys typed in that time
const MAX_SENT: usize = 256;

// the protocol's messages
const CONNECT: u8 = 1;
const CONNECT_REPLY: u8 = 2;
const DISCONNECT: u8 = 3;
const DISCONNECT_REPLY: u8 = 4;
const ERROR: u8 = 20;
const OPEN: u8 = 30;
const OPEN_REPLY: u8 = 31;
const CLOSE_REPLY: u8 = 33;
const SET_EVENT_MASK: u8 = 37;
const ENCODING_NEGOTIATION: u8 = 38;
const ENCODING_NEGOTIATION_REPLY: u8 = 39;
const GET_IM_VALUES: u8 = 44;
const GET_IM_VALUES_REPLY: u8 = 45;
const CREATE_IC: u8 = 50;
const CREATE_IC_REPLY: u8 = 51;
const DESTROY_IC: u8 = 52;
const SET_IC_VALUES: u8 = 54;
const SET_IC_FOCUS: u8 = 58;
const UNSET_IC_FOCUS: u8 = 59;
const FORWARD_EVENT: u8 = 60;
const SYNC: u8 = 61;
const SYNC_REPLY: u8 = 62;
const COMMIT: u8 = 63;
const RESET_IC: u8 = 64;
const PREEDIT_START: u8 = 73;
const PREEDIT_START_REPLY: u8 = 74;
const PREEDIT_DRAW: u8 = 75;
const PREEDIT_CARET: u8 = 76;
const PREEDIT_CARET_REPLY: u8 = 77;
const PREEDIT_DONE: u8 = 78;

// how composed text is shown: by us (callbacks), by the input method over
// the window, or in a window of its own; and no status area
const PREEDIT_CALLBACKS: u32 = 0x0002;
const STYLES: [u32; 7] = [0x0402, 0x0802, 0x0404, 0x0804, 0x0408, 0x0808, 0x0810];

const KEY_PRESS: u8 = 2;
const KEY_PRESS_MASK: u32 = 1;
const KEY_RELEASE_MASK: u32 = 2;

/// a message being written, in our byte order
#[derive(Default)]
struct Writer(Vec<u8>);

impl Writer {
    fn u8(mut self, v: u8) -> Self {
        self.0.push(v);
        self
    }
    fn u16(mut self, v: u16) -> Self {
        self.0.extend(v.to_ne_bytes());
        self
    }
    fn u32(mut self, v: u32) -> Self {
        self.0.extend(v.to_ne_bytes());
        self
    }
    fn bytes(mut self, v: &[u8]) -> Self {
        self.0.extend(v);
        self
    }
    fn pad(mut self) -> Self {
        self.0.resize(self.0.len().next_multiple_of(4), 0);
        self
    }
    /// an attribute: its number, size and value
    fn attribute(self, id: u16, value: &[u8]) -> Self {
        self.u16(id).u16(value.len() as u16).bytes(value).pad()
    }
}

/// a message being read: None past its end
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn bytes(&mut self, n: usize) -> Option<&'a [u8]> {
        let (a, b) = self.0.split_at_checked(n)?;
        self.0 = b;
        Some(a)
    }
    fn u16(&mut self) -> Option<u16> {
        Some(u16::from_ne_bytes(self.bytes(2)?.try_into().ok()?))
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_ne_bytes(self.bytes(4)?.try_into().ok()?))
    }
    /// a list of 16-bit size n (from where the size's count starts)
    fn skip_pad(&mut self, n: usize) {
        let _ = self.bytes(n.next_multiple_of(4) - n);
    }
    /// the attributes an input method has: their numbers by name
    fn attributes(&mut self, size: usize) -> Option<HashMap<String, u16>> {
        let mut list = Reader(self.bytes(size)?);
        let mut out = HashMap::new();
        while let (Some(id), Some(_type), Some(n)) = (list.u16(), list.u16(), list.u16()) {
            let name = list.bytes(n.into())?;
            list.skip_pad(2 + usize::from(n));
            out.insert(String::from_utf8_lossy(name).into_owned(), id);
        }
        Some(out)
    }
}

#[derive(PartialEq, Clone, Copy, PartialOrd, Debug)]
enum Phase {
    /// waiting for the window to send messages to
    Window,
    Connecting,
    Opening,
    Asking,
    Ready,
}

/// an input context: one for each window that text is typed in, so that
/// each keeps its own mode
#[derive(Default)]
struct Context {
    /// 0: not made yet
    id: u16,
    /// the key events that it wants, and wants us to wait for
    masks: Option<(u32, u32)>,
    spot: Option<(i16, i16)>,
}

pub struct Xim {
    conn: Weak<XSide>,
    /// the input method's window, and the one it listens on
    server: u32,
    to: u32,
    phase: Phase,
    /// the parts of a message so far
    parts: Vec<u8>,
    id: u16,
    ic_attributes: HashMap<String, u16>,
    style: u32,
    masks: (u32, u32),
    contexts: HashMap<u32, Context>,
    /// the windows whose contexts are being made
    making: VecDeque<u32>,
    /// the window that text is typed in
    focus: Option<u32>,
    /// the text being composed, and where the cursor is in it
    preedit: Vec<char>,
    caret: usize,
    /// the keys that wait for their context to be made
    held: Vec<RawKey>,
    /// and those it is to confirm, in order, with whether it gave them back
    /// already (an input method may give a key back and then confirm it,
    /// or do one of the two)
    sent: VecDeque<(RawKey, bool)>,
    /// since when we wait for an answer
    waiting: Option<Instant>,
    /// properties for long messages: several, as the input method may not
    /// have read the last one yet
    property: u32,
}

impl Xim {
    /// connect to the input method called name, or any if None
    pub fn start(conn: &Rc<XSide>, name: Option<&str>) -> Option<Xim> {
        let server = conn.xim_server(name)?;
        conn.xim_connect(server);
        Some(Xim {
            conn: Rc::downgrade(conn),
            server,
            to: 0,
            phase: Phase::Window,
            parts: Vec::new(),
            id: 0,
            ic_attributes: HashMap::new(),
            style: 0,
            masks: (KEY_PRESS_MASK, 0),
            contexts: HashMap::new(),
            making: VecDeque::new(),
            focus: None,
            preedit: Vec::new(),
            caret: 0,
            held: Vec::new(),
            sent: VecDeque::new(),
            waiting: Some(Instant::now()),
            property: 0,
        })
    }

    pub fn is_ready(&self) -> bool {
        self.phase == Phase::Ready
    }

    /// is one of the input method's windows this one?
    pub fn has_window(&self, window: u32) -> bool {
        window != 0 && (window == self.server || window == self.to)
    }

    /// does it take too long?
    pub fn is_stuck(&self) -> bool {
        self.waiting.is_some_and(|t| t.elapsed() > PATIENCE)
    }

    /// the text being composed, and the cursor's place in it in bytes
    pub fn preedit(&self) -> (String, usize) {
        let before: String = self.preedit[..self.caret.min(self.preedit.len())]
            .iter()
            .collect();
        (self.preedit.iter().collect(), before.len())
    }

    /// the keys that it has not dealt with
    pub fn unanswered(&mut self) -> Vec<RawKey> {
        let sent = self.sent.drain(..).filter(|(_, back)| !back);
        sent.map(|(k, _)| k).chain(self.held.drain(..)).collect()
    }

    /// how many keys it has said nothing about yet
    fn unanswered_count(&self) -> usize {
        self.sent.iter().filter(|(_, back)| !back).count()
    }

    fn send(&mut self, opcode: u8, body: Writer) {
        let body = body.pad().0;
        let mut all = vec![opcode, 0];
        all.extend(((body.len() / 4) as u16).to_ne_bytes());
        all.extend(body);
        if let Some(conn) = self.conn.upgrade() {
            self.property = (self.property + 1) % 16;
            conn.xim_send(self.to, &all, self.property);
        }
    }

    /// a message about a context: both numbers come first
    fn about(&self, context: u16) -> Writer {
        Writer::default().u16(self.id).u16(context)
    }

    /// text is typed in this window from now on, or nowhere
    pub fn set_focus(&mut self, window: Option<u32>) {
        if self.focus == window || self.phase != Phase::Ready {
            return;
        }
        if let Some(id) = self.focused() {
            // what was being composed is not wanted any more
            if !self.preedit.is_empty() {
                self.send(RESET_IC, self.about(id));
            }
            self.send(UNSET_IC_FOCUS, self.about(id));
        }
        self.preedit.clear();
        self.caret = 0;
        self.sent.clear();
        self.held.clear();
        self.focus = window;
        let Some(window) = window else {
            return;
        };
        match self.contexts.get(&window) {
            Some(c) if c.id != 0 => self.send(SET_IC_FOCUS, self.about(c.id)),
            Some(_) => {} // (once it is made)
            None => self.make_context(window),
        }
    }

    /// the window is gone
    pub fn forget(&mut self, window: u32) {
        if self.focus == Some(window) {
            self.set_focus(None);
        }
        // one still being made stays until then
        if self.contexts.get(&window).is_some_and(|c| c.id != 0) {
            let context = self.contexts.remove(&window).unwrap();
            self.send(DESTROY_IC, self.about(context.id));
        }
    }

    pub fn windows(&self) -> Vec<u32> {
        self.contexts.keys().copied().collect()
    }

    /// the number of the context that has the focus
    fn focused(&self) -> Option<u16> {
        let context = self.contexts.get(&self.focus?)?;
        (context.id != 0).then_some(context.id)
    }

    fn attribute(&self, name: &str) -> Option<u16> {
        self.ic_attributes.get(name).copied()
    }

    /// the place for the list of candidates, as an attribute
    fn spot(&self, (x, y): (i16, i16)) -> Option<Writer> {
        let (nested, spot) = (
            self.attribute("preeditAttributes")?,
            self.attribute("spotLocation")?,
        );
        let place = Writer::default().u16(x as u16).u16(y as u16);
        let inner = Writer::default().attribute(spot, &place.0);
        Some(Writer::default().attribute(nested, &inner.0))
    }

    fn make_context(&mut self, window: u32) {
        let mut list = Writer::default();
        let values = [
            ("inputStyle", self.style),
            ("clientWindow", window),
            ("focusWindow", window),
        ];
        for (name, value) in values {
            if let Some(id) = self.attribute(name) {
                list = list.attribute(id, &value.to_ne_bytes());
            }
        }
        let body = Writer::default()
            .u16(self.id)
            .u16(list.0.len() as u16)
            .bytes(&list.0);
        self.send(CREATE_IC, body);
        self.waiting.get_or_insert_with(Instant::now);
        self.contexts.insert(window, Context::default());
        self.making.push_back(window);
    }

    /// where the cursor is, in the window that has the focus
    pub fn set_spot(&mut self, at: (i16, i16)) {
        let Some(context) = self.focus.and_then(|w| self.contexts.get_mut(&w)) else {
            return;
        };
        if context.spot == Some(at) {
            return;
        }
        context.spot = Some(at);
        self.send_spot();
    }

    fn send_spot(&mut self) {
        let context = self.focus.and_then(|w| self.contexts.get(&w));
        let Some((id, at)) = context.and_then(|c| Some((c.id, c.spot?))) else {
            return;
        };
        if let (true, Some(list)) = (id != 0, self.spot(at)) {
            let body = self.about(id).u16(list.0.len() as u16).u16(0);
            self.send(SET_IC_VALUES, body.bytes(&list.0));
        }
    }

    /// does it want to see this key? (then it has it now)
    pub fn key(&mut self, key: &RawKey) -> bool {
        let context = self.focus.and_then(|w| self.contexts.get(&w));
        let Some(context) = context.filter(|_| self.is_ready()) else {
            return false;
        };
        let wanted = match key[0] & 0x7f {
            KEY_PRESS => KEY_PRESS_MASK,
            _ => KEY_RELEASE_MASK,
        };
        if context.id != 0 && context.masks.unwrap_or(self.masks).0 & wanted == 0 {
            return false;
        }
        if self.held.len() < MAX_SENT {
            self.held.push(*key);
        }
        self.forward();
        true
    }

    /// does it hear of keys being released?
    pub fn wants_releases(&self) -> bool {
        let context = self.focus.and_then(|w| self.contexts.get(&w));
        let masks = context.and_then(|c| c.masks).unwrap_or(self.masks);
        masks.0 & KEY_RELEASE_MASK != 0
    }

    /// send the keys that wait for their context
    fn forward(&mut self) {
        let Some(id) = self.focused() else {
            return;
        };
        let context = &self.contexts[&self.focus.unwrap()];
        let sync = context.masks.unwrap_or(self.masks).1;
        for key in std::mem::take(&mut self.held) {
            let mask = match key[0] & 0x7f {
                KEY_PRESS => KEY_PRESS_MASK,
                _ => KEY_RELEASE_MASK,
            };
            let wait = sync & mask != 0;
            if wait {
                self.waiting.get_or_insert_with(Instant::now);
                if self.sent.len() >= MAX_SENT {
                    self.sent.pop_front();
                }
                self.sent.push_back((key, false));
            }
            // (the event has the lower half of its serial number, this the
            // upper)
            let body = self.about(id).u16(wait.into()).u16(0).bytes(&key);
            self.send(FORWARD_EVENT, body);
        }
    }

    /// the input method's window to talk to
    pub fn connected(&mut self, to: u32) {
        if self.phase != Phase::Window || to == 0 {
            return;
        }
        self.to = to;
        self.phase = Phase::Connecting;
        if let Some(conn) = self.conn.upgrade() {
            conn.watch_window(to);
        }
        let order = if cfg!(target_endian = "big") {
            b'B'
        } else {
            b'l'
        };
        // version 1.0, no authentication
        let body = Writer::default().u8(order).u8(0).u16(1).u16(0).u16(0);
        self.send(CONNECT, body);
    }

    /// part of a message in an event; more: not the last one
    pub fn part(&mut self, data: &[u8], more: bool) -> Result<Vec<Did>, Gone> {
        if self.parts.len() < 1 << 20 {
            self.parts.extend(data);
        }
        if more {
            return Ok(Vec::new());
        }
        let all = std::mem::take(&mut self.parts);
        self.messages(&all)
    }

    /// one message or several
    pub fn messages(&mut self, data: &[u8]) -> Result<Vec<Did>, Gone> {
        let mut all = Reader(data);
        let mut did = Vec::new();
        while let Some(&[opcode, _, a, b]) = all.bytes(4) {
            let size = usize::from(u16::from_ne_bytes([a, b])) * 4;
            // (cut short: read what there is)
            let body = all.bytes(size).unwrap_or(all.0);
            self.message(opcode, Reader(body), &mut did)?;
        }
        Ok(did)
    }

    fn message(&mut self, opcode: u8, r: Reader, did: &mut Vec<Did>) -> Result<(), Gone> {
        if self.to == 0 {
            return Ok(()); // not from an input method we asked
        }
        let (since, open) = (self.waiting.take(), self.unanswered_count());
        match opcode {
            DISCONNECT => {
                self.send(DISCONNECT_REPLY, Writer::default());
                return Err(Gone);
            }
            DISCONNECT_REPLY | CLOSE_REPLY => return Err(Gone),
            // while setting up, all of it was needed
            ERROR if !self.is_ready() || !self.making.is_empty() => return Err(Gone),
            // a message that is too short is left out
            _ => self.read(opcode, r, did).unwrap_or(Ok(()))?,
        }
        // patience starts again only when it answers a key: an input
        // method that talks without doing so is stuck all the same
        let left = self.unanswered_count();
        if left > 0 {
            self.waiting = since.filter(|_| left >= open).or(Some(Instant::now()));
        }
        if !self.is_ready() || !self.making.is_empty() {
            self.waiting = Some(Instant::now());
        }
        Ok(())
    }

    fn read(&mut self, opcode: u8, mut r: Reader, did: &mut Vec<Did>) -> Option<Result<(), Gone>> {
        match (opcode, self.phase) {
            (CONNECT_REPLY, Phase::Connecting) => {
                self.phase = Phase::Opening;
                let locale = ["LC_ALL", "LC_CTYPE", "LANG"]
                    .iter()
                    .filter_map(|v| std::env::var(v).ok())
                    .find(|v| !v.is_empty() && v.len() < 100)
                    .unwrap_or_else(|| "C".into());
                let body = Writer::default().u8(locale.len() as u8);
                self.send(OPEN, body.bytes(locale.as_bytes()));
                return Some(Ok(()));
            }
            (OPEN_REPLY, Phase::Opening) => {
                self.id = r.u16()?;
                let size = r.u16()?.into();
                let attributes = r.attributes(size)?;
                let size = r.u16()?.into();
                r.u16()?;
                self.ic_attributes = r.attributes(size)?;
                self.phase = Phase::Asking;
                let encoding = b"COMPOUND_TEXT";
                let list = Writer::default().u8(encoding.len() as u8).bytes(encoding);
                let body = Writer::default().u16(self.id).u16(list.0.len() as u16);
                let body = body.bytes(&list.0).pad().u16(0).u16(0);
                self.send(ENCODING_NEGOTIATION, body);
                let Some(styles) = attributes.get("queryInputStyle") else {
                    return Some(Err(Gone));
                };
                let body = Writer::default().u16(self.id).u16(2).u16(*styles);
                self.send(GET_IM_VALUES, body);
                return Some(Ok(()));
            }
            (ENCODING_NEGOTIATION_REPLY, _) => return Some(Ok(())),
            (GET_IM_VALUES_REPLY, Phase::Asking) => {
                r.bytes(8)?; // the method, the list's size, the number and size
                let n = r.u16()?;
                r.u16()?;
                let styles: Vec<u32> = (0..n).map_while(|_| r.u32()).collect();
                let Some(style) = STYLES.iter().find(|s| styles.contains(s)) else {
                    return Some(Err(Gone));
                };
                self.style = *style;
                self.phase = Phase::Ready;
                did.push(Did::Ready);
                return Some(Ok(()));
            }
            _ => {}
        }
        let (method, id) = (r.u16()?, r.u16()?);
        if method != self.id {
            return Some(Ok(()));
        }
        match opcode {
            CREATE_IC_REPLY => {
                let window = self.making.pop_front()?;
                let context = self.contexts.get_mut(&window)?;
                context.id = id;
                if self.focus == Some(window) {
                    self.send(SET_IC_FOCUS, self.about(id));
                    self.send_spot();
                    self.forward();
                }
                return Some(Ok(()));
            }
            SET_EVENT_MASK => {
                let masks = (r.u32()?, r.u32()?);
                match self.contexts.values_mut().find(|c| c.id == id && id != 0) {
                    Some(context) => context.masks = Some(masks),
                    None => self.masks = masks,
                }
                return Some(Ok(()));
            }
            SYNC => {
                self.send(SYNC_REPLY, self.about(id));
                return Some(Ok(()));
            }
            SYNC_REPLY => {
                // it is done with the first key, whatever came of that
                self.sent.pop_front();
                return Some(Ok(()));
            }
            PREEDIT_START => {
                // as long as it likes
                let body = self.about(id).u32(u32::MAX);
                self.send(PREEDIT_START_REPLY, body);
            }
            _ => {}
        }
        // the rest is about what is typed: not for a window left meanwhile
        let here = self.focused() == Some(id);
        match opcode {
            FORWARD_EVENT => {
                let flag = r.u16()?;
                r.u16()?;
                let key: RawKey = r.bytes(32)?.try_into().ok()?;
                if flag & 1 != 0 {
                    self.send(SYNC_REPLY, self.about(id));
                }
                let same = |(s, back): &(RawKey, bool)| !back && s[..2] == key[..2];
                if let Some(i) = self.sent.iter().position(same) {
                    self.sent[i].1 = true;
                    // it answers in order, so what it gave back before this
                    // and has not confirmed, it never will
                    let mut n = 0;
                    self.sent.retain(|(_, back)| {
                        n += 1;
                        n > i || !back
                    });
                }
                let kind = key[0] & 0x7f;
                // X's key codes start at 8: others are made up
                if here && key[1] >= 8 && (kind == KEY_PRESS || kind == KEY_PRESS + 1) {
                    let time = u32::from_ne_bytes(key[4..8].try_into().ok()?);
                    did.push(Did::Key(key[1].into(), kind == KEY_PRESS, time));
                }
            }
            COMMIT => {
                let flag = r.u16()?;
                if flag & 1 != 0 {
                    self.send(SYNC_REPLY, self.about(id));
                }
                let mut text = String::new();
                if flag & 4 != 0 {
                    r.u16()?;
                    let keysym = r.u32()?;
                    if flag & 2 == 0 {
                        text.extend(keysym_char(keysym));
                    }
                }
                if flag & 2 != 0 {
                    let n = r.u16()?.into();
                    text = ctext::to_string(r.bytes(n)?);
                }
                if here && !text.is_empty() {
                    did.push(Did::Commit(text));
                }
            }
            PREEDIT_DRAW if here => {
                let caret = r.u32()?;
                let (first, length) = (r.u32()? as usize, r.u32()? as usize);
                let status = r.u32()?;
                let n = r.u16()?.into();
                let new = r.bytes(n)?;
                let new = match status & 1 {
                    0 => ctext::to_string(new),
                    _ => String::new(), // (bit 0: no string)
                };
                let first = first.min(self.preedit.len());
                let end = first.saturating_add(length).min(self.preedit.len());
                self.preedit.splice(first..end, new.chars());
                self.preedit.truncate(4000);
                self.caret = (caret as usize).min(self.preedit.len());
                did.push(Did::Preedit);
            }
            PREEDIT_CARET => {
                let (position, direction) = (r.u32()? as usize, r.u32()?);
                let last = self.preedit.len();
                if here {
                    self.caret = match direction {
                        0 => self.caret.saturating_add(1).min(last), // forward
                        1 => self.caret.saturating_sub(1),
                        8 => 0,    // to the line's start
                        9 => last, // and its end
                        10 => position.min(last),
                        _ => self.caret,
                    };
                    did.push(Did::Preedit);
                }
                let body = self.about(id).u32(self.caret as u32);
                self.send(PREEDIT_CARET_REPLY, body);
            }
            PREEDIT_START | PREEDIT_DONE if here => {
                self.preedit.clear();
                self.caret = 0;
                did.push(Did::Preedit);
            }
            _ => {}
        }
        Some(Ok(()))
    }

    /// is composed text ours to show?
    pub fn shows_preedit(&self) -> bool {
        self.style & PREEDIT_CALLBACKS != 0
    }
}

impl Drop for Xim {
    fn drop(&mut self) {
        if self.phase > Phase::Connecting {
            self.send(DISCONNECT, Writer::default());
        }
    }
}

fn keysym_char(keysym: u32) -> Option<char> {
    smithay::input::keyboard::Keysym::new(keysym).key_char()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ready() -> Xim {
        Xim {
            conn: Weak::new(),
            server: 1,
            to: 2,
            phase: Phase::Ready,
            parts: Vec::new(),
            id: 1,
            ic_attributes: HashMap::new(),
            style: STYLES[0],
            masks: (1, 1),
            contexts: HashMap::from([(
                9,
                Context {
                    id: 5,
                    ..Default::default()
                },
            )]),
            making: VecDeque::new(),
            focus: Some(9),
            preedit: Vec::new(),
            caret: 0,
            held: Vec::new(),
            sent: VecDeque::new(),
            waiting: None,
            property: 0,
        }
    }

    fn draw(xim: &mut Xim, caret: u32, first: u32, length: u32, text: &str) {
        let w = Writer::default().u16(1).u16(5).u32(caret).u32(first);
        let w = w.u32(length).u32(2).u16(text.len() as u16);
        let body = w.bytes(text.as_bytes()).pad().0;
        let mut did = Vec::new();
        let _ = xim.message(PREEDIT_DRAW, Reader(&body), &mut did);
        assert!(matches!(did[..], [Did::Preedit]));
    }

    #[test]
    fn composed_text_is_edited() {
        let mut xim = ready();
        draw(&mut xim, 2, 0, 0, "\x1b%Gnı\x1b%@");
        assert_eq!(xim.preedit(), ("nı".into(), 3));
        draw(&mut xim, 1, 1, 1, "ih");
        assert_eq!(xim.preedit(), ("nih".into(), 1));
        draw(&mut xim, 99, 7, u32::MAX, "!");
        assert_eq!(xim.preedit(), ("nih!".into(), 4));
        draw(&mut xim, 0, 0, u32::MAX, "");
        assert_eq!(xim.preedit(), (String::new(), 0));
    }

    fn answer(xim: &mut Xim, opcode: u8, key: Option<&RawKey>) {
        let mut w = Writer::default().u16(1).u16(5);
        if let Some(key) = key {
            w = w.u16(1).u16(0).bytes(key);
        }
        let _ = xim.message(opcode, Reader(&w.pad().0), &mut Vec::new());
    }

    /// it gives a key back and confirms it; that confirmation may come
    /// after the next key went to it, which it never answers
    #[test]
    fn a_late_confirmation_is_for_the_key_given_back() {
        let mut xim = ready();
        let (mut one, mut two) = ([0; 32], [0; 32]);
        one[..2].copy_from_slice(&[KEY_PRESS, 36]);
        two[..2].copy_from_slice(&[KEY_PRESS, 31]);
        assert!(xim.key(&one));
        answer(&mut xim, FORWARD_EVENT, Some(&one));
        assert!(xim.waiting.is_none());
        assert!(xim.key(&two));
        let since = xim.waiting;
        answer(&mut xim, SYNC_REPLY, None);
        assert_eq!(xim.waiting, since);
        assert_eq!(xim.unanswered(), vec![two]);
    }

    /// one that never confirms what it gives back
    #[test]
    fn keys_given_back_without_confirmation() {
        let mut xim = ready();
        for code in 10..20u8 {
            let mut key = [0; 32];
            key[..2].copy_from_slice(&[KEY_PRESS, code]);
            xim.key(&key);
            answer(&mut xim, FORWARD_EVENT, Some(&key));
        }
        assert_eq!(xim.sent.len(), 1);
        assert!(xim.waiting.is_none() && xim.unanswered().is_empty());
    }

    /// an input method may send anything
    #[test]
    fn nonsense_is_harmless() {
        let mut seed = 1u64;
        let mut random = move || {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 33) as u32
        };
        for _ in 0..20000 {
            let mut xim = ready();
            xim.phase = [
                Phase::Connecting,
                Phase::Opening,
                Phase::Asking,
                Phase::Ready,
            ][random() as usize % 4];
            for _ in 0..4 {
                let n = random() as usize % 60;
                let mut data = vec![(random() % 90) as u8, 0, (n / 4) as u8, 0];
                data.extend([1, 0, 5, 0]);
                data.extend((0..n).map(|_| match random() % 3 {
                    0 => 0,
                    1 => (random() % 8) as u8,
                    _ => random() as u8,
                }));
                let _ = xim.messages(&data);
                let _ = xim.preedit();
                xim.key(&[2; 32]);
            }
        }
    }
}
