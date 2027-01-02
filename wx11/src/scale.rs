// SPDX-License-Identifier: MIT
//
// Scaling (wp_fractional_scale_v1, wp_viewporter, wl_output.scale). Wayland
// clients, and everything Smithay is told, use scaled units ("logical"); X
// windows, positions and events are in pixels. This has the conversions
// between the two, and draws buffers that do not have the window's pixels.
//
// The scale is --scale, or else Xft.dpi / 96 in steps of a quarter: what the
// desktop tells X clients.

use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Buffer, Logical, Point, Size, Transform};
use smithay::wayland::compositor::{
    with_states, with_surface_tree_downward, SurfaceAttributes, SurfaceData, TraversalAction,
};
use smithay::wayland::fractional_scale::{with_fractional_scale, FractionalScaleHandler};
use smithay::wayland::viewporter::{ensure_viewport_valid, ViewportCachedState};
use smithay::{delegate_fractional_scale, delegate_viewporter};

use crate::{blend, Image, State};

pub const MIN: f64 = 0.5;
pub const MAX: f64 = 8.0;

/// the scale that an Xft.dpi stands for
pub fn from_dpi(dpi: f64) -> f64 {
    if !dpi.is_finite() {
        return 1.0;
    }
    ((dpi / 96.0 * 4.0).round() / 4.0).clamp(1.0, MAX)
}

/// --scale: the protocol counts in steps of 1/120
pub fn parse(arg: &str) -> Option<f64> {
    let scale = arg.parse::<f64>().ok()?;
    (MIN..=MAX)
        .contains(&scale)
        .then(|| (scale * 120.0).round() / 120.0)
}

/// a length or position in pixels
pub fn to_x(v: f64, scale: f64) -> i32 {
    (v * scale).round() as i32
}

/// the size for a client to fill a window of so many pixels: rounded up, so
/// that its picture covers the window
pub fn to_logical_size((w, h): (u32, u32), scale: f64) -> (i32, i32) {
    let up = |v: u32| ((f64::from(v) / scale - 1e-6).ceil() as i32).max(1);
    (up(w), up(h))
}

/// a size in the clients' units, in pixels
pub fn in_pixels((w, h): (i32, i32), scale: f64) -> (i64, i64) {
    let px = |v: i32| ((f64::from(v) * scale).round() as i64).max(1);
    (px(w), px(h))
}

/// how a surface shows its buffer
#[derive(Clone, Copy)]
pub struct View {
    /// the surface's size, in its own units
    pub size: (i32, i32),
    /// the part of the buffer shown: where the surface's 0,0 is in it, and
    /// how far one unit to the right and one down go
    origin: (f64, f64),
    right: (f64, f64),
    down: (f64, f64),
    /// the corners of that part: nothing next to it may show
    part: ((f64, f64), (f64, f64)),
    /// all of it, and upright
    plain: bool,
}

impl View {
    /// for a buffer of w x h; None if the client's viewport is not in it (a
    /// protocol error, then sent)
    pub fn new(states: &SurfaceData, (w, h): (u32, u32)) -> Option<View> {
        let (scale, transform) = {
            let mut attrs = states.cached_state.get::<SurfaceAttributes>();
            let a = attrs.current();
            (a.buffer_scale.max(1), Transform::from(a.buffer_transform))
        };
        let pixels: Size<i32, Buffer> = (w as i32, h as i32).into();
        if !ensure_viewport_valid(states, pixels.to_logical(scale, transform)) {
            return None;
        }
        let viewport = *states.cached_state.get::<ViewportCachedState>().current();
        Some(View::of(pixels, scale, transform, viewport))
    }

    fn of(
        pixels: Size<i32, Buffer>,
        scale: i32,
        transform: Transform,
        viewport: ViewportCachedState,
    ) -> View {
        // Smithay turns clockwise for these two, the protocol the other way
        let transform = match transform {
            Transform::_90 => Transform::_270,
            Transform::_270 => Transform::_90,
            t => t,
        };
        let exact: Size<f64, Logical> = pixels.to_f64().to_logical(f64::from(scale), transform);
        let (at, part) = viewport
            .src
            .map_or(((0.0, 0.0).into(), exact), |r| (r.loc, r.size));
        let size = viewport
            .size()
            .unwrap_or_else(|| pixels.to_logical(scale, transform));
        let size = (size.w.max(1), size.h.max(1));
        let place = |x: f64, y: f64| {
            let p: Point<f64, Logical> = (x, y).into();
            let b = p.to_buffer(f64::from(scale), transform, &exact);
            (b.x, b.y)
        };
        let origin = place(at.x, at.y);
        let far = place(at.x + part.w, at.y + part.h);
        let step = |p: (f64, f64)| (p.0 - origin.0, p.1 - origin.1);
        View {
            size,
            origin,
            right: step(place(at.x + part.w / f64::from(size.0), at.y)),
            down: step(place(at.x, at.y + part.h / f64::from(size.1))),
            part: (
                (origin.0.min(far.0), origin.1.min(far.1)),
                (origin.0.max(far.0), origin.1.max(far.1)),
            ),
            plain: transform == Transform::Normal && part == exact,
        }
    }

