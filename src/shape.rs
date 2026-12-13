//! Ported from SafNet: ~/safnet/src/shape.rs (copied; `Numbers` added, the
//! window numbering SafNet keeps in its app.rs).
//!
//! The drop's real outline, from meniscus's motion socket.
//!
//! meniscus clips each window to a superellipse that rounds toward a circle
//! when small and squares off when big, and scales the app's picture without
//! saying so. An app that sends `shape` on `$XDG_RUNTIME_DIR/meniscus-motion.sock`
//! hears `shape <window number> <a> <b> <n>` whenever a window's visible
//! outline changes, in the app's own surface px. Without the socket nothing
//! happens and the chrome keeps laying out for `Outline::inscribed`.

use std::{cell::RefCell, rc::Rc};

use gtk::{gio, gio::prelude::*, glib};

use crate::outline::Outline;

/// `shape <n> <a> <b> <exponent>` as a window number and its outline.
/// Anything else (the socket's motion lines, say) is None.
pub fn parse(line: &str) -> Option<(usize, Outline)> {
    let mut fields = line.strip_prefix("shape ")?.split_whitespace();
    let number = fields.next()?.parse().ok()?;
    let mut num = || -> Option<f64> {
        let v: f64 = fields.next()?.parse().ok()?;
        (v.is_finite() && v > 0.0).then_some(v)
    };
    let (a, b, n) = (num()?, num()?, num()?);
    if fields.next().is_some() {
        return None;
    }
    Some((number, Outline { a, b, n }))
}

/// Where meniscus serves the socket (`$MENISCUS_MOTION_SOCKET` overrides,
/// as it does for meniscus).
fn socket_path() -> Option<std::path::PathBuf> {
    if let Some(path) = std::env::var_os("MENISCUS_MOTION_SOCKET") {
        return Some(path.into());
    }
    let dir = std::env::var_os("XDG_RUNTIME_DIR")?;
    Some(std::path::PathBuf::from(dir).join("meniscus-motion.sock"))
}

/// `rise <n> <x> <y>`: the new window of this app grows out of that point of
/// window `n`'s surface (surface px). None for a point meniscus would refuse.
pub fn rise_line(number: usize, x: f64, y: f64) -> Option<String> {
    let ok = |v: f64| v.is_finite() && v >= 0.0;
    if !ok(x) || !ok(y) {
        return None;
    }
    let (x, y) = (x.min(65535.0), y.min(65535.0));
    Some(format!("rise {number} {x:.1} {y:.1}\n"))
}

/// A point in the page's CSS px as a point of the window's surface.
pub fn rise_point(
    css: (f64, f64),
    zoom: f64,
    view_in_window: (f64, f64),
    surface_offset: (f64, f64),
) -> (f64, f64) {
    (
        css.0 * zoom + view_in_window.0 + surface_offset.0,
        css.1 * zoom + view_in_window.1 + surface_offset.1,
    )
}

/// Window numbers as meniscus gives them in `shape` lines: an app's windows
/// without a parent (dialogs aren't counted) get 0, 1, 2… in the order they
/// first show, and a closed window's number is never reused. Take one per
/// top-level window just before presenting it, after `connect`.
#[derive(Default)]
pub struct Numbers(std::cell::Cell<usize>);

impl Numbers {
    pub fn take(&self) -> usize {
        let n = self.0.get();
        self.0.set(n + 1);
        n
    }
}

/// The app's connection to meniscus, for sending. Empty without meniscus.
#[derive(Default)]
pub struct Link {
    conn: RefCell<Option<gio::SocketConnection>>,
}

impl Link {
    /// Tells meniscus the next window grows out of (x, y) of window `number`.
    /// Never waits: not connected, a full socket or any error sends nothing,
    /// and the window just appears as before.
    pub fn rise(&self, number: usize, x: f64, y: f64) {
        let Some(line) = rise_line(number, x, y) else {
            return;
        };
        if let Some(conn) = self.conn.borrow().as_ref() {
            let _ = conn.socket().send(line.as_bytes(), gio::Cancellable::NONE);
        }
    }
}

/// Asks meniscus for the outlines of this app's windows and calls `on_shape`
/// with each (window number, outline) on the main loop. One connection per
/// app. On any failure or when meniscus hangs up it just stops: the chrome
/// keeps its last outline (or the inscribed circle).
pub fn connect(on_shape: impl Fn(usize, Outline) + 'static) -> Rc<Link> {
    let link = Rc::new(Link::default());
    let Some(path) = socket_path() else {
        return link;
    };
    let held = link.clone();
    glib::spawn_future_local(async move {
        let address = gio::UnixSocketAddress::new(&path);
        let Ok(conn) = gio::SocketClient::new().connect_future(&address).await else {
            return;
        };
        let ask = conn
            .output_stream()
            .write_all_future(b"shape\n", glib::Priority::DEFAULT)
            .await;
        if ask.is_err() {
            return;
        }
        conn.socket().set_blocking(false);
        *held.conn.borrow_mut() = Some(conn.clone());
        let lines = gio::DataInputStream::new(&conn.input_stream());
        while let Ok(Some(line)) = lines.read_line_utf8_future(glib::Priority::DEFAULT).await {
            if let Some((number, outline)) = parse(&line) {
                on_shape(number, outline);
            }
        }
        held.conn.borrow_mut().take();
    });
    link
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_shape_lines() {
        assert_eq!(
            parse("shape 1 300.0 200.0 2.000"),
            Some((
                1,
                Outline {
                    a: 300.,
                    b: 200.,
                    n: 2.
                }
            ))
        );
        assert_eq!(parse("0 123 1.0 2.0 3.0"), None);
        assert_eq!(parse("shape x"), None);
    }

    #[test]
    fn rise_line_format() {
        assert_eq!(
            rise_line(2, 512.04, 300.0),
            Some("rise 2 512.0 300.0\n".to_string())
        );
    }

    #[test]
    fn rise_line_fits_64_bytes() {
        let line = rise_line(usize::MAX, 1e12, 1e12).unwrap();
        assert!(line.trim_end().len() <= 64, "{line}");
        assert!(line.contains("65535.0"));
    }

    #[test]
    fn rise_line_refuses_bad_points() {
        assert_eq!(rise_line(1, f64::NAN, 1.0), None);
        assert_eq!(rise_line(1, 1.0, -1.0), None);
        assert_eq!(rise_line(1, f64::INFINITY, 1.0), None);
    }

    #[test]
    fn rise_point_adds_offsets() {
        assert_eq!(
            rise_point((100., 50.), 1.25, (0., 40.), (0., 0.)),
            (125., 102.5)
        );
    }

    #[test]
    fn numbers_count_up_and_never_repeat() {
        let n = Numbers::default();
        assert_eq!((n.take(), n.take(), n.take()), (0, 1, 2));
    }

    #[test]
    fn rise_without_meniscus_does_nothing() {
        Link::default().rise(1, 10.0, 10.0);
    }
}
