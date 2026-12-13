//! Ported from SafNet: ~/safnet/src/outline.rs (copied; `shrunk` and `holds`
//! made public for `layout`). SafNet's bar/bead `layout` is kept as-is.
//!
//! Where the glass address bar and tab beads sit inside the drop's outline.
//!
//! Surface pixels, origin top-left, y down; the outline is centred on the surface.

pub const BAR_H: f64 = 36.0;
pub const BAR_MAX_W: f64 = 520.0;
pub const BAR_MIN_W: f64 = 160.0;
pub const BEAD_R: f64 = 11.0;
pub const BEAD_GAP: f64 = 8.0;
pub const MARGIN: f64 = 14.0;
/// Beads may overlap down to this share of their pitch before the row scrolls.
pub const MAX_PACK: f64 = 0.55;

/// Superellipse `|x/a|^n + |y/b|^n = 1`, centred on the surface.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Outline {
    pub a: f64,
    pub b: f64,
    pub n: f64,
}

impl Outline {
    /// The circle of radius `min(w, h) / 2`.
    pub fn inscribed(w: f64, h: f64) -> Outline {
        let r = w.min(h) / 2.0;
        Outline { a: r, b: r, n: 2.0 }
    }

    /// Half the chord at `dy` from the centre; 0 outside.
    pub fn half_width_at(&self, dy: f64) -> f64 {
        let t = (dy / self.b).abs();
        if !(self.a > 0.0 && t < 1.0) {
            return 0.0;
        }
        self.a * (1.0 - t.powf(self.n)).powf(1.0 / self.n)
    }

    /// Same shape, `by` px smaller on each axis (never negative).
    pub fn shrunk(&self, by: f64) -> Outline {
        Outline {
            a: (self.a - by).max(0.0),
            b: (self.b - by).max(0.0),
            n: self.n,
        }
    }

