// SPDX-License-Identifier: MIT
//
// What belongs to a window and what is only around it. A Wayland client may
// draw its own title bar and shadow, and says which part of its surface is
// the window itself (xdg_surface.set_window_geometry): sizes, the places of
// menus and the edges of the window all count from that part. X window
// managers that know _GTK_FRAME_EXTENTS are told how wide the shadow is;
// for others it is cut off.
//
// Who draws the title bar is agreed on with xdg-decoration or KDE's older
// server-decoration, and passed on as _MOTIF_WM_HINTS.

use std::cell::Cell;

use smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode;
use smithay::reexports::wayland_protocols_misc::server_decoration::server::org_kde_kwin_server_decoration::{
    Mode as KdeMode, OrgKdeKwinServerDecoration,
};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::WEnum;
use smithay::utils::{Logical, Point, Rectangle, Size};
use smithay::wayland::compositor::{
    get_parent, with_states, with_surface_tree_upward, RectangleKind, SurfaceAttributes,
    TraversalAction,
};
use smithay::wayland::shell::kde::decoration::{KdeDecorationHandler, KdeDecorationState};
use smithay::wayland::shell::xdg::decoration::XdgDecorationHandler;
use smithay::wayland::shell::xdg::{SurfaceCachedState, ToplevelSurface};
use smithay::{delegate_kde_decoration, delegate_xdg_decoration};

use crate::{place_in_tree, scale, State, SurfacePixels};

type Area = Rectangle<i32, Logical>;

/// more around a window than this is no shadow (in the client's units)
const MAX_SHADOW: i32 = 256;
/// with more rectangles than this, a region is not passed on to X: the
/// whole window takes input then
const MAX_RECTANGLES: usize = 1024;
/// the largest X window
const MAX_LENGTH: u32 = 32767;

/// how much of a surface tree its X window shows
#[derive(Clone, Copy, PartialEq)]
pub enum Part {
    /// the root surface as it is (popups, cursors)
    Surface,
    /// the window without the shadow around it
    Window,
    /// the window and its shadow
    Shadow,
}

/// the area shown, and the window itself in it, in the root surface's
/// coordinates
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Place {
    pub shown: Area,
    pub window: Area,
}

impl Place {
    /// root: the root surface's size; tree: what it and its subsurfaces
    /// cover; geometry: what the client calls its window, if it says
    pub fn new(root: Size<i32, Logical>, tree: Area, geometry: Option<Area>, part: Part) -> Place {
        let root = Rectangle::from_size(root);
        let window = geometry
            .filter(|g| g.size.w > 0 && g.size.h > 0)
            .and_then(|g| g.intersection(tree))
            .filter(|g| g.size.w > 0 && g.size.h > 0);
        let Some(window) = window else {
            return Place {
                shown: root,
                window: root,
            };
        };
        let shown = match part {
            Part::Surface => root,
            Part::Window => window,
            Part::Shadow => {
                let by = MAX_SHADOW;
                let around = Rectangle::new(
                    (
                        window.loc.x.saturating_sub(by),
                        window.loc.y.saturating_sub(by),
                    )
                        .into(),
                    (
                        window.size.w.saturating_add(2 * by),
                        window.size.h.saturating_add(2 * by),
                    )
                        .into(),
                );
                around.intersection(tree).unwrap_or(window)
            }
        };
        Place { shown, window }
    }

    /// how much wider and higher the X window is than the window itself
    pub fn extra(&self) -> (i32, i32) {
        let (shown, window) = (self.shown.size, self.window.size);
        ((shown.w - window.w).max(0), (shown.h - window.h).max(0))
    }

    /// what is around the window, in pixels of an X window of this size:
    /// left, right, top, bottom
    pub fn margins(&self, (w, h): (u32, u32), scale: f64) -> [u32; 4] {
        let px = |v: i32| scale::to_x(v.into(), scale).max(0) as u32;
        let left = px(self.window.loc.x - self.shown.loc.x).min(w);
        let top = px(self.window.loc.y - self.shown.loc.y).min(h);
        // (the last row and column belong to what is in the middle)
        let right_edge = self.shown.size.w - self.window.size.w;
        let bottom_edge = self.shown.size.h - self.window.size.h;
        [
            left,
            px(right_edge).saturating_sub(left).min(w - left),
            top,
            px(bottom_edge).saturating_sub(top).min(h - top),
        ]
    }
}

