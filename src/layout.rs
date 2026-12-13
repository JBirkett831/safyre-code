//! Where the project drop's bar, panes, terminal and beads, and the start
//! drop's title, search, beads and buttons sit inside the drop's outline.
//!
//! Pure geometry, tested without GTK. Surface px, origin top-left, y down; the
//! outline is centred on the surface (as in SafNet's `outline`). Everything a
//! layout returns lies inside the outline shrunk by `MARGIN` on each axis.

use std::ops::Range;

use crate::outline::{BAR_H, BEAD_GAP, BEAD_R, MARGIN, MAX_PACK};
pub use crate::outline::{Circle, Outline, Rect};

/// Space between panes, and between stacked items.
pub const GAP: f64 = 8.0;
pub const BAR_MAX_W: f64 = 720.0;
pub const BAR_MIN_W: f64 = 240.0;
/// Room at the bar's left for ● name, ▶ Run and ⟳ Preview; tab beads go right of it.
pub const BAR_CONTROLS_W: f64 = 200.0;
/// Room after the last tab bead, at the bar's right end.
pub const BAR_PAD: f64 = 10.0;
pub const MIN_CODE_W: f64 = 200.0;
pub const MIN_FILES_W: f64 = 140.0;
pub const MIN_AI_W: f64 = 200.0;
pub const MIN_MID_H: f64 = 120.0;
pub const MIN_TERM_H: f64 = 80.0;
pub const MIN_TERM_W: f64 = 240.0;
/// The terminal is at least this much narrower than the middle row, each side.
pub const TERM_INSET: f64 = 24.0;
pub const AI_BEAD_R: f64 = 14.0;

pub const TITLE_H: f64 = 44.0;
pub const TITLE_W: f64 = 360.0;
pub const TITLE_MIN_W: f64 = 200.0;
pub const SEARCH_H: f64 = 36.0;
pub const SEARCH_W: f64 = 420.0;
pub const BUTTONS_H: f64 = 40.0;
pub const BUTTONS_W: f64 = 420.0;
pub const BUTTONS_MIN_W: f64 = 300.0;
pub const START_BEAD_R: f64 = 26.0;
/// Height of a project bead's name under it.
pub const LABEL_H: f64 = 20.0;
/// Each project bead's cell across (bead plus room for its name).
pub const START_PITCH: f64 = 2.0 * START_BEAD_R + 28.0;

/// The bar's share of the drop's widest line it aims for (lower bar, wider
/// middle row); the terminal's.
const BAR_WANT: f64 = 0.7;
const TERM_WANT: f64 = 0.6;

/// The AI panel: none (no tool here), shown, hidden (Super+L), or minimized to a bead.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AiState {
    None,
    Shown,
    Hidden,
    Minimized,
}

/// What the project drop wants to show. Pane sizes are the user's (dragged)
/// sizes; the layout clamps them for its output and never changes them here.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct ProjectInput {
    pub w: f64,
    pub h: f64,
    pub outline: Outline,
    pub files_w: f64,
    pub ai_w: f64,
    pub term_h: f64,
    pub files: bool,
    pub ai: AiState,
    pub term: bool,
    /// Open files (tab beads) and the selected one.
    pub tabs: usize,
    pub selected: Option<usize>,
}

#[derive(Clone, PartialEq, Debug)]
pub struct ProjectLayout {
    pub bar: Rect,
    /// One per tab, centred on the bar's line. Only `tabs_shown` are drawn.
    pub tab_beads: Vec<Circle>,
    /// The tabs whose beads lie wholly in `tab_area` (draw only these).
    pub tabs_shown: Range<usize>,
    /// The part of the bar that holds tab beads.
    pub tab_area: Rect,
    /// More tabs than fit even packed: the row is scrolled so the selected
    /// bead (or the first) is in `tabs_shown`.
    pub tabs_scroll: bool,
    pub files: Option<Rect>,
    pub code: Rect,
    /// The AI pane (`AiState::Shown` with room for it).
    pub ai: Option<Rect>,
    /// The minimized AI bead at the drop's right edge, mid row (also when a
    /// shown AI pane had no room).
    pub ai_bead: Option<Circle>,
    pub term: Option<Rect>,
}

#[derive(Clone, PartialEq, Debug)]
pub struct StartLayout {
    pub title: Rect,
    pub search: Rect,
    /// Project bead centres, rows narrowing with the curve. Each bead's name
    /// goes under it in a `START_PITCH` wide, `LABEL_H` high cell.
    pub beads: Vec<Circle>,
    /// The space between search and buttons the beads use; when `scroll`,
    /// a scrolled list of the projects goes here instead.
    pub bead_area: Rect,
    pub buttons: Rect,
    /// More projects than places: `beads` holds the first ones only.
    pub scroll: bool,
}

/// The outline to lay out for: meniscus's, or without it (no socket, or no
/// `shape` line yet) the circle inscribed in the window.
pub fn outline_for(known: Option<Outline>, w: f64, h: f64) -> Outline {
    known.unwrap_or_else(|| Outline::inscribed(w, h))
}

