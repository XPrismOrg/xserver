// SPDX-License-Identifier: MIT
//
// zwp_pointer_constraints_v1 and zwp_relative_pointer_v1: games lock the
// pointer and read how the mouse moves. A lock is an XInput 2 grab on the
// client's own X connection: the X server sends the raw motion to the grab's
// owner only, so nobody can watch the mouse without holding it. Confining is
// a core grab with confine_to. Both end when the window loses the focus.

use std::rc::Rc;
use std::time::{Duration, Instant};

use smithay::input::pointer::{PointerHandle, RelativeMotionEvent};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::Resource;
use smithay::utils::{Logical, Point};
use smithay::wayland::compositor::get_parent;
use smithay::wayland::pointer_constraints::{
    with_pointer_constraint, PointerConstraint, PointerConstraintsHandler,
};
use smithay::{delegate_pointer_constraints, delegate_relative_pointer};

use crate::frame::{in_window, on_surface};
use crate::scale::to_x;
use crate::x::XSide;
use crate::{surface_under, State};

/// the constraint in effect
pub struct Lock {
    surface: WlSurface,
    window: u32,
    conn: Rc<XSide>,
    /// locked in place, or else confined to the window
    locked: bool,
    /// where the pointer stays, in the window (pixels)
    at: (i32, i32),
    /// the surface's place in the window
    origin: (i32, i32),
    /// where the client wants the pointer afterwards, on the surface
    hint: Option<Point<f64, Logical>>,
}

/// what a client may have now
struct Wanted {
    surface: WlSurface,
    window: u32,
    locked: bool,
    active: bool,
    at: (f64, f64),
    origin: (i32, i32),
}

impl PointerConstraintsHandler for State {
    // update_lock() runs after every batch of requests
    fn new_constraint(&mut self, _: &WlSurface, _: &PointerHandle<Self>) {}

    fn cursor_position_hint(
        &mut self,
        surface: &WlSurface,
        _: &PointerHandle<Self>,
        location: Point<f64, Logical>,
    ) {
        if let Some(lock) = self.lock.as_mut().filter(|l| &l.surface == surface) {
            lock.hint = Some(location);
        }
    }
}

delegate_pointer_constraints!(State);
delegate_relative_pointer!(State);

impl State {
    /// the constraint of the surface under the pointer, if its window has
    /// the keyboard too
    fn wanted_lock(&self) -> Option<Wanted> {
        if self.wl_drag.is_some() || self.x_drag.is_some() {
            return None;
        }
        let surface = self.pointer.current_focus().filter(|s| s.is_alive())?;
        let mut root = surface.clone();
        while let Some(parent) = get_parent(&root) {
            root = parent;
        }
        if self.keyboard.current_focus().as_ref() != Some(&root) {
            return None;
        }
        let window = self.window_of_surface(&root)?;
        // the pointer stands still in a lock, whatever else it last heard
        let at = match &self.lock {
            Some(l) if l.locked && l.surface == surface => {
                on_surface(&root, (l.at.0.into(), l.at.1.into()), self.scale)
            }
            _ => self.pointer.current_location().into(),
        };
        let (under, origin) = surface_under(&root, at.0, at.1);
        if under != surface {
            return None;
        }
        with_pointer_constraint(&surface, &self.pointer, |constraint| {
            let constraint = constraint?;
            let active = constraint.is_active();
            let on_surface = (at.0 as i32 - origin.0, at.1 as i32 - origin.1);
            let inside = constraint
                .region()
                .is_none_or(|r| r.contains(Point::from(on_surface)));
            (active || inside).then(|| Wanted {
                surface: surface.clone(),
                window,
                locked: matches!(&*constraint, PointerConstraint::Locked(_)),
                active,
                at,
                origin,
            })
        })
    }