/// what the window manager is told about a window
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Look {
    /// the client draws its own title bar and edges
    pub own_frame: bool,
    /// its shadow in pixels: left, right, top, bottom
    pub margins: [u32; 4],
    /// the smallest and largest size of the X window, if limited
    pub min: Option<(u32, u32)>,
    pub max: Option<(u32, u32)>,
}

impl Look {
    pub fn new(root: &WlSurface, place: &Place, size: (u32, u32), scale: f64) -> Look {
        let (min, max, agreed) = with_states(root, |states| {
            let mut state = states.cached_state.get::<SurfaceCachedState>();
            let state = state.current();
            let agreed = states.data_map.get::<OwnFrame>().and_then(|f| f.0.get());
            (state.min_size, state.max_size, agreed)
        });
        let extra = place.extra();
        // 0: not limited
        let limit = |v: i32, extra: i32, none: u32| match v {
            1.. => scale::to_x(f64::from(v) + f64::from(extra), scale).clamp(1, MAX_LENGTH as i32)
                as u32,
            _ => none,
        };
        let pair = |s: Size<i32, Logical>, none: u32| {
            (s.w > 0 || s.h > 0).then(|| (limit(s.w, extra.0, none), limit(s.h, extra.1, none)))
        };
        let min = pair(min, 1);
        let max = pair(max, MAX_LENGTH)
            .filter(|max| min.is_none_or(|min| max.0 >= min.0 && max.1 >= min.1));
        Look {
            // GTK says nothing of title bars that it draws: what does not
            // ask for one, but knows its window from its surface, has one
            own_frame: agreed.unwrap_or(geometry_of(root).is_some()),
            margins: place.margins(size, scale),
            min,
            max,
        }
    }
}

/// who draws the title bar, as agreed: true for the client
#[derive(Default)]
struct OwnFrame(Cell<Option<bool>>);

/// where what a root surface's X window shows begins on the surface
#[derive(Default)]
struct Origin(Cell<(i32, i32)>);

pub fn set_origin(root: &WlSurface, place: &Place) {
    with_states(root, |states| {
        let origin = states.data_map.get_or_insert(Origin::default);
        origin.0.set((place.shown.loc.x, place.shown.loc.y));
    });
}

/// the point of a window's surface tree at the window's 0,0
pub fn origin(surface: &WlSurface) -> (i32, i32) {
    let mut root = surface.clone();
    while let Some(parent) = get_parent(&root) {
        root = parent;
    }
    with_states(&root, |states| {
        states.data_map.get::<Origin>().map(|o| o.0.get())
    })
    .unwrap_or_default()
}

/// x, y of a window (pixels) on its root surface
pub fn on_surface(root: &WlSurface, (x, y): (f64, f64), scale: f64) -> (f64, f64) {
    let (ox, oy) = origin(root);
    (x / scale + f64::from(ox), y / scale + f64::from(oy))
}

/// and the other way
pub fn in_window(surface: &WlSurface, (x, y): (f64, f64), scale: f64) -> (i32, i32) {
    let (ox, oy) = origin(surface);
    (
        scale::to_x(x - f64::from(ox), scale),
        scale::to_x(y - f64::from(oy), scale),
    )
}

/// what the client calls its window
pub fn geometry_of(root: &WlSurface) -> Option<Area> {
    with_states(root, |states| {
        states
            .cached_state
            .get::<SurfaceCachedState>()
            .current()
            .geometry
    })
}

/// the size a surface was last drawn with (None: nothing shown)
fn drawn_size(states: &smithay::wayland::compositor::SurfaceData) -> Option<(i32, i32)> {
    states.data_map.get::<SurfacePixels>()?.1.get()
}