    /// Whether a circle at offset (`dx`, `dy`) from the centre lies inside,
    /// checked at 64 points round its rim (the outline is convex for n >= 1).
    pub fn holds(&self, dx: f64, dy: f64, r: f64) -> bool {
        self.a > 0.0
            && self.b > 0.0
            && (0..64).all(|i| {
                let t = f64::from(i) * std::f64::consts::TAU / 64.0;
                let x = (dx + r * t.cos()) / self.a;
                let y = (dy + r * t.sin()) / self.b;
                x.abs().powf(self.n) + y.abs().powf(self.n) <= 1.0
            })
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

/// `x`, `y` is the centre.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Circle {
    pub x: f64,
    pub y: f64,
    pub r: f64,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Layout {
    pub bar: Rect,
    pub beads: Vec<Circle>,
    pub plus: Circle,
    pub progress: Option<Circle>,
    pub bead_scroll_max: f64,
}

/// Half the side of the biggest centred square inside `o`: its corner
/// `(h, h)` lies on the outline, `2·(h/m)^n = 1` with `m = min(a, b)`.
pub fn inscribed_square_half(o: &Outline) -> f64 {
    o.a.min(o.b) * 2f64.powf(-1.0 / o.n)
}

/// How far down the bar and beads move at `tuck` (0 = home, 1 = away).
pub fn tuck_drop(tuck: f64) -> f64 {
    tuck.clamp(0.0, 1.0) * (BAR_H + 3.0 * BEAD_R + MARGIN)
}

#[allow(clippy::too_many_arguments)]
pub fn layout(
    o: &Outline,
    w: f64,
    h: f64,
    tabs: usize,
    beads_shown: bool,
    downloading: bool,
    tuck: f64,
    bead_scroll: f64,
) -> Layout {
    let fin = |v: f64| if v.is_finite() { v } else { 0.0 };
    let (w, h) = (fin(w).max(0.0), fin(h).max(0.0));
    let (cx, cy) = (w / 2.0, h / 2.0);
    let o = Outline {
        a: fin(o.a).max(0.0),
        b: fin(o.b).max(0.0),
        n: if o.n.is_finite() && o.n >= 1.0 {
            o.n
        } else {
            2.0
        },
    };
    // Things must sit MARGIN inside; the extra half pixel absorbs sampling.
    let inner = o.shrunk(MARGIN);
    let safe = o.shrunk(MARGIN + 0.5);
    // Candidate y values from the bottom of the outline up to the centre line.
    let steps = safe.b.ceil().min(4096.0);
    let step = if steps > 0.0 { safe.b / steps } else { 0.0 };
    let upward = |from: f64| (0..=steps as usize).map(move |i| from - i as f64 * step);
    let lower_half = upward(cy + safe.b).take_while(move |&y| y >= cy);

    // Bead row: lowest y where the shortest row we insist on fits.
    let pitch = 2.0 * BEAD_R + BEAD_GAP;
    let count = tabs + 1 + usize::from(downloading);
    let span_of = |k: usize| k.saturating_sub(1) as f64 * pitch;
    let need = span_of(count).min(span_of(5)) / 2.0;
    let row_y = lower_half
        .clone()
        .find(|&y| safe.holds(-need, y - cy, BEAD_R) && safe.holds(need, y - cy, BEAD_R))
        .unwrap_or(cy);
    let room = (2.0 * (safe.half_width_at(row_y - cy) - BEAD_R)).max(0.0);
    let packed = if count > 1 {
        (room / (count - 1) as f64).clamp(MAX_PACK * pitch, pitch)
    } else {
        pitch
    };
    let total = span_of(count) / pitch * packed;
    let bead_scroll_max = (total - room).max(0.0);
    let scroll = fin(bead_scroll).clamp(0.0, bead_scroll_max);
    let left = cx - total.min(room) / 2.0 - scroll;
    let bead = |i: usize| {
        let x = left + i as f64 * packed;
        // Follow the curve: raise beads near the chord's ends until they fit.
        let y = if (x - cx).abs() <= inner.half_width_at(row_y - cy) {
            upward(row_y)
                .take_while(|&y| y >= cy - safe.b)
                .find(|&y| safe.holds(x - cx, y - cy, BEAD_R))
                .unwrap_or(row_y)
        } else {
            row_y
        };
        Circle { x, y, r: BEAD_R }
    };

    // Bar: above the bead row, moved up until BAR_MIN_W fits, else on the
    // centre line. With beads hidden it keeps that width and drops to the
    // lowest y where a bar that wide still fits.
    let bar_w = |bottom: f64| {
        [bottom - BAR_H, bottom]
            .iter()
            .map(|&y| {
                let dy = y - cy;
                (2.0 * safe.half_width_at(dy)).min(2.0 * (o.half_width_at(dy) - MARGIN))
            })
            .fold(BAR_MAX_W, f64::min)
            .max(0.0)
    };
    let shown_bottom = upward(row_y - (2.0 * BEAD_R + 10.0))
        .take_while(|&b| b - BAR_H >= cy)
        .find(|&b| bar_w(b) >= BAR_MIN_W)
        .unwrap_or(cy + BAR_H / 2.0);
    let bw = bar_w(shown_bottom);
    let bottom = if beads_shown {
        shown_bottom
    } else {
        upward(cy + safe.b)
            .take_while(|&b| b > shown_bottom)
            .find(|&b| bar_w(b) >= bw)
            .unwrap_or(shown_bottom)
    };

    let drop = tuck_drop(fin(tuck));
    let down = |c: Circle| Circle { y: c.y + drop, ..c };
    Layout {
        bar: Rect {
            x: cx - bw / 2.0,
            y: bottom - BAR_H + drop,
            w: bw,
            h: BAR_H,
        },
        beads: if beads_shown {
            (0..tabs).map(|i| down(bead(i))).collect()
        } else {
            Vec::new()
        },
        plus: down(bead(tabs)),
        progress: downloading.then(|| down(bead(tabs + 1))),
        bead_scroll_max,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inscribed_square_half_fits() {
        let o = |n| Outline {
            a: 100.0,
            b: 100.0,
            n,
        };
        assert!((inscribed_square_half(&o(2.0)) - 70.71).abs() < 0.01);
        assert!((inscribed_square_half(&o(4.0)) - 84.09).abs() < 0.01);
        let wide = Outline {
            a: 300.0,
            b: 100.0,
            n: 2.0,
        };
        assert!((inscribed_square_half(&wide) - 70.71).abs() < 0.01);
    }

    /// True when the circle (or point, r = 0) lies inside the outline shrunk by
    /// MARGIN. Uses the superellipse equation directly.
    fn inside(o: &Outline, x: f64, y: f64, r: f64, w: f64, h: f64) -> bool {
        let (a, b) = (o.a - MARGIN, o.b - MARGIN);
        let k = if r > 0.0 { 16 } else { 1 };
        (0..k).all(|i| {
            let t = i as f64 * std::f64::consts::TAU / k as f64;
            let px = x + r * t.cos() - w / 2.0;
            let py = y + r * t.sin() - h / 2.0;
            (px / a).abs().powf(o.n) + (py / b).abs().powf(o.n) <= 1.0
        })
    }

    fn bar_inside(o: &Outline, l: &Layout, w: f64, h: f64) -> bool {
        let b = l.bar;
        [
            (b.x, b.y),
            (b.x + b.w, b.y),
            (b.x, b.y + b.h),
            (b.x + b.w, b.y + b.h),
        ]
        .iter()
        .all(|&(x, y)| inside(o, x, y, 0.0, w, h))
    }

    fn all_inside(o: &Outline, l: &Layout, w: f64, h: f64) {
        assert!(bar_inside(o, l, w, h), "bar outside: {:?}", l.bar);
        for c in l.beads.iter().chain([&l.plus]) {
            assert!(inside(o, c.x, c.y, c.r, w, h), "bead outside: {c:?}");
        }
    }

    const OVAL: Outline = Outline {
        a: 600.0,
        b: 400.0,
        n: 2.0,
    };

    #[test]
    fn bar_and_beads_inside_an_oval() {
        let l = layout(&OVAL, 1200.0, 800.0, 5, true, false, 0.0, 0.0);
        all_inside(&OVAL, &l, 1200.0, 800.0);
        assert!(l.bar.w <= BAR_MAX_W);
        assert_eq!(l.beads.len(), 5);
        for c in &l.beads {
            assert!(l.bar.y + l.bar.h <= c.y - c.r, "bar not above {c:?}");
        }
        assert!(l.plus.x > l.beads[4].x);
    }

    #[test]
    fn near_circle_drop_still_fits() {
        let o = Outline::inscribed(1200.0, 800.0);
        assert_eq!((o.a, o.b, o.n), (400.0, 400.0, 2.0));
        let l = layout(&o, 1200.0, 800.0, 5, true, true, 0.0, 0.0);
        all_inside(&o, &l, 1200.0, 800.0);
        assert!(l.bar.w >= BAR_MIN_W);
        let p = l.progress.expect("progress bead");
        assert!(p.x > l.plus.x);
        assert!(inside(&o, p.x, p.y, p.r, 1200.0, 800.0));
    }

    #[test]
    fn puddle_lets_the_bar_sit_lower() {
        let puddle = Outline { n: 8.0, ..OVAL };
        let oval = layout(&OVAL, 1200.0, 800.0, 5, true, false, 0.0, 0.0);
        let flat = layout(&puddle, 1200.0, 800.0, 5, true, false, 0.0, 0.0);
        assert!(flat.bar.y > oval.bar.y, "{} vs {}", flat.bar.y, oval.bar.y);
        all_inside(&puddle, &flat, 1200.0, 800.0);
    }

    #[test]
    fn hidden_beads_lower_the_bar() {
        for o in [OVAL, Outline::inscribed(1200.0, 800.0)] {
            let shown = layout(&o, 1200.0, 800.0, 5, true, false, 0.0, 0.0);
            let hidden = layout(&o, 1200.0, 800.0, 5, false, false, 0.0, 0.0);
            assert!(hidden.beads.is_empty());
            // Lower where there is room; on the circle the shown bar's width
            // is already set by its bottom chord, so it can only stay put.
            if o == OVAL {
                assert!(
                    hidden.bar.y > shown.bar.y,
                    "{} vs {}",
                    hidden.bar.y,
                    shown.bar.y
                );
            } else {
                assert!(hidden.bar.y >= shown.bar.y, "{o:?}");
            }
            assert!(
                hidden.bar.w >= shown.bar.w,
                "{o:?}: {hidden:?} vs {shown:?}"
            );
            assert!(bar_inside(&o, &hidden, 1200.0, 800.0), "{o:?}");
        }
    }

    #[test]
    fn forty_tabs_pack_then_scroll() {
        let l = layout(&OVAL, 1200.0, 800.0, 40, true, false, 0.0, 0.0);
        assert_eq!(l.beads.len(), 40);
        assert!(l.bead_scroll_max > 0.0);
        let s = Outline {
            a: OVAL.a - MARGIN,
            b: OVAL.b - MARGIN,
            ..OVAL
        };
        let mut drawn = 0;
        for c in l.beads.iter().chain([&l.plus]) {
            if (c.x - 600.0).abs() <= s.half_width_at(c.y - 400.0) {
                drawn += 1;
                assert!(inside(&OVAL, c.x, c.y, c.r, 1200.0, 800.0), "{c:?}");
            }
        }
        assert!(drawn >= 5, "only {drawn} drawn");
        // Packed: neighbours closer than the full pitch, never under MAX_PACK.
        let pitch = l.beads[1].x - l.beads[0].x;
        assert!(pitch < 2.0 * BEAD_R + BEAD_GAP);
        assert!(pitch >= MAX_PACK * (2.0 * BEAD_R + BEAD_GAP) - 1e-9);
        // Scrolling moves the row left.
        let s2 = layout(&OVAL, 1200.0, 800.0, 40, true, false, 0.0, 50.0);
        assert!((l.beads[0].x - s2.beads[0].x - 50.0).abs() < 1e-9);
    }

    #[test]
    fn tiny_window_never_negative() {
        let o = Outline::inscribed(200.0, 120.0);
        let l = layout(&o, 200.0, 120.0, 3, true, true, 0.0, 0.0);
        assert!(l.bar.w >= 0.0);
        assert_eq!(l.bar.h, BAR_H);
        let nums = [
            l.bar.x,
            l.bar.y,
            l.bar.w,
            l.plus.x,
            l.plus.y,
            l.bead_scroll_max,
        ];
        assert!(nums.iter().all(|v| v.is_finite()), "{l:?}");
        assert!(l.beads.iter().all(|c| c.x.is_finite() && c.y.is_finite()));
    }

    #[test]
    fn degenerate_inputs_stay_finite() {
        let bad = [
            (
                Outline {
                    a: 0.0,
                    b: 0.0,
                    n: 2.0,
                },
                0.0,
                0.0,
            ),
            (Outline::inscribed(-5.0, 10.0), -5.0, 10.0),
            (
                Outline {
                    a: f64::NAN,
                    b: 1.0,
                    n: f64::NAN,
                },
                f64::NAN,
                100.0,
            ),
        ];
        for (o, w, h) in bad {
            let l = layout(&o, w, h, 2, true, true, f64::NAN, f64::NAN);
            let p = l.progress.unwrap();
            let nums = [l.bar.x, l.bar.y, l.bar.w, l.plus.x, l.plus.y, p.x, p.y];
            assert!(nums.iter().all(|v| v.is_finite()), "{l:?}");
            assert!(l.bar.w >= 0.0 && l.bead_scroll_max >= 0.0);
        }
    }

    #[test]
    fn tuck_moves_down() {
        let shown = layout(&OVAL, 1200.0, 800.0, 5, true, false, 0.0, 0.0);
        let tucked = layout(&OVAL, 1200.0, 800.0, 5, true, false, 1.0, 0.0);
        let d = BAR_H + 3.0 * BEAD_R + MARGIN;
        assert!((tucked.bar.y - shown.bar.y - d).abs() < 1e-9);
        assert!((tucked.plus.y - shown.plus.y - d).abs() < 1e-9);
    }
}
