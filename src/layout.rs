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
/// How far the bead's shadow and pulse glow reach past its circle (style.css `.ai-bead`).
pub const AI_BEAD_GLOW: f64 = 7.0;

pub const TITLE_H: f64 = 44.0;
pub const TITLE_W: f64 = 360.0;
pub const TITLE_MIN_W: f64 = 200.0;
pub const SEARCH_H: f64 = 36.0;
pub const SEARCH_W: f64 = 420.0;
pub const BUTTONS_H: f64 = 40.0;
pub const BUTTONS_W: f64 = 420.0;
pub const BUTTONS_MIN_W: f64 = 300.0;
/// Height of the start drop's status line.
pub const STATUS_H: f64 = 24.0;
pub const START_BEAD_R: f64 = 26.0;
/// Height of a project bead's name under it.
pub const LABEL_H: f64 = 20.0;
/// Each project bead's cell across (bead plus room for its name).
pub const START_PITCH: f64 = 2.0 * START_BEAD_R + 28.0;

/// The bar's share of the drop's widest line it aims for (lower bar, wider
/// middle row); the terminal's.
const BAR_WANT: f64 = 0.7;
const TERM_WANT: f64 = 0.6;
/// The code pane's share of the middle row that side panes give way to.
pub const CODE_SHARE: f64 = 0.45;
/// The middle row's share of the height under the bar that the terminal leaves it.
pub const MID_SHARE: f64 = 0.55;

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
    /// The status line over the buttons, when one was asked for.
    pub status: Option<Rect>,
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
    // the middle row keeps `MID_SHARE` of the height under the bar
    let usable = (f.bottom() - mid_top).max(0.0);
    let limit = mid_top + MIN_MID_H.max(MID_SHARE * usable - GAP) + GAP;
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
    // The middle row comes first: the terminal leaves it `MID_SHARE` of the height.
    let usable = (f.bottom() - mid_top).max(0.0);
    let term_cap = ((1.0 - MID_SHARE) * usable - GAP).max(MIN_TERM_H);
    let term = if ask.term {
        terminal(f, mid_top, size(i.term_h, MIN_TERM_H).min(term_cap))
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
    // the code pane would get less than `CODE_SHARE` of the row (at least
    // `MIN_CODE_W`): the code is what the drop is for.
    let mut fw = if files { size(i.files_w, mf) } else { 0.0 };
    let mut aw = if ai { size(i.ai_w, ma) } else { 0.0 };
    let room = (row_w - MIN_CODE_W.max(CODE_SHARE * row_w) - gaps - slot).max(0.0);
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
        let reach = r + AI_BEAD_GLOW;
        let start = f.cx + f.safe.half_width_at(my - f.cy) - reach;
        let found = (0..=f.steps(0.0))
            .map(|k| start - k as f64)
            .take_while(|&x| x - r >= code_x + code_w)
            .find(|&x| mid_h >= 2.0 * r && f.safe.holds(x - f.cx, my - f.cy, reach));
        // no room for the bead is not a reason to shrink the other panes:
        // the bead is left out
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

/// The start drop with no status line (see [`start_with`]).
pub fn start(w: f64, h: f64, outline: Outline, beads: usize) -> StartLayout {
    start_with(w, h, outline, beads, false)
}

/// The start drop: title, search, project bead rows, the status line (when
/// `status`) and Open folder… / Connect to server…, as one group centred in
/// the drop, so the beads use its widest middle rows. When the projects need
/// more rows than a centred group has room for, the title goes to the top,
/// the buttons to the bottom and the rows fill the space between (scrolling
/// when even that is not enough).
pub fn start_with(w: f64, h: f64, outline: Outline, beads: usize, status: bool) -> StartLayout {
    let f = Frame::new(&outline, w, h);
    let row_h = 2.0 * START_BEAD_R + LABEL_H;
    let foot = if status { STATUS_H + GAP } else { 0.0 };
    let head = TITLE_H + GAP + SEARCH_H + GAP;
    let tail = GAP + foot + BUTTONS_H;
    for rows in 1..=64usize {
        let area_h = rows as f64 * row_h + (rows - 1) as f64 * GAP;
        let total = head + area_h + tail;
        let top = f.cy - total / 2.0;
        if top < f.top() - 1e-9 || top + total > f.bottom() + 1e-9 {
            break;
        }
        let area_top = top + head;
        let l = start_parts(&f, top, area_top, area_top + area_h, beads, status);
        if l.title.w < TITLE_MIN_W || l.buttons.w < BUTTONS_MIN_W {
            continue;
        }
        if !l.scroll {
            return l;
        }
    }
    // Too many for a centred group: title at the top, buttons at the bottom.
    let title_top = f
        .tops_down(TITLE_H)
        .take_while(|&t| t + TITLE_H / 2.0 <= f.cy)
        .find(|&t| f.width(t, t + TITLE_H) >= TITLE_MIN_W)
        .unwrap_or(f.top());
    let area_top = title_top + head;
    let buttons_top = f
        .tops_up(BUTTONS_H)
        .take_while(|&t| t >= area_top + GAP + foot)
        .find(|&t| f.width(t, t + BUTTONS_H) >= BUTTONS_MIN_W)
        .unwrap_or(area_top + GAP + foot);
    start_parts(&f, title_top, area_top, buttons_top - GAP - foot, beads, status)
}

/// The start drop's parts for a title at `top` and bead rows from `area_top`
/// to `area_bottom` (status line and buttons below that).
fn start_parts(f: &Frame, top: f64, area_top: f64, area_bottom: f64, beads: usize, status: bool) -> StartLayout {
    let r = START_BEAD_R;
    let row_h = 2.0 * r + LABEL_H;
    let title = f.band(top, TITLE_H, TITLE_W);
    let search = f.band(top + TITLE_H + GAP, SEARCH_H, SEARCH_W);
    let bead_area = f.band(area_top, (area_bottom - area_top).max(0.0), f64::INFINITY);
    // Each row's room, then the beads shared out evenly (the widest middle
    // rows take what doesn't divide), so no row is left empty under full ones.
    let mut tops = Vec::new();
    let mut y = area_top;
    while y + row_h <= area_bottom + 1e-9 && tops.len() < 256 {
        tops.push(y);
        y += row_h + GAP;
    }
    let caps: Vec<usize> = tops.iter().map(|&t| (f.width(t, t + row_h) / START_PITCH).floor() as usize).collect();
    let used = caps.iter().filter(|&&c| c > 0).count().max(1);
    let even = beads.div_ceil(used);
    let mut counts: Vec<usize> = caps.iter().map(|&c| c.min(even)).collect();
    let mut left = beads.saturating_sub(counts.iter().sum());
    let mut order: Vec<usize> = (0..caps.len()).collect();
    order.sort_by_key(|&j| std::cmp::Reverse(caps[j]));
    for j in order {
        let more = (caps[j] - counts[j]).min(left);
        counts[j] += more;
        left -= more;
    }
    // Rows from the top; when fewer beads than room, trim from the last rows.
    let mut over = counts.iter().sum::<usize>().saturating_sub(beads);
    for c in counts.iter_mut().rev() {
        let less = (*c).min(over);
        *c -= less;
        over -= less;
    }
    let mut placed = Vec::new();
    for (&t, &k) in tops.iter().zip(&counts) {
        let left = f.cx - k as f64 * START_PITCH / 2.0 + START_PITCH / 2.0;
        placed.extend((0..k).map(|j| Circle {
            x: left + j as f64 * START_PITCH,
            y: t + r,
            r,
        }));
    }
    let status = status.then(|| f.band(area_bottom + GAP, STATUS_H, BUTTONS_W));
    let foot = if status.is_some() { STATUS_H + GAP } else { 0.0 };
    StartLayout {
        title,
        search,
        scroll: placed.len() < beads,
        beads: placed,
        bead_area,
        status,
        buttons: f.band(area_bottom + GAP + foot, BUTTONS_H, BUTTONS_W),
    }
}

/// The biggest centred rectangle inside the drop (for pages laid out as
/// plain boxes, e.g. the start drop's server pages) and, when `status`, a
/// status line under it.
pub fn inset(w: f64, h: f64, outline: Outline, status: bool) -> (Rect, Option<Rect>) {
    let f = Frame::new(&outline, w, h);
    let foot = if status { STATUS_H + GAP } else { 0.0 };
    let mut best = (
        Rect {
            x: f.cx,
            y: f.cy,
            w: 0.0,
            h: 0.0,
        },
        None,
    );
    let half = f.safe.b;
    for k in 1..=64 {
        let hh = half * f64::from(k) / 64.0;
        let band = f.band(f.cy - hh, 2.0 * hh, f64::INFINITY);
        let page = Rect {
            h: (band.h - foot).max(0.0),
            ..band
        };
        if page.w * page.h > best.0.w * best.0.h {
            let line = status.then_some(Rect {
                y: page.y + page.h + GAP,
                h: STATUS_H,
                ..page
            });
            best = (page, line);
        }
    }
    best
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
    fn missing_bead_room_does_not_cost_panes() {
        // A bead with no room is left out; it is not a reason for the files
        // or the terminal to give way (they go only when they don't fit).
        let mut none = 0;
        for a in (150..600).step_by(5) {
            for b in (120..390).step_by(5) {
                let o = Outline { a: f64::from(a), b: f64::from(b), n: 2.0 };
                let m = project(&ProjectInput { outline: o, ai: AiState::Minimized, ..input(o) });
                if m.ai_bead.is_some() {
                    continue;
                }
                none += 1;
                let h = project(&ProjectInput { outline: o, ai: AiState::Hidden, ..input(o) });
                assert_eq!((m.files.is_some(), m.term.is_some()), (h.files.is_some(), h.term.is_some()), "{o:?}");
            }
        }
        assert!(none > 0);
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
    fn code_pane_gets_its_share() {
        // meniscus's default drop, with wide side panes asked for
        let (w, h) = (1139.0, 712.0);
        let i = ProjectInput {
            w,
            h,
            outline: Outline { a: 533.5, b: 356.0, n: 2.0 },
            files_w: 300.0,
            ai_w: 380.0,
            ..input(Outline::inscribed(w, h))
        };
        let l = project(&i);
        let (f, a) = (l.files.expect("files"), l.ai.expect("ai"));
        let row = (a.x + a.w) - f.x;
        assert!(l.code.w >= CODE_SHARE * row - 1e-6, "{l:?}");
        assert!(f.w >= MIN_FILES_W && a.w >= MIN_AI_W, "{l:?}");
        all_inside(&i, &l);
        // a tall terminal asked for leaves the middle row its share
        let t = project(&ProjectInput { term_h: 600.0, ..i });
        let term = t.term.expect("terminal");
        let bottom = h / 2.0 + 356.0 - MARGIN;
        assert!(t.code.h >= MID_SHARE * (bottom - t.code.y) - 2.0 * GAP, "{t:?}");
        assert!(term.h < 600.0);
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
            // The room the AI pane took (as shown, clamped) goes to the
            // code pane, less the bead (files may take back some of what
            // they gave the code pane).
            let ai_w = shown.ai.unwrap().w;
            let fw = |l: &ProjectLayout| l.files.map_or(0.0, |r| r.w);
            assert!(min.code.w > shown.code.w, "{shown:?} {min:?}");
            assert!(
                (min.code.w + fw(&min)) - (shown.code.w + fw(&shown)) >= ai_w - 2.0 * bead.r - 1e-6,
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
    fn bead_glow_stays_inside_the_drop() {
        for (a, b, n) in [(600.0, 390.0, 2.0), (600.0, 390.0, 3.0), (600.0, 390.0, 4.0), (600.0, 300.0, 2.0)] {
            let o = Outline { a, b, n };
            let bead = project(&ProjectInput { ai: AiState::Minimized, ..input(o) }).ai_bead.expect("bead");
            // the circle plus its shadow/glow lies inside the outline shrunk by MARGIN
            assert!(inside(&o, W, H, bead.x, bead.y, bead.r + AI_BEAD_GLOW), "{o:?}: {bead:?}");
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
        assert!((l.files.is_some() || l.term.is_some()) && l.ai.is_some());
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
        // ...and back to the user's sizes when room returns (sizes that
        // leave the code pane its share).
        let i = ProjectInput {
            files_w: 200.0,
            ai_w: 260.0,
            term_h: 180.0,
            ..input(big)
        };
        let b = project(&i);
        assert_eq!(
            (b.files.unwrap().w, b.ai.unwrap().w, b.term.unwrap().h),
            (200.0, 260.0, 180.0)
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

    fn cell(c: &Circle) -> Rect {
        Rect {
            x: c.x - START_PITCH / 2.0,
            y: c.y - c.r,
            w: START_PITCH,
            h: 2.0 * c.r + LABEL_H,
        }
    }

    #[test]
    fn status_line_covers_nothing() {
        let drops = [
            (760.0, 520.0, Outline::inscribed(760.0, 520.0)),
            (760.0, 520.0, Outline { a: 380.0, b: 260.0, n: 4.0 }),
            (560.0, 560.0, Outline { a: 280.0, b: 280.0, n: 2.0 }),
            (1139.0, 712.0, Outline { a: 532.8, b: 356.0, n: 2.0 }),
        ];
        for (w, h, o) in drops {
            for status in [false, true] {
                let (page, line) = inset(w, h, o, status);
                assert!(rect_inside(&o, w, h, &page), "{o:?} {page:?}");
                assert!(page.w > 200.0 && page.h > 150.0, "{o:?} {page:?}");
                assert_eq!(line.is_some(), status);
                if let Some(l) = line {
                    assert!(rect_inside(&o, w, h, &l), "{o:?} {l:?}");
                    assert!(!overlap(&l, &page), "{l:?} {page:?}");
                }
            }
            for n in [0, 3, 12, 40, 80] {
                let l = start_with(w, h, o, n, true);
                let s = l.status.expect("status line");
                assert!(rect_inside(&o, w, h, &s), "{o:?} {n} {l:?}");
                assert!(s.w >= BUTTONS_MIN_W, "{o:?} {n} {l:?}");
                for r in [l.title, l.search, l.bead_area, l.buttons] {
                    assert!(!overlap(&s, &r), "{o:?} {n}: status over {r:?}");
                    assert!(rect_inside(&o, w, h, &r), "{o:?} {n}: {r:?}");
                }
                for c in &l.beads {
                    assert!(!overlap(&s, &cell(c)), "{o:?} {n}: status over {c:?}");
                }
                assert!(start_with(w, h, o, n, false).status.is_none());
            }
        }
    }

    #[test]
    fn start_group_centred() {
        for (w, h, o) in [
            (1139.0, 712.0, Outline { a: 532.8, b: 356.0, n: 2.0 }),
            (560.0, 560.0, Outline { a: 280.0, b: 280.0, n: 2.0 }),
            (760.0, 520.0, Outline { a: 380.0, b: 260.0, n: 4.0 }),
        ] {
            for n in [0, 1, 5, 12] {
                let l = start(w, h, o, n);
                assert!(!l.scroll, "{o:?} {n}");
                assert_eq!(l.beads.len(), n);
                let above = l.title.y;
                let below = h - (l.buttons.y + l.buttons.h);
                assert!((above - below).abs() <= 2.0, "{o:?} {n}: {above} vs {below}");
                // no big empty gap: the rows end right above the buttons
                assert!(l.buttons.y - (l.bead_area.y + l.bead_area.h) <= GAP + 1e-9, "{l:?}");
            }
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