/// call f with each surface of a tree that shows something: its area and
/// its input region's rectangles
fn each_surface(root: &WlSurface, mut f: impl FnMut(Area, Option<Vec<(bool, Area)>>)) {
    with_surface_tree_upward(
        root,
        (0, 0),
        |_, states, parent: &(i32, i32)| {
            TraversalAction::DoChildren(place_in_tree(states, *parent))
        },
        |_, states, parent| {
            let Some(size) = drawn_size(states) else {
                return;
            };
            let at = place_in_tree(states, *parent);
            let mut attributes = states.cached_state.get::<SurfaceAttributes>();
            let region = attributes.current().input_region.as_ref().map(|r| {
                let add = |kind: &RectangleKind| matches!(kind, RectangleKind::Add);
                r.rects.iter().map(|(k, area)| (add(k), *area)).collect()
            });
            f(Rectangle::new(at.into(), size.into()), region);
        },
        |_, _, _| true,
    );
}

/// the area around two others (clients choose the numbers: no overflow)
pub fn both(a: Area, b: Area) -> Area {
    let end = |r: Area| {
        (
            r.loc.x.saturating_add(r.size.w),
            r.loc.y.saturating_add(r.size.h),
        )
    };
    let (ea, eb) = (end(a), end(b));
    let (x, y) = (a.loc.x.min(b.loc.x), a.loc.y.min(b.loc.y));
    let (w, h) = (
        ea.0.max(eb.0).saturating_sub(x),
        ea.1.max(eb.1).saturating_sub(y),
    );
    Rectangle::new((x, y).into(), (w, h).into())
}

/// a rectangle of an X window in pixels: x, y, width, height
pub type Pixels = (i32, i32, u32, u32);

/// what one surface takes input with: its area, and the rectangles to add
/// (true) or take away, in order; None for all of it
pub type Takes = (Pixels, Option<Vec<(bool, Pixels)>>);

/// where a root surface's window takes input; None if everywhere
pub fn input_of(root: &WlSurface, place: &Place, scale: f64) -> Option<Vec<Takes>> {
    let px = |area: Area| -> Pixels {
        // (all of every pixel that is partly in it)
        let from = |v: i32, o: i32| ((f64::from(v) - f64::from(o)) * scale).floor();
        let to =
            |v: i32, n: i32, o: i32| ((f64::from(v) + f64::from(n) - f64::from(o)) * scale).ceil();
        let keep = |v: f64| v.clamp(-f64::from(MAX_LENGTH), f64::from(MAX_LENGTH)) as i32;
        let shown = place.shown.loc;
        let (x0, y0) = (
            keep(from(area.loc.x, shown.x)),
            keep(from(area.loc.y, shown.y)),
        );
        let x1 = keep(to(area.loc.x, area.size.w, shown.x));
        let y1 = keep(to(area.loc.y, area.size.h, shown.y));
        (x0, y0, (x1 - x0).max(0) as u32, (y1 - y0).max(0) as u32)
    };
    let mut all: Vec<Takes> = Vec::new();
    let mut count = 0;
    each_surface(root, |area, region| {
        count += region.as_ref().map_or(1, |r| r.len() + 1);
        let region = region.map(|r| {
            r.into_iter()
                .take(MAX_RECTANGLES)
                .map(|(add, mut part)| {
                    let at: Point<i32, Logical> = (
                        part.loc.x.saturating_add(area.loc.x),
                        part.loc.y.saturating_add(area.loc.y),
                    )
                        .into();
                    part.loc = at;
                    (add, px(part))
                })
                .collect()
        });
        all.push((px(area), region));
    });
    let everywhere = all.iter().all(|(_, region)| region.is_none());
    (!everywhere && count <= MAX_RECTANGLES).then_some(all)
}

impl State {
    /// the client or the window manager is to draw surface's title bar
    fn set_own_frame(&mut self, surface: &WlSurface, own: Option<bool>) {
        with_states(surface, |states| {
            let frame = states.data_map.get_or_insert(OwnFrame::default);
            frame.0.set(own);
        });
        self.update_look(surface);
    }

    fn decide(&mut self, toplevel: &ToplevelSurface, mode: Mode) {
        toplevel.with_pending_state(|s| s.decoration_mode = Some(mode));
        self.set_own_frame(toplevel.wl_surface(), Some(mode == Mode::ClientSide));
        // before the first commit, the initial configure carries it
        if toplevel.is_initial_configure_sent() {
            toplevel.send_pending_configure();
        }
    }
}