    /// its size in pixels
    pub fn pixels(&self, scale: f64) -> (i64, i64) {
        in_pixels(self.size, scale)
    }

    /// are the buffer's w x h pixels those on the screen?
    pub fn is_exact(&self, (w, h): (u32, u32), scale: f64) -> bool {
        self.plain && self.pixels(scale) == (w.into(), h.into())
    }
}

/// draw a surface's buffer with its top left at x, y (pixels) of dst
pub fn draw(
    dst: &mut [u8],
    (dw, dh): (u32, u32),
    image: &Image,
    view: &View,
    (x, y): (i32, i32),
    scale: f64,
) {
    let (sw, sh, src, alpha) = (image.0, image.1, &image.2, image.3);
    if view.is_exact((sw, sh), scale) {
        return blend(dst, dw, dh, src, sw, sh, x, y, alpha);
    }
    let (w, h) = view.pixels(scale);
    let (x, y) = (i64::from(x), i64::from(y));
    let (x0, x1) = (x.max(0), (x + w).min(dw.into()));
    let (y0, y1) = (y.max(0), (y + h).min(dh.into()));
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    // where the middle of each column and row is in the buffer, in 1/256
    // pixels; from the middle of the buffer's first pixel
    const ONE: f64 = 256.0;
    let units = (
        f64::from(view.size.0) / w as f64,
        f64::from(view.size.1) / h as f64,
    );
    let columns: Vec<(i64, i64)> = (x0..x1)
        .map(|i| {
            let u = ((i - x) as f64 + 0.5) * units.0;
            (
                ((view.origin.0 + u * view.right.0 - 0.5) * ONE) as i64,
                ((view.origin.1 + u * view.right.1 - 0.5) * ONE) as i64,
            )
        })
        .collect();
    let (mx, my) = (i64::from(sw) - 1, i64::from(sh) - 1);
    // the middles of the first and last pixels that show
    let range = |from: f64, to: f64, last: i64| {
        let low = ((from.floor() * ONE) as i64).clamp(0, last * 256);
        let high = (((to.ceil() - 1.0) * ONE) as i64).clamp(low, last * 256);
        (low, high)
    };
    let (left, right) = range(view.part.0 .0, view.part.1 .0, mx);
    let (top, bottom) = range(view.part.0 .1, view.part.1 .1, my);
    let src = src.as_chunks::<4>().0;
    let pixel = |px: i64, py: i64| spread(src[(py * i64::from(sw) + px) as usize]);
    let draw_row = |row: i64, line: &mut [u8]| {
        let v = ((row - y) as f64 + 0.5) * units.1;
        let (rx, ry) = (
            (v * view.down.0 * ONE) as i64,
            (v * view.down.1 * ONE) as i64,
        );
        let line = &mut line[x0 as usize * 4..x1 as usize * 4];
        for (dp, (cx, cy)) in line.as_chunks_mut::<4>().0.iter_mut().zip(&columns) {
            let bx = cx.saturating_add(rx).clamp(left, right);
            let by = cy.saturating_add(ry).clamp(top, bottom);
            let (ix, iy) = (bx >> 8, by >> 8);
            let (fx, fy) = ((bx & 255) as u64, (by & 255) as u64);
            let (nx, ny) = ((ix + 1).min(mx), (iy + 1).min(my));
            let above = mix(pixel(ix, iy), pixel(nx, iy), fx);
            let below = mix(pixel(ix, ny), pixel(nx, ny), fx);
            let mut p = gather(mix(above, below, fy));
            if !alpha {
                p[3] = 0xff;
            }
            if p[3] != 0xff {
                let under = 255 - u32::from(p[3]);
                for n in 0..4 {
                    p[n] = (u32::from(p[n]) + u32::from(dp[n]) * under / 255).min(255) as u8;
                }
            }
            *dp = p;
        }
    };
    let stride = dw as usize * 4;
    let rows = &mut dst[y0 as usize * stride..y1 as usize * stride];
    // large pictures in parts, at the same time
    let threads = match ((x1 - x0) * (y1 - y0)) >> 18 {
        0 => 1,
        n => std::thread::available_parallelism()
            .map_or(1, |p| p.get())
            .min(8)
            .min(n as usize + 1),
    };
    let part = ((y1 - y0) as usize).div_ceil(threads);
    let draw_part = |first: i64, rows: &mut [u8]| {
        for (row, line) in (first..).zip(rows.chunks_exact_mut(stride)) {
            draw_row(row, line);
        }
    };
    if threads == 1 {
        return draw_part(y0, rows);
    }
    std::thread::scope(|scope| {
        for (n, rows) in rows.chunks_mut(part * stride).enumerate() {
            let draw_part = &draw_part;
            scope.spawn(move || draw_part(y0 + (n * part) as i64, rows));
        }
    });
}