fn fin(v: f64) -> f64 {
    if v.is_finite() { v } else { 0.0 }
}

/// A user size, at least `min` (a non-finite one is `min`).
fn size(v: f64, min: f64) -> f64 {
    if v.is_finite() { v.max(min) } else { min }
}

/// The outline made safe to compute with, centred on the surface.
struct Frame {
    cx: f64,
    cy: f64,
    o: Outline,
    /// Things sit inside this; the extra half pixel absorbs sampling (as SafNet).
    safe: Outline,
}

impl Frame {
    fn new(o: &Outline, w: f64, h: f64) -> Frame {
        let (w, h) = (fin(w).max(0.0), fin(h).max(0.0));
        let o = Outline {
            a: fin(o.a).max(0.0),
            b: fin(o.b).max(0.0),
            n: if o.n.is_finite() && o.n >= 1.0 {
                o.n
            } else {
                2.0
            },
        };
        Frame {
            cx: w / 2.0,
            cy: h / 2.0,
            o,
            safe: o.shrunk(MARGIN + 0.5),
        }
    }

    fn top(&self) -> f64 {
        self.cy - self.safe.b
    }

    fn bottom(&self) -> f64 {
        self.cy + self.safe.b
    }

    /// Widest centred rectangle across from `top` to `bottom` (0 when that
    /// band leaves the outline). The outline is convex and symmetric, so the
    /// band's narrower edge decides.
    fn width(&self, top: f64, bottom: f64) -> f64 {
        if top < self.top() - 1e-9 || bottom > self.bottom() + 1e-9 || bottom < top {
            return 0.0;
        }
        [top, bottom]
            .iter()
            .map(|&y| {
                let dy = y - self.cy;
                (2.0 * self.safe.half_width_at(dy)).min(2.0 * (self.o.half_width_at(dy) - MARGIN))
            })
            .fold(f64::INFINITY, f64::min)
            .max(0.0)
    }

    /// The centred rectangle `h` high at `top`, as wide as fits up to `want`.
    fn band(&self, top: f64, h: f64, want: f64) -> Rect {
        let w = self.width(top, top + h).min(want).max(0.0);
        Rect {
            x: self.cx - w / 2.0,
            y: top,
            w,
            h,
        }
    }

    /// How many 1 px steps an `h` high band can move inside the outline.
    fn steps(&self, h: f64) -> usize {
        (self.bottom() - h - self.top()).max(0.0).ceil().min(8192.0) as usize
    }

    /// Tops of an `h` high band, from the drop's top down.
    fn tops_down(&self, h: f64) -> impl Iterator<Item = f64> + '_ {
        let top = self.top();
        (0..=self.steps(h)).map(move |i| top + i as f64)
    }

    /// Tops of an `h` high band, from the drop's bottom up.
    fn tops_up(&self, h: f64) -> impl Iterator<Item = f64> + '_ {
        let low = self.bottom() - h;
        (0..=self.steps(h)).map(move |i| low - i as f64)
    }
}

/// The glass bar: the highest spot where it is about `BAR_WANT` of the drop
/// wide (at least `BAR_MIN_W`), else on the centre line.
fn bar(f: &Frame) -> Rect {
    let want = (BAR_WANT * 2.0 * f.safe.a).clamp(BAR_MIN_W, BAR_MAX_W);
    let top = f
        .tops_down(BAR_H)
        .take_while(|&t| t + BAR_H / 2.0 <= f.cy)
        .find(|&t| f.width(t, t + BAR_H) >= want)
        .unwrap_or(f.cy - BAR_H / 2.0);
    f.band(top, BAR_H, BAR_MAX_W)
}

struct Tabs {
    beads: Vec<Circle>,
    shown: Range<usize>,
    area: Rect,
    scroll: bool,
}

/// Tab beads in the bar right of its controls: full pitch while they fit,
/// then packed down to `MAX_PACK`, then scrolled just enough to show the
/// selected one (SafNet's bead row, inside the bar).
fn tabs(bar: Rect, n: usize, selected: Option<usize>) -> Tabs {
    let x = bar.x + BAR_CONTROLS_W.min(bar.w);
    let area = Rect {
        x,
        y: bar.y,
        w: (bar.w - BAR_CONTROLS_W - BAR_PAD).max(0.0),
        h: bar.h,
    };
    let pitch = 2.0 * BEAD_R + BEAD_GAP;
    // The span bead centres may take.
    let room = area.w - 2.0 * BEAD_R;
    let packed = if n > 1 && room >= 0.0 {
        (room / (n - 1) as f64).clamp(MAX_PACK * pitch, pitch)
    } else {
        pitch
    };
    let span = n.saturating_sub(1) as f64 * packed;
    let scroll = n > 0 && (room < 0.0 || span > room + 1e-9);
    let sel = selected.unwrap_or(0).min(n.saturating_sub(1)) as f64;
    let off = if scroll && room >= 0.0 {
        (sel * packed - room).clamp(0.0, span - room)
    } else {
        0.0
    };
    let first = area.x + BEAD_R - off;
    let y = bar.y + bar.h / 2.0;
    let beads = (0..n)
        .map(|i| Circle {
            x: first + i as f64 * packed,
            y,
            r: BEAD_R,
        })
        .collect();
    let shown = if room < 0.0 || n == 0 {
        0..0
    } else {
        let lo = ((off - 1e-6) / packed).ceil().max(0.0) as usize;
        let hi = (((off + room + 1e-6) / packed).floor() as usize + 1).min(n);
        lo..hi.max(lo)
    };
    Tabs {
        beads,
        shown,
        area,
        scroll,
    }
}