    /// make the X grab fit what the clients ask for and who has the focus
    pub fn update_lock(&mut self) {
        let wanted = self.wanted_lock();
        if let Some(lock) = &self.lock {
            let same = wanted.as_ref().is_some_and(|w| {
                w.active
                    && w.surface == lock.surface
                    && w.window == lock.window
                    && w.locked == lock.locked
            });
            if same {
                return;
            }
            self.end_lock();
        }
        // (a lock that has just ended starts again from here, if it may)
        let Some(wanted) = wanted else {
            return;
        };
        if self.lock_refused.is_some_and(|t| t.elapsed() < RETRY) {
            return;
        }
        let Some(conn) = self.conn_of_window(wanted.window) else {
            return;
        };
        let got = if wanted.locked {
            conn.lock_pointer(wanted.window)
        } else {
            conn.confine_pointer(wanted.window)
        };
        if !got {
            // someone else has a grab (a menu, the window manager)
            self.lock_refused = Some(Instant::now());
            return;
        }
        self.lock_refused = None;
        with_pointer_constraint(&wanted.surface, &self.pointer, |constraint| {
            // gone if it was for one time only, and has just ended
            if let Some(c) = constraint {
                c.activate();
            }
        });
        let at = in_window(&wanted.surface, wanted.at, self.scale);
        self.lock = Some(Lock {
            surface: wanted.surface,
            window: wanted.window,
            conn,
            locked: wanted.locked,
            at,
            origin: wanted.origin,
            hint: None,
        });
    }

    fn end_lock(&mut self) {
        let Some(lock) = self.lock.take() else {
            return;
        };
        if lock.locked {
            lock.conn.unlock_pointer();
            if let Some(hint) = lock.hint {
                let hint = (
                    hint.x + f64::from(lock.origin.0),
                    hint.y + f64::from(lock.origin.1),
                );
                // (a surface that is gone has no place any more)
                let (x, y) = match lock.surface.is_alive() {
                    true => in_window(&lock.surface, hint, self.scale),
                    false => (to_x(hint.0, self.scale), to_x(hint.1, self.scale)),
                };
                let inside = self.window_size(lock.window).is_some_and(|(w, h)| {
                    x >= 0 && y >= 0 && i64::from(x) < w.into() && i64::from(y) < h.into()
                });
                if inside {
                    lock.conn.warp_pointer(lock.window, x, y);
                }
            }
        } else {
            lock.conn.ungrab_pointer();
        }
        // the client hears of it when it is so
        lock.conn.wait();
        if lock.surface.is_alive() {
            with_pointer_constraint(&lock.surface, &self.pointer, |constraint| {
                if let Some(c) = constraint.filter(|c| c.is_active()) {
                    c.deactivate();
                }
            });
        }
    }

    /// is the pointer locked in place, by a client on conn?
    pub fn pointer_is_locked(&self, conn: &Rc<XSide>) -> bool {
        self.lock
            .as_ref()
            .is_some_and(|l| l.locked && Rc::ptr_eq(&l.conn, conn))
    }

    /// the pointer moved to x, y in the window of the lock: put it back
    pub fn locked_motion(&self, x: f64, y: f64) {
        if let Some(lock) = self.lock.as_ref().filter(|l| l.locked) {
            if (x as i32, y as i32) != lock.at {
                lock.conn.warp_pointer(lock.window, lock.at.0, lock.at.1);
            }
        }
    }

    /// the mouse moved by delta (raw: without acceleration)
    pub fn relative_motion(&mut self, delta: (f64, f64), raw: (f64, f64), time: u32) {
        let Some(surface) = self.pointer.current_focus() else {
            return;
        };
        let pointer = self.pointer.clone();
        let origin = self.lock.as_ref().map_or((0, 0), |l| l.origin);
        pointer.relative_motion(
            self,
            Some((surface, (f64::from(origin.0), f64::from(origin.1)).into())),
            &RelativeMotionEvent {
                delta: (delta.0 / self.scale, delta.1 / self.scale).into(),
                delta_unaccel: raw.into(),
                utime: u64::from(time) * 1000,
            },
        );
    }
}

/// after a refused grab, wait this long (asking is a round trip)
const RETRY: Duration = Duration::from_millis(100);