// The window manager has title bars for everyone, so that is the default; a
// client that wants its own (a browser with its tabs in it) may have it.
impl XdgDecorationHandler for State {
    fn new_decoration(&mut self, toplevel: ToplevelSurface) {
        self.decide(&toplevel, Mode::ServerSide);
    }

    fn request_mode(&mut self, toplevel: ToplevelSurface, mode: Mode) {
        self.decide(&toplevel, mode);
    }

    fn unset_mode(&mut self, toplevel: ToplevelSurface) {
        self.decide(&toplevel, Mode::ServerSide);
    }
}

impl KdeDecorationHandler for State {
    fn kde_decoration_state(&self) -> &KdeDecorationState {
        &self.kde_decoration
    }

    fn request_mode(
        &mut self,
        surface: &WlSurface,
        decoration: &OrgKdeKwinServerDecoration,
        mode: WEnum<KdeMode>,
    ) {
        let WEnum::Value(mode) = mode else {
            return;
        };
        decoration.mode(mode);
        // (None: no title bar at all)
        self.set_own_frame(surface, Some(mode != KdeMode::Server));
    }

    fn release(&mut self, _decoration: &OrgKdeKwinServerDecoration, surface: &WlSurface) {
        if smithay::utils::IsAlive::alive(surface) {
            self.set_own_frame(surface, None);
        }
    }
}

delegate_xdg_decoration!(State);
delegate_kde_decoration!(State);

#[cfg(test)]
mod tests {
    use super::*;

    fn area(x: i32, y: i32, w: i32, h: i32) -> Area {
        Rectangle::new((x, y).into(), (w, h).into())
    }

    #[test]
    fn a_surface_without_geometry_is_the_window() {
        for part in [Part::Surface, Part::Window, Part::Shadow] {
            let place = Place::new((64, 48).into(), area(-5, -5, 90, 90), None, part);
            assert_eq!(place.shown, area(0, 0, 64, 48));
            assert_eq!(place.window, place.shown);
            assert_eq!(place.margins((64, 48), 1.0), [0; 4]);
        }
    }

    #[test]
    fn the_shadow_is_shown_or_cut_off() {
        let (tree, geometry) = (area(0, 0, 124, 120), area(10, 12, 100, 80));
        let place = |part| Place::new((124, 120).into(), tree, Some(geometry), part);
        let with = place(Part::Shadow);
        assert_eq!(with.shown, tree);
        assert_eq!(with.extra(), (24, 40));
        assert_eq!(with.margins((124, 120), 1.0), [10, 14, 12, 28]);
        assert_eq!(with.margins((186, 180), 1.5), [15, 21, 18, 42]);
        let without = place(Part::Window);
        assert_eq!(without.shown, geometry);
        assert_eq!(without.extra(), (0, 0));
        assert_eq!(without.margins((100, 80), 1.0), [0; 4]);
    }

    #[test]
    fn a_title_bar_beside_the_root_surface_belongs_to_it() {
        // as libdecor does it: the title bar is a subsurface above
        let (tree, geometry) = (area(0, -24, 64, 72), area(0, -24, 64, 72));
        let place = Place::new((64, 48).into(), tree, Some(geometry), Part::Window);
        assert_eq!(place.shown, geometry);
    }

    #[test]
    fn nonsense_from_a_client() {
        let root: Size<i32, Logical> = (64, 48).into();
        let tree = area(0, 0, 64, 48);
        for geometry in [
            area(0, 0, 0, 0),
            area(500, 500, 10, 10),
            area(i32::MAX, i32::MAX, 1, 1),
            area(i32::MIN, 0, 1, 1),
        ] {
            let place = Place::new(root, tree, Some(geometry), Part::Shadow);
            assert_eq!(place.shown, tree, "{geometry:?}");
        }
        // no shadow is that wide
        let tree = area(0, 0, 10_000, 10_000);
        let place = Place::new(
            tree.size,
            tree,
            Some(area(5000, 5000, 10, 10)),
            Part::Shadow,
        );
        assert_eq!(
            place.shown.size,
            (10 + 2 * MAX_SHADOW, 10 + 2 * MAX_SHADOW).into()
        );
    }
}
