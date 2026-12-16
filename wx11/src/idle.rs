// SPDX-License-Identifier: MIT
//
// zwp_idle_inhibit_manager_v1: a video player keeps the screen on. The
// client's own X connection holds off the X server's screen saver and DPMS
// (MIT-SCREEN-SAVER Suspend), so that it ends at the latest with the client.

use std::rc::{Rc, Weak};

use smithay::delegate_idle_inhibit;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::Resource;
use smithay::wayland::compositor::get_parent;
use smithay::wayland::idle_inhibit::IdleInhibitHandler;

use crate::x::XSide;
use crate::State;

#[derive(Default)]
pub struct Idle {
    /// the surfaces that want the screen on, once for each inhibitor
    surfaces: Vec<WlSurface>,
    /// the connections that hold off the screen saver
    held: Vec<Weak<XSide>>,
}

impl IdleInhibitHandler for State {
    fn inhibit(&mut self, surface: WlSurface) {
        self.idle.surfaces.push(surface);
    }

    fn uninhibit(&mut self, surface: WlSurface) {
        if let Some(i) = self.idle.surfaces.iter().position(|s| s == &surface) {
            self.idle.surfaces.swap_remove(i);
        }
    }
}

delegate_idle_inhibit!(State);

impl State {
    /// hold off the screen saver for the clients that want it and have the
    /// surface on the screen
    pub fn update_idle(&mut self) {
        if self.idle.surfaces.is_empty() && self.idle.held.is_empty() {
            return;
        }
        self.idle.surfaces.retain(|s| s.is_alive());
        let mut wanted: Vec<Rc<XSide>> = Vec::new();
        for surface in &self.idle.surfaces {
            let mut root = surface.clone();
            while let Some(parent) = get_parent(&root) {
                root = parent;
            }
            let conn = match self.window_of_surface(&root) {
                Some(window) => self.conn_of_window(window),
                None => None,
            };
            if let Some(conn) = conn.filter(|c| !wanted.iter().any(|w| Rc::ptr_eq(w, c))) {
                wanted.push(conn);
            }
        }
        let held: Vec<_> = self.idle.held.iter().filter_map(Weak::upgrade).collect();
        for conn in &held {
            if !wanted.iter().any(|w| Rc::ptr_eq(w, conn)) {
                conn.suspend_screen_saver(false);
            }
        }
        for conn in &wanted {
            if !held.iter().any(|h| Rc::ptr_eq(h, conn)) {
                conn.suspend_screen_saver(true);
            }
        }
        self.idle.held = wanted.iter().map(Rc::downgrade).collect();
    }
}