/// What a try at the panes shows.
#[derive(Clone, Copy)]
struct Asked {
    files: bool,
    term: bool,
    ai: AiState,
}

struct Panes {
    files: Option<Rect>,
    code: Rect,
    ai: Option<Rect>,
    ai_bead: Option<Circle>,
    term: Option<Rect>,
}

/// The terminal under a middle row starting at `mid_top`: as low as it is
/// about `TERM_WANT` of the drop wide, leaving the middle row `MIN_MID_H`,
/// and `TERM_INSET` narrower than that row each side. Shorter than asked
/// (down to `MIN_TERM_H`) when it doesn't fit; None when even that doesn't.
fn terminal(f: &Frame, mid_top: f64, asked_h: f64) -> Option<Rect> {
    let want = (TERM_WANT * 2.0 * f.safe.a).max(MIN_TERM_W);
    let limit = mid_top + MIN_MID_H + GAP;
    let mut th = asked_h;
    loop {
        let mut best: Option<(f64, f64)> = None;
        for top in f.tops_up(th).take_while(|&t| t >= limit) {
            let w = f.width(top, top + th);
            if best.is_none_or(|b| w > b.1) {
                best = Some((top, w));
            }
            if w >= want {
                best = Some((top, w));
                break;
            }
        }
        if let Some((top, w)) = best {
            let row = f.width(mid_top, top - GAP);
            let tw = w.min(want).min(row - 2.0 * TERM_INSET);
            if tw >= MIN_TERM_W {
                return Some(Rect {
                    x: f.cx - tw / 2.0,
                    y: top,
                    w: tw,
                    h: th,
                });
            }
        }
        if th <= MIN_TERM_H {
            return None;
        }
        th = (th - 10.0).max(MIN_TERM_H);
    }
}

/// The middle row (files | code | AI or its bead) and the terminal for
/// `ask`, and whether all of it got its minimum room.
fn panes(f: &Frame, bar: Rect, i: &ProjectInput, ask: Asked) -> (Panes, bool) {
    let mid_top = bar.y + bar.h + GAP;
    let term = if ask.term {
        terminal(f, mid_top, size(i.term_h, MIN_TERM_H))
    } else {
        None
    };
    let mut fits = term.is_some() || !ask.term;
    // Without a terminal the row ends as far below the centre as it starts above.
    let mid_bot = term.map_or((2.0 * f.cy - mid_top).min(f.bottom()), |t| t.y - GAP);
    let mid_h = (mid_bot - mid_top).max(0.0);
    let row_w = f.width(mid_top, mid_top + mid_h);
    let x0 = f.cx - row_w / 2.0;

    let (files, ai, bead) = (
        ask.files,
        ask.ai == AiState::Shown,
        ask.ai == AiState::Minimized,
    );
    let slot = if bead { 2.0 * AI_BEAD_R + GAP } else { 0.0 };
    let gaps = GAP * (f64::from(u8::from(files)) + f64::from(u8::from(ai)));
    let (mf, ma) = (
        if files { MIN_FILES_W } else { 0.0 },
        if ai { MIN_AI_W } else { 0.0 },
    );
    fits &= mid_h >= MIN_MID_H && row_w >= MIN_CODE_W + gaps + slot + mf + ma;

    // Side panes at the user's sizes, given back toward their minimums when
    // the code pane would get less than `MIN_CODE_W`.
    let mut fw = if files { size(i.files_w, mf) } else { 0.0 };
    let mut aw = if ai { size(i.ai_w, ma) } else { 0.0 };
    let room = (row_w - MIN_CODE_W - gaps - slot).max(0.0);
    if fw + aw > room {
        let slack = (fw - mf) + (aw - ma);
        let k = if slack > 0.0 {
            ((fw + aw - room) / slack).min(1.0)
        } else {
            0.0
        };
        fw -= (fw - mf) * k;
        aw -= (aw - ma) * k;
    }
    let code_x = x0 + if files { fw + GAP } else { 0.0 };
    let code_w = (row_w - fw - aw - gaps - slot).max(0.0);
    let code = Rect {
        x: code_x,
        y: mid_top,
        w: code_w,
        h: mid_h,
    };

    let ai_bead = if bead {
        let my = mid_top + mid_h / 2.0;
        let r = AI_BEAD_R;
        let start = f.cx + f.safe.half_width_at(my - f.cy) - r;
        let found = (0..=f.steps(0.0))
            .map(|k| start - k as f64)
            .take_while(|&x| x - r >= code_x + code_w)
            .find(|&x| mid_h >= 2.0 * r && f.safe.holds(x - f.cx, my - f.cy, r));
        fits &= found.is_some();
        found.map(|x| Circle { x, y: my, r })
    } else {
        None
    };
    (
        Panes {
            files: files.then_some(Rect {
                x: x0,
                y: mid_top,
                w: fw,
                h: mid_h,
            }),
            code,
            ai: ai.then_some(Rect {
                x: code_x + code_w + GAP,
                y: mid_top,
                w: aw,
                h: mid_h,
            }),
            ai_bead,
            term,
        },
        fits,
    )
}

