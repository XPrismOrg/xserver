// SPDX-License-Identifier: MIT

use std::rc::Rc;

use smithay::input::touch::{
    DownEvent, GrabStartData, MotionEvent, OrientationEvent, ShapeEvent, TouchGrab, TouchHandle,
    TouchInnerHandle, UpEvent,
};
use smithay::input::{Seat, SeatState};
use smithay::reexports::wayland_server::{
    backend::ClientId,
    delegate_dispatch, delegate_global_dispatch,
    protocol::{
        wl_keyboard::WlKeyboard, wl_pointer::WlPointer, wl_seat, wl_surface::WlSurface, wl_touch,
    },
    Client, DataInit, Dispatch, DisplayHandle, Resource,
};
use smithay::utils::{Logical, Point, Serial, SERIAL_COUNTER};
use smithay::wayland::seat::{
    KeyboardUserData, PointerUserData, SeatGlobalData, SeatUserData, TouchUserData,
};

use crate::{surface_under, State};

pub(crate) struct Contact {
    slot: u32,
    window: u32,
    time: u32,
}

pub(crate) fn add_touch(seat: &mut Seat<State>) -> TouchHandle<State> {
    seat.add_touch_with_default_grab(|| Box::new(XTouchGrab))
}

/// X11 has already chosen the destination for each contact. Keep Smithay's
/// per-slot focus without letting the first contact grab all later contacts.
struct XTouchGrab;

impl TouchGrab<State> for XTouchGrab {
    fn down(
        &mut self,
        state: &mut State,
        handle: &mut TouchInnerHandle<'_, State>,
        focus: Option<(WlSurface, Point<f64, Logical>)>,
        event: &DownEvent,
        seq: Serial,
    ) {
        handle.down(state, focus, event, seq);
    }

    fn up(
        &mut self,
        state: &mut State,
        handle: &mut TouchInnerHandle<'_, State>,
        event: &UpEvent,
        seq: Serial,
    ) {
        handle.up(state, event, seq);
    }

    fn motion(
        &mut self,
        state: &mut State,
        handle: &mut TouchInnerHandle<'_, State>,
        focus: Option<(WlSurface, Point<f64, Logical>)>,
        event: &MotionEvent,
        seq: Serial,
    ) {
        handle.motion(state, focus, event, seq);
    }

    fn frame(&mut self, state: &mut State, handle: &mut TouchInnerHandle<'_, State>, seq: Serial) {
        handle.frame(state, seq);
    }

    fn cancel(&mut self, state: &mut State, handle: &mut TouchInnerHandle<'_, State>, seq: Serial) {
        handle.cancel(state, seq);
    }

    fn shape(
        &mut self,
        state: &mut State,
        handle: &mut TouchInnerHandle<'_, State>,
        event: &ShapeEvent,
        seq: Serial,
    ) {
        handle.shape(state, event, seq);
    }

    fn orientation(
        &mut self,
        state: &mut State,
        handle: &mut TouchInnerHandle<'_, State>,
        event: &OrientationEvent,
        seq: Serial,
    ) {
        handle.orientation(state, event, seq);
    }

    fn start_data(&self) -> &GrabStartData<State> {
        unreachable!("WX11 uses the X11 touch grab")
    }

    fn unset(&mut self, _: &mut State) {}
}

impl State {
    pub(crate) fn update_touch_capability(&mut self) {
        match (self.x.has_touchscreen(), self.touch.is_some()) {
            (true, false) => self.touch = Some(add_touch(&mut self.seat)),
            (false, true) => {
                for (id, _) in std::mem::take(&mut self.touch_clients) {
                    self.update_touch_selection(&id, false);
                }
                self.touch = None;
                self.seat.remove_touch();
            }
            _ => {}
        }
    }

    pub(crate) fn client_uses_touch(&self, surface: &WlSurface) -> bool {
        surface
            .client()
            .is_some_and(|client| self.touch_clients.contains_key(&client.id()))
    }

    fn update_touch_selection(&mut self, client: &ClientId, enabled: bool) {
        let Some((conn, _)) = self.clients.get(client) else {
            return;
        };
        let conn = conn.clone();
        let windows: Vec<_> = self
            .toplevels
            .values()
            .map(|top| (top.x.as_ref(), top.window))
            .chain(
                self.popups
                    .values()
                    .map(|popup| (popup.x.as_ref(), popup.window)),
            )
            .filter_map(|(owner, window)| {
                window.filter(|_| owner.is_some_and(|x| Rc::ptr_eq(x, &conn)))
            })
            .collect();
        for win in windows {
            if !enabled {
                self.end_window_touches(win);
            }
            conn.select_touch(win, enabled);
        }
    }