/// the four channels of a pixel with room between them, to count with all
/// at once
fn spread(p: [u8; 4]) -> u64 {
    let p = u64::from(u32::from_le_bytes(p));
    let p = (p | p << 16) & 0x0000_ffff_0000_ffff;
    (p | p << 8) & 0x00ff_00ff_00ff_00ff
}

fn gather(p: u64) -> [u8; 4] {
    let p = (p | p >> 8) & 0x0000_ffff_0000_ffff;
    ((p | p >> 16) as u32).to_le_bytes()
}

/// between a (0) and b (256)
fn mix(a: u64, b: u64, at: u64) -> u64 {
    ((a * (256 - at) + b * at + 0x0080_0080_0080_0080) >> 8) & 0x00ff_00ff_00ff_00ff
}

impl FractionalScaleHandler for State {
    fn new_fractional_scale(&mut self, surface: WlSurface) {
        let scale = self.scale;
        with_states(&surface, |states| {
            with_fractional_scale(states, |f| f.set_preferred_scale(scale))
        });
    }
}

delegate_fractional_scale!(State);
delegate_viewporter!(State);

impl State {
    /// the desktop's scale changed: tell every client, and ask for windows
    /// of the same size in pixels
    pub fn set_scale(&mut self, scale: f64) {
        if scale == self.scale {
            return;
        }
        self.scale = scale;
        self.output.change_current_state(
            None,
            None,
            Some(smithay::output::Scale::Fractional(scale)),
            None,
        );
        let roots = self
            .toplevels
            .values()
            .map(|t| t.surface.wl_surface())
            .chain(self.popups.values().map(|p| p.surface.wl_surface()));
        for root in roots {
            with_surface_tree_downward(
                root,
                (),
                |_, _, _| TraversalAction::DoChildren(()),
                |_, states, _| with_fractional_scale(states, |f| f.set_preferred_scale(scale)),
                |_, _, _| true,
            );
        }
        for t in self.toplevels.values() {
            if t.window.is_some() {
                let size = t.asked_size(t.x_size, scale);
                t.surface.with_pending_state(|s| s.size = Some(size.into()));
                t.surface.send_pending_configure();
            }
        }
        self.last_motion = None;
        self.show_cursor();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scale_of_a_dpi() {
        for (dpi, scale) in [
            (96.0, 1.0),
            (72.0, 1.0),
            (100.0, 1.0),
            (120.0, 1.25),
            (144.0, 1.5),
            (192.0, 2.0),
            (1e9, MAX),
            (f64::NAN, 1.0),
        ] {
            assert_eq!(from_dpi(dpi), scale, "{dpi}");
        }
    }

    /// a client that fills the window always covers it, with less than
    /// one unit too many
    #[test]
    fn window_is_covered() {
        for scale in [0.5, 1.0, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0] {
            for w in 1..3000u32 {
                let (l, _) = to_logical_size((w, w), scale);
                let px = to_x(l.into(), scale);
                assert!(px >= w as i32, "{w} at {scale}: {px}");
                assert!(f64::from(px) < f64::from(w) + scale.max(1.0) + 0.5);
            }
        }
    }

    /// a 2x1 buffer (red, blue) shown in different ways at scale 1
    fn shown(
        scale: i32,
        transform: Transform,
        viewport: ViewportCachedState,
        size: (u32, u32),
    ) -> Vec<char> {
        let image = (2, 1, vec![0, 0, 255, 0, 255, 0, 0, 0], false);
        let view = View::of((2, 1).into(), scale, transform, viewport);
        assert_eq!(view.pixels(1.0), (size.0.into(), size.1.into()));
        let mut out = vec![0; (size.0 * size.1 * 4) as usize];
        draw(&mut out, size, &image, &view, (0, 0), 1.0);
        let name = |p: &[u8; 4]| match p {
            [0, 0, 255, 255] => 'r',
            [255, 0, 0, 255] => 'b',
            _ => '?',
        };
        out.as_chunks::<4>().0.iter().map(name).collect()
    }

    #[test]
    fn buffers_are_drawn_the_right_way_round() {
        let all = ViewportCachedState::default();
        assert_eq!(shown(1, Transform::Normal, all, (2, 1)), ['r', 'b']);
        assert_eq!(shown(1, Transform::_180, all, (2, 1)), ['b', 'r']);
        assert_eq!(shown(1, Transform::Flipped, all, (2, 1)), ['b', 'r']);
        // wl_output.transform: what is drawn was turned counter-clockwise
        let turned = [
            shown(1, Transform::_90, all, (1, 2)),
            shown(1, Transform::_270, all, (1, 2)),
        ];
        assert_eq!(turned, [['r', 'b'], ['b', 'r']]);
    }

    #[test]
    fn viewport_crops_and_stretches() {
        let half = |x: f64| ViewportCachedState {
            src: Some(smithay::utils::Rectangle::new(
                (x, 0.0).into(),
                (1.0, 1.0).into(),
            )),
            dst: Some((3, 2).into()),
        };
        let left = shown(1, Transform::Normal, half(0.0), (3, 2));
        assert_eq!(left, ['r'; 6]);
        let right = shown(1, Transform::Normal, half(1.0), (3, 2));
        assert_eq!(right, ['b'; 6]);
        let wide = ViewportCachedState {
            src: None,
            dst: Some((8, 1).into()),
        };
        let wide = shown(1, Transform::Normal, wide, (8, 1));
        assert_eq!((wide[0], wide[1], wide[6], wide[7]), ('r', 'r', 'b', 'b'));
    }

    /// anything anywhere: no read or write outside the buffers
    #[test]
    fn drawing_stays_inside() {
        let image = (3, 2, vec![0x80; 24], true);
        for scale in [0.5, 1.0, 1.5, 8.0] {
            for dst in [(1, 1), (7, 3), (i32::MAX, i32::MAX)] {
                let viewport = ViewportCachedState {
                    src: None,
                    dst: Some(dst.into()),
                };
                let view = View::of((3, 2).into(), 1, Transform::_90, viewport);
                for at in [-5, 0, 4, i32::MIN, i32::MAX] {
                    let mut out = vec![0; 5 * 5 * 4];
                    draw(&mut out, (5, 5), &image, &view, (at, at), scale);
                }
            }
        }
    }

    /// the parts that threads draw fit together: a picture that gets
    /// redder to the right and greener downwards, twice as large
    #[test]
    fn large_pictures_have_no_seams() {
        let (w, h) = (1000u32, 700u32);
        let pixels = (0..w * h).flat_map(|i| {
            let (x, y) = (i % w, i / w);
            [(x % 7) as u8, (y * 255 / h) as u8, (x * 255 / w) as u8, 0]
        });
        let image = (w, h, pixels.collect(), false);
        let view = View::of(
            (w as i32, h as i32).into(),
            1,
            Transform::Normal,
            ViewportCachedState::default(),
        );
        let mut out = vec![0; (w * 2 * h * 2 * 4) as usize];
        draw(&mut out, (w * 2, h * 2), &image, &view, (0, 0), 2.0);
        for (i, p) in out.as_chunks::<4>().0.iter().enumerate() {
            let (x, y) = (i as u32 % (w * 2), i as u32 / (w * 2));
            let near = |got: u8, want: u32| (i64::from(got) - i64::from(want)).abs() <= 1;
            assert!(near(p[1], y / 2 * 255 / h), "{x},{y}: {p:?}");
            assert!(near(p[2], x / 2 * 255 / w), "{x},{y}: {p:?}");
            assert_eq!(p[3], 0xff);
        }
    }
}