/// The project drop: bar at the top, files | code | AI in the middle, the
/// terminal below. When the drop is too small, panes give way in order:
/// files, then the terminal, then the AI pane becomes its bead; the code
/// pane always stays.
pub fn project(i: &ProjectInput) -> ProjectLayout {
    let f = Frame::new(&i.outline, i.w, i.h);
    let bar = bar(&f);
    let t = tabs(bar, i.tabs, i.selected);
    let mut ask = Asked {
        files: i.files,
        term: i.term,
        ai: i.ai,
    };
    let p = loop {
        let (p, fits) = panes(&f, bar, i, ask);
        if fits {
            break p;
        }
        if ask.files {
            ask.files = false;
        } else if ask.term {
            ask.term = false;
        } else if ask.ai == AiState::Shown {
            ask.ai = AiState::Minimized;
        } else {
            break p;
        }
    };
    ProjectLayout {
        bar,
        tab_beads: t.beads,
        tabs_shown: t.shown,
        tab_area: t.area,
        tabs_scroll: t.scroll,
        files: p.files,
        code: p.code,
        ai: p.ai,
        ai_bead: p.ai_bead,
        term: p.term,
    }
}

/// The start drop: title and search near the top, Open folder… / Connect to
/// server… near the bottom, project beads in rows between them, each row as
/// wide as the curve allows there.
pub fn start(w: f64, h: f64, outline: Outline, beads: usize) -> StartLayout {
    let f = Frame::new(&outline, w, h);
    let title_top = f
        .tops_down(TITLE_H)
        .take_while(|&t| t + TITLE_H / 2.0 <= f.cy)
        .find(|&t| f.width(t, t + TITLE_H) >= TITLE_MIN_W)
        .unwrap_or(f.top());
    let title = f.band(title_top, TITLE_H, TITLE_W);
    let search = f.band(title_top + TITLE_H + GAP, SEARCH_H, SEARCH_W);
    let area_top = search.y + SEARCH_H + GAP;
    let buttons_top = f
        .tops_up(BUTTONS_H)
        .take_while(|&t| t >= area_top + GAP)
        .find(|&t| f.width(t, t + BUTTONS_H) >= BUTTONS_MIN_W)
        .unwrap_or(area_top + GAP);
    let buttons = f.band(buttons_top, BUTTONS_H, BUTTONS_W);
    let area_bottom = buttons_top - GAP;
    let bead_area = f.band(area_top, (area_bottom - area_top).max(0.0), f64::INFINITY);

    let r = START_BEAD_R;
    let row_h = 2.0 * r + LABEL_H;
    let mut placed = Vec::new();
    let mut y = area_top;
    while y + row_h <= area_bottom + 1e-9 && placed.len() < beads {
        let per = (f.width(y, y + row_h) / START_PITCH).floor() as usize;
        let k = per.min(beads - placed.len());
        let left = f.cx - k as f64 * START_PITCH / 2.0 + START_PITCH / 2.0;
        placed.extend((0..k).map(|j| Circle {
            x: left + j as f64 * START_PITCH,
            y: y + r,
            r,
        }));
        y += row_h + GAP;
    }
    // Rows that don't fill the space sit in its middle, where the curve
    // allows (a lower row may be narrower than its beads near the bottom).
    let block_bottom = y - GAP;
    if !placed.is_empty() && block_bottom < area_bottom {
        let rows = |off: f64| {
            let mut ok = true;
            let mut row_top = area_top;
            let mut i = 0;
            while i < placed.len() {
                let k = placed[i..].iter().take_while(|c| (c.y - placed[i].y).abs() < 1e-9).count();
                ok &= f.width(row_top + off, row_top + off + row_h) >= k as f64 * START_PITCH;
                i += k;
                row_top += row_h + GAP;
            }
            ok
        };
        let mut off = ((area_bottom - block_bottom) / 2.0).floor();
        while off > 0.0 && !rows(off) {
            off = (off - 4.0).max(0.0);
        }
        for c in &mut placed {
            c.y += off;
        }
    }
    StartLayout {
        title,
        search,
        scroll: placed.len() < beads,
        beads: placed,
        bead_area,
        buttons,
    }
}

/// The biggest centred rectangle inside the drop (for pages laid out as
/// plain boxes, e.g. the start drop's server pages).
pub fn inset(w: f64, h: f64, outline: Outline) -> Rect {
    let f = Frame::new(&outline, w, h);
    let mut best = Rect {
        x: f.cx,
        y: f.cy,
        w: 0.0,
        h: 0.0,
    };
    let half = f.safe.b;
    for k in 1..=64 {
        let hh = half * f64::from(k) / 64.0;
        let r = f.band(f.cy - hh, 2.0 * hh, f64::INFINITY);
        if r.w * r.h > best.w * best.h {
            best = r;
        }
    }
    best
}