    pub(crate) fn touch_down(&mut self, window: u32, id: u32, x: f64, y: f64, time: u32) {
        let Some(touch) = self.touch.clone() else {
            return;
        };
        let Some(root) = self.surface_for_window(window) else {
            return;
        };
        if self.contacts.contains_key(&id) || !self.client_uses_touch(&root) {
            return;
        }
        let (x, y) = crate::frame::on_surface(&root, (x, y), self.scale);
        let (surface, (ox, oy)) = surface_under(&root, x, y);
        // XI2 IDs keep increasing. Reuse slots once they are released so
        // Smithay's slot state is bounded by the simultaneous contacts.
        let slot = (0..)
            .find(|slot| self.contacts.values().all(|contact| contact.slot != *slot))
            .unwrap();
        self.contacts.insert(id, Contact { slot, window, time });
        touch.down(
            self,
            Some((surface, (f64::from(ox), f64::from(oy)).into())),
            &DownEvent {
                slot: Some(slot).into(),
                location: (x, y).into(),
                serial: SERIAL_COUNTER.next_serial(),
                time,
            },
        );
        // XI2 carries individual events and does not expose hardware frames.
        touch.frame(self);
    }

    pub(crate) fn touch_motion(&mut self, window: u32, id: u32, x: f64, y: f64, time: u32) {
        let Some(contact) = self.contacts.get_mut(&id).filter(|c| c.window == window) else {
            return;
        };
        contact.time = time;
        let slot = Some(contact.slot).into();
        let root = self.surface_for_window(window);
        let (x, y) = root.map_or((x / self.scale, y / self.scale), |root| {
            crate::frame::on_surface(&root, (x, y), self.scale)
        });
        if let Some(touch) = self.touch.clone() {
            touch.motion(
                self,
                None,
                &MotionEvent {
                    slot,
                    location: (x, y).into(),
                    time,
                },
            );
            touch.frame(self);
        }
    }

    pub(crate) fn touch_up(&mut self, window: u32, id: u32, time: u32) {
        if self
            .contacts
            .get(&id)
            .is_some_and(|contact| contact.window == window)
        {
            let contact = self.contacts.remove(&id).unwrap();
            self.release_touch(contact.slot, time);
        }
    }

    fn release_touch(&mut self, slot: u32, time: u32) {
        if let Some(touch) = self.touch.clone() {
            touch.up(
                self,
                &UpEvent {
                    slot: Some(slot).into(),
                    serial: SERIAL_COUNTER.next_serial(),
                    time,
                },
            );
            touch.frame(self);
        }
    }

    pub(crate) fn end_window_touches(&mut self, window: u32) {
        let contacts: Vec<_> = self
            .contacts
            .extract_if(|_, contact| contact.window == window)
            .collect();
        for (_, contact) in contacts {
            self.release_touch(contact.slot, contact.time);
        }
    }
}

// Let Smithay manage the Wayland seat resources. Observe GetTouch and release
// so clients without a wl_touch keep getting X11's normal mouse emulation.
delegate_global_dispatch!(State: [wl_seat::WlSeat: SeatGlobalData<State>] => SeatState<State>);
delegate_dispatch!(State: [WlPointer: PointerUserData<State>] => SeatState<State>);
delegate_dispatch!(State: [WlKeyboard: KeyboardUserData<State>] => SeatState<State>);

impl Dispatch<wl_seat::WlSeat, SeatUserData<State>> for State {
    fn request(
        state: &mut Self,
        client: &Client,
        seat: &wl_seat::WlSeat,
        request: wl_seat::Request,
        data: &SeatUserData<State>,
        display: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let get_touch = matches!(request, wl_seat::Request::GetTouch { .. });
        <SeatState<Self> as Dispatch<_, _, Self>>::request(
            state, client, seat, request, data, display, data_init,
        );
        if get_touch && state.touch.is_some() {
            let id = client.id();
            let listeners = state.touch_clients.entry(id.clone()).or_default();
            *listeners += 1;
            if *listeners == 1 {
                state.update_touch_selection(&id, true);
            }
        }
    }

    fn destroyed(
        state: &mut Self,
        client: ClientId,
        seat: &wl_seat::WlSeat,
        data: &SeatUserData<State>,
    ) {
        <SeatState<Self> as Dispatch<_, _, Self>>::destroyed(state, client, seat, data);
    }
}

impl Dispatch<wl_touch::WlTouch, TouchUserData<State>> for State {
    fn request(
        state: &mut Self,
        client: &Client,
        touch: &wl_touch::WlTouch,
        request: wl_touch::Request,
        data: &TouchUserData<State>,
        display: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        <SeatState<Self> as Dispatch<_, _, Self>>::request(
            state, client, touch, request, data, display, data_init,
        );
    }

    fn destroyed(
        state: &mut Self,
        client: ClientId,
        touch: &wl_touch::WlTouch,
        data: &TouchUserData<State>,
    ) {
        let current = TouchHandle::<State>::from_resource(touch).as_ref() == state.touch.as_ref();
        <SeatState<Self> as Dispatch<_, _, Self>>::destroyed(state, client.clone(), touch, data);
        if !current {
            return;
        }
        if let Some(listeners) = state.touch_clients.get_mut(&client) {
            *listeners -= 1;
            if *listeners == 0 {
                state.touch_clients.remove(&client);
                state.update_touch_selection(&client, false);
            }
        }
    }
}