/// A line `h` high just above `above` (e.g. a status line over the start
/// drop's buttons), as wide as the curve allows up to `want`.
pub fn line_above(w: f64, h: f64, outline: Outline, above: Rect, line_h: f64, want: f64) -> Rect {
    let f = Frame::new(&outline, w, h);
    f.band((above.y - GAP - line_h).max(f.top()), line_h, want)
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: f64 = 1200.0;
    const H: f64 = 780.0;

    /// True when the circle (or point, r = 0) lies inside the outline shrunk
    /// by MARGIN, by the superellipse equation directly.
    fn inside(o: &Outline, w: f64, h: f64, x: f64, y: f64, r: f64) -> bool {
        let (a, b) = (o.a - MARGIN, o.b - MARGIN);
        let k = if r > 0.0 { 32 } else { 1 };
        (0..k).all(|i| {
            let t = f64::from(i) * std::f64::consts::TAU / f64::from(k);
            let px = x + r * t.cos() - w / 2.0;
            let py = y + r * t.sin() - h / 2.0;
            (px / a).abs().powf(o.n) + (py / b).abs().powf(o.n) <= 1.0 + 1e-9
        })
    }

    fn rect_inside(o: &Outline, w: f64, h: f64, r: &Rect) -> bool {
        r.w >= 0.0
            && r.h >= 0.0
            && [
                (r.x, r.y),
                (r.x + r.w, r.y),
                (r.x, r.y + r.h),
                (r.x + r.w, r.y + r.h),
            ]
            .iter()
            .all(|&(x, y)| inside(o, w, h, x, y, 0.0))
    }

    fn overlap(a: &Rect, b: &Rect) -> bool {
        a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h
    }

    fn input(o: Outline) -> ProjectInput {
        ProjectInput {
            w: W,
            h: H,
            outline: o,
            files_w: 220.0,
            ai_w: 380.0,
            term_h: 200.0,
            files: true,
            ai: AiState::Shown,
            term: true,
            tabs: 4,
            selected: Some(1),
        }
    }

    fn all_inside(i: &ProjectInput, l: &ProjectLayout) {
        let (o, w, h) = (&i.outline, i.w, i.h);
        let rects = [
            Some(l.bar),
            Some(l.tab_area),
            l.files,
            Some(l.code),
            l.ai,
            l.term,
        ];
        for r in rects.iter().flatten() {
            assert!(rect_inside(o, w, h, r), "{r:?} outside {o:?}: {l:?}");
        }
        for c in &l.tab_beads[l.tabs_shown.clone()] {
            assert!(
                inside(o, w, h, c.x, c.y, c.r),
                "tab bead {c:?} outside {o:?}"
            );
        }
        if let Some(c) = l.ai_bead {
            assert!(
                inside(o, w, h, c.x, c.y, c.r),
                "ai bead {c:?} outside {o:?}"
            );
        }
        // Nothing overlaps.
        let panes: Vec<Rect> = rects
            .iter()
            .flatten()
            .copied()
            .filter(|r| *r != l.tab_area)
            .collect();
        for (k, a) in panes.iter().enumerate() {
            for b in &panes[k + 1..] {
                assert!(!overlap(a, b), "{a:?} overlaps {b:?}");
            }
        }
    }

    fn outlines() -> Vec<Outline> {
        vec![
            Outline::inscribed(W, H),
            Outline {
                a: 600.0,
                b: 390.0,
                n: 2.0,
            },
            Outline {
                a: 600.0,
                b: 390.0,
                n: 4.0,
            },
            Outline {
                a: 560.0,
                b: 380.0,
                n: 8.0,
            },
            Outline {
                a: 600.0,
                b: 300.0,
                n: 2.0,
            },
        ]
    }

    #[test]
    fn everything_inside_outline() {
        for o in outlines() {
            for ai in [
                AiState::Shown,
                AiState::Minimized,
                AiState::Hidden,
                AiState::None,
            ] {
                for (files, term) in [(true, true), (false, true), (true, false), (false, false)] {
                    let i = ProjectInput {
                        ai,
                        files,
                        term,
                        ..input(o)
                    };
                    let l = project(&i);
                    all_inside(&i, &l);
                    assert!(
                        l.code.w >= MIN_CODE_W && l.code.h >= MIN_MID_H,
                        "{o:?}: {l:?}"
                    );
                    if ai != AiState::Shown {
                        assert!(l.ai.is_none());
                    }
                    assert_eq!(
                        l.ai_bead.is_some(),
                        ai == AiState::Minimized,
                        "{o:?} {ai:?}"
                    );
                    if !files {
                        assert!(l.files.is_none());
                    }
                    if !term {
                        assert!(l.term.is_none());
                    }
                }
            }
            // The roomy ones show all asked for, in their places.
            if o.a >= 590.0 && o.b >= 380.0 {
                let l = project(&input(o));
                let (f, a, t) = (l.files.unwrap(), l.ai.unwrap(), l.term.unwrap());
                assert!(f.x + f.w <= l.code.x && l.code.x + l.code.w <= a.x, "{l:?}");
                assert!(
                    l.bar.y + l.bar.h <= l.code.y && l.code.y + l.code.h <= t.y,
                    "{l:?}"
                );
            }
        }
    }

    #[test]
    fn side_panes_pulled_in_where_curve_narrows() {
        let oval = Outline {
            a: 600.0,
            b: 390.0,
            n: 2.0,
        };
        let puddle = Outline { n: 8.0, ..oval };
        let lo = project(&input(oval));
        let lp = project(&input(puddle));
        let (fo, fp) = (lo.files.unwrap(), lp.files.unwrap());
        let (ao, ap) = (lo.ai.unwrap(), lp.ai.unwrap());
        // Rounder drop: side panes start further in than the drop's widest point.
        assert!(fo.x > W / 2.0 - (oval.a - MARGIN) + 40.0, "{fo:?}");
        assert!(ao.x + ao.w < W / 2.0 + (oval.a - MARGIN) - 40.0, "{ao:?}");
        // and further in than on the squarer puddle.
        assert!(fo.x > fp.x + 20.0, "{fo:?} vs {fp:?}");
        assert!(ao.x + ao.w < ap.x + ap.w - 20.0, "{ao:?} vs {ap:?}");
    }

    #[test]
    fn terminal_narrower_than_middle_row() {
        for o in outlines() {
            let l = project(&input(o));
            let t = l.term.expect("terminal");
            let left = l.files.unwrap_or(l.code).x;
            let right = l.ai.map_or(l.code.x + l.code.w, |a| a.x + a.w);
            assert!(
                t.w + 2.0 * TERM_INSET <= right - left + 1e-9,
                "{o:?}: {l:?}"
            );
            assert!(t.x >= left && t.x + t.w <= right, "{o:?}: {l:?}");
            assert!(t.h >= MIN_TERM_H);
        }
    }

    #[test]
    fn minimized_ai_gives_code_the_space() {
        for o in [
            Outline {
                a: 600.0,
                b: 390.0,
                n: 2.0,
            },
            Outline {
                a: 600.0,
                b: 390.0,
                n: 4.0,
            },
        ] {
            let shown = project(&input(o));
            let min = project(&ProjectInput {
                ai: AiState::Minimized,
                ..input(o)
            });
            let bead = min.ai_bead.expect("bead");
            assert!(min.ai.is_none());
            assert_eq!(shown.ai.unwrap().w, 380.0);
            assert!(
                min.code.w - shown.code.w >= 380.0 - 2.0 * bead.r - 1e-9,
                "{shown:?} {min:?}"
            );
            // Bead: right of the code pane, vertically in the middle row.
            assert!(bead.x - bead.r >= min.code.x + min.code.w, "{min:?}");
            let mid = min.code.y + min.code.h / 2.0;
            assert!((bead.y - mid).abs() < 1.0, "{min:?}");
            assert!(
                bead.x > W / 2.0 + (o.a - MARGIN) * 0.6,
                "{bead:?} not at right edge"
            );
            assert!(
                project(&ProjectInput {
                    ai: AiState::Hidden,
                    ..input(o)
                })
                .ai_bead
                .is_none()
            );
        }
    }

    #[test]
    fn small_drop_collapses_in_order() {
        // Shrinking a circle and a wide oval (where height runs out first).
        let mut seen = (false, false, false);
        let shapes = (300..=1200).rev().step_by(20).flat_map(|size| {
            let s = f64::from(size);
            [(s, s, 2.0), (1.6 * s, s, 2.0), (1.6 * s, s, 4.0)]
        });
        for (w, h, n) in shapes {
            let size = (w, h, n);
            let o = Outline {
                a: w / 2.0,
                b: h / 2.0,
                n,
            };
            let i = ProjectInput { w, h, ..input(o) };
            let l = project(&i);
            assert!(l.code.w >= 0.0 && l.code.h >= 0.0, "{size:?}: {l:?}");
            let nums = [
                l.bar.x, l.bar.y, l.bar.w, l.code.x, l.code.y, l.code.w, l.code.h,
            ];
            assert!(nums.iter().all(|v| v.is_finite()), "{size:?}: {l:?}");
            let (f, t, a) = (l.files.is_some(), l.term.is_some(), l.ai.is_some());
            // Files go first, then the terminal, then the AI pane becomes the bead.
            if f {
                assert!(t && a, "{size:?}: files kept, terminal/AI lost: {l:?}");
            }
            if t {
                assert!(a, "{size:?}: terminal kept, AI lost: {l:?}");
            }
            assert_eq!(a, l.ai_bead.is_none(), "{size:?}: AI pane xor bead: {l:?}");
            if l.code.w >= MIN_CODE_W && l.code.h >= MIN_MID_H {
                all_inside(&i, &l);
            }
            seen = (seen.0 || !f && t, seen.1 || !t && a, seen.2 || !a);
        }
        assert!(
            seen.0 && seen.1 && seen.2,
            "not every stage reached: {seen:?}"
        );
        // Big enough: everything shown.
        let big = Outline {
            a: 600.0,
            b: 390.0,
            n: 4.0,
        };
        let l = project(&input(big));
        assert!(l.files.is_some() && l.term.is_some() && l.ai.is_some());
    }

    #[test]
    fn user_sizes_clamped_not_lost() {
        let big = Outline {
            a: 600.0,
            b: 390.0,
            n: 4.0,
        };
        let small = Outline {
            a: 460.0,
            b: 330.0,
            n: 2.0,
        };
        let i = ProjectInput {
            files_w: 260.0,
            ai_w: 520.0,
            term_h: 420.0,
            ..input(big)
        };
        let before = i;
        let s = project(&ProjectInput {
            outline: small,
            ..i
        });
        assert_eq!(i, before, "input changed");
        // Clamped on the small drop...
        assert!(
            s.files.unwrap().w < 260.0 || s.ai.unwrap().w < 520.0,
            "{s:?}"
        );
        assert!(s.term.unwrap().h < 420.0, "{s:?}");
        all_inside(
            &ProjectInput {
                outline: small,
                ..i
            },
            &s,
        );
        // ...and back to the user's sizes when room returns.
        let i = ProjectInput {
            files_w: 260.0,
            ai_w: 300.0,
            term_h: 180.0,
            ..input(big)
        };
        let b = project(&i);
        assert_eq!(
            (b.files.unwrap().w, b.ai.unwrap().w, b.term.unwrap().h),
            (260.0, 300.0, 180.0)
        );
        // Too small sizes come up to the minimums.
        let tiny = project(&ProjectInput {
            files_w: 1.0,
            ai_w: -5.0,
            term_h: 0.0,
            ..input(big)
        });
        assert!(tiny.files.unwrap().w >= MIN_FILES_W && tiny.ai.unwrap().w >= MIN_AI_W);
        assert!(tiny.term.unwrap().h >= MIN_TERM_H);
    }

    #[test]
    fn many_tabs_pack_then_scroll() {
        let o = Outline {
            a: 600.0,
            b: 390.0,
            n: 2.0,
        };
        let pitch = 2.0 * BEAD_R + BEAD_GAP;
        // Few tabs: full pitch, no scroll, all shown, all in the bar.
        let few = project(&ProjectInput {
            tabs: 3,
            selected: Some(2),
            ..input(o)
        });
        assert_eq!(few.tab_beads.len(), 3);
        assert!(!few.tabs_scroll);
        assert_eq!(few.tabs_shown, 0..3);
        assert!((few.tab_beads[1].x - few.tab_beads[0].x - pitch).abs() < 1e-9);
        // Many: packed, never tighter than MAX_PACK, then scrolled.
        for sel in [None, Some(0), Some(20), Some(39)] {
            let i = ProjectInput {
                tabs: 40,
                selected: sel,
                ..input(o)
            };
            let l = project(&i);
            assert_eq!(l.tab_beads.len(), 40);
            assert!(l.tabs_scroll);
            let d = l.tab_beads[1].x - l.tab_beads[0].x;
            assert!(d < pitch && d >= MAX_PACK * pitch - 1e-9, "{d}");
            assert!(l.tabs_shown.len() >= 5, "{:?}", l.tabs_shown);
            assert!(
                l.tabs_shown.contains(&sel.unwrap_or(0)),
                "{sel:?}: {:?}",
                l.tabs_shown
            );
            let a = l.tab_area;
            for c in &l.tab_beads[l.tabs_shown.clone()] {
                assert!(
                    c.x - c.r >= a.x - 1e-9 && c.x + c.r <= a.x + a.w + 1e-9,
                    "{c:?} {a:?}"
                );
                assert!(c.y - c.r >= a.y && c.y + c.r <= a.y + a.h, "{c:?} {a:?}");
            }
            assert!(a.x >= l.bar.x + BAR_CONTROLS_W - 1e-9 && a.x + a.w <= l.bar.x + l.bar.w);
            all_inside(&i, &l);
        }
        let none = project(&ProjectInput {
            tabs: 0,
            selected: None,
            ..input(o)
        });
        assert!(none.tab_beads.is_empty() && !none.tabs_scroll && none.tabs_shown.is_empty());
    }

    #[test]
    fn start_items_inside_outline() {
        let (w, h) = (760.0, 520.0);
        let os = [
            Outline::inscribed(w, h),
            Outline {
                a: 380.0,
                b: 260.0,
                n: 2.0,
            },
            Outline {
                a: 380.0,
                b: 260.0,
                n: 4.0,
            },
            Outline {
                a: 360.0,
                b: 250.0,
                n: 8.0,
            },
        ];
        for o in os {
            for n in [0, 3, 12, 80] {
                let l = start(w, h, o, n);
                for r in [l.title, l.search, l.bead_area, l.buttons] {
                    assert!(rect_inside(&o, w, h, &r), "{r:?} outside {o:?}: {l:?}");
                }
                for c in &l.beads {
                    assert!(inside(&o, w, h, c.x, c.y, c.r), "{c:?} outside {o:?}");
                    // Its name cell too.
                    let cell = Rect {
                        x: c.x - START_PITCH / 2.0,
                        y: c.y + c.r,
                        w: START_PITCH,
                        h: LABEL_H,
                    };
                    assert!(rect_inside(&o, w, h, &cell), "{cell:?} outside {o:?}");
                    assert!(
                        c.y - c.r >= l.bead_area.y
                            && c.y + c.r + LABEL_H <= l.bead_area.y + l.bead_area.h + 1e-9
                    );
                }
                // Stacked top to bottom without overlap.
                assert!(l.title.y + l.title.h <= l.search.y, "{l:?}");
                assert!(l.search.y + l.search.h <= l.bead_area.y, "{l:?}");
                assert!(l.bead_area.y + l.bead_area.h <= l.buttons.y, "{l:?}");
                assert!(
                    l.buttons.w >= BUTTONS_MIN_W && l.title.w >= TITLE_MIN_W,
                    "{o:?}: {l:?}"
                );
                assert_eq!(l.scroll, l.beads.len() < n, "{o:?} {n}");
                assert!(l.beads.len() <= n);
            }
            assert!(!start(w, h, o, 3).scroll, "{o:?}");
            assert!(start(w, h, o, 80).scroll, "{o:?}");
            // Rows narrow with the curve on the round drop: the first row of a
            // full area holds no more than the widest.
            let full = start(w, h, o, 80);
            let mut rows: Vec<(f64, usize)> = Vec::new();
            for c in &full.beads {
                match rows.last_mut() {
                    Some((y, k)) if (*y - c.y).abs() < 1e-9 => *k += 1,
                    _ => rows.push((c.y, 1)),
                }
            }
            assert!(rows.len() >= 2, "{o:?}: {rows:?}");
            let most = rows.iter().map(|r| r.1).max().unwrap();
            assert!(rows[0].1 <= most && rows.last().unwrap().1 <= most);
        }
        // On the inscribed circle rows really do narrow.
        let l = start(w, h, Outline::inscribed(w, h), 80);
        let first_y = l.beads[0].y;
        let first = l.beads.iter().filter(|c| c.y == first_y).count();
        let widest = l
            .beads
            .iter()
            .map(|c| l.beads.iter().filter(|d| d.y == c.y).count())
            .max()
            .unwrap();
        assert!(first < widest, "{l:?}");
    }

    #[test]
    fn inset_and_status_line_inside() {
        for o in [
            Outline::inscribed(760.0, 520.0),
            Outline { a: 380.0, b: 260.0, n: 4.0 },
            Outline { a: 380.0, b: 260.0, n: 2.0 },
        ] {
            let r = inset(760.0, 520.0, o);
            assert!(rect_inside(&o, 760.0, 520.0, &r), "{o:?} {r:?}");
            assert!(r.w > 200.0 && r.h > 150.0, "{o:?} {r:?}");
            let s = start(760.0, 520.0, o, 3);
            let l = line_above(760.0, 520.0, o, s.buttons, 24.0, 420.0);
            assert!(rect_inside(&o, 760.0, 520.0, &l), "{o:?} {l:?}");
            assert!(l.y + l.h <= s.buttons.y);
        }
    }

    #[test]
    fn no_socket_uses_inscribed() {
        let o = outline_for(None, W, H);
        assert_eq!(o, Outline::inscribed(W, H));
        assert_eq!((o.a, o.b, o.n), (390.0, 390.0, 2.0));
        let known = Outline {
            a: 600.0,
            b: 390.0,
            n: 4.0,
        };
        assert_eq!(outline_for(Some(known), W, H), known);
        // The fallback circle still lays out with nothing outside it.
        let i = input(o);
        let l = project(&i);
        all_inside(&i, &l);
        let s = start(760.0, 520.0, outline_for(None, 760.0, 520.0), 5);
        assert!(rect_inside(
            &Outline::inscribed(760.0, 520.0),
            760.0,
            520.0,
            &s.search
        ));
    }

    #[test]
    fn degenerate_inputs_stay_finite() {
        let bad = [
            Outline {
                a: 0.0,
                b: 0.0,
                n: 2.0,
            },
            Outline {
                a: f64::NAN,
                b: 1.0,
                n: f64::NAN,
            },
            Outline::inscribed(-5.0, 10.0),
        ];
        for o in bad {
            let l = project(&ProjectInput {
                w: f64::NAN,
                files_w: f64::INFINITY,
                ..input(o)
            });
            let nums = [
                l.bar.x, l.bar.y, l.bar.w, l.code.x, l.code.y, l.code.w, l.code.h,
            ];
            assert!(nums.iter().all(|v| v.is_finite()), "{l:?}");
            assert!(l.code.w >= 0.0 && l.code.h >= 0.0 && l.bar.w >= 0.0);
            let s = start(f64::NAN, 10.0, o, 4);
            assert!(
                [s.title.w, s.search.y, s.buttons.y]
                    .iter()
                    .all(|v| v.is_finite()),
                "{s:?}"
            );
        }
    }
}
