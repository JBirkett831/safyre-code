//! Puts a drop's widgets where `layout` says, inside meniscus's outline.
//!
//! [`Place`] is a container whose children go wherever its placer says for
//! the current size and outline; a child the placer leaves out is hidden.
//! [`number`] numbers top-level windows as meniscus does and routes its
//! `shape` lines (see `shape.rs`) to them.

use crate::layout::{Outline, Rect, outline_for};
use crate::shape::{self, Link, Numbers};
use gtk::glib;
use gtk::graphene;
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

type OnShape = Rc<dyn Fn(Outline)>;

thread_local! {
    static NUMBERS: Numbers = Numbers::default();
    static LINK: RefCell<Option<Rc<Link>>> = const { RefCell::new(None) };
    static WATCH: RefCell<HashMap<usize, OnShape>> = RefCell::new(HashMap::new());
}

/// Number a top-level window (one without a parent) as meniscus does. Call it
/// once per window, just before its first `present`. `on_shape` gets each
/// outline meniscus sends for it; nothing comes without meniscus.
pub fn number(on_shape: impl Fn(Outline) + 'static) -> usize {
    LINK.with(|l| {
        if l.borrow().is_none() {
            let link = shape::connect(|n, o| {
                let f = WATCH.with(|w| w.borrow().get(&n).cloned());
                if let Some(f) = f {
                    f(o);
                }
            });
            *l.borrow_mut() = Some(link);
        }
    });
    let n = NUMBERS.with(Numbers::take);
    WATCH.with(|w| w.borrow_mut().insert(n, Rc::new(on_shape)));
    n
}

/// A numbered window closed: its outline is no longer wanted.
pub fn forget(number: usize) {
    WATCH.with(|w| w.borrow_mut().remove(&number));
}

/// Number `window` and lay `place` out for its outline from then on; the
/// number is forgotten when the window goes. Call just before the first
/// `present`.
pub fn follow(window: &gtk::Window, place: &Place) {
    let p = place.downgrade();
    let n = number(move |o| {
        if let Some(p) = p.upgrade() {
            p.set_outline(o);
        }
    });
    window.connect_destroy(move |_| forget(n));
}

/// Where children go for a (width, height, outline): those left out are hidden.
pub type Placer = dyn Fn(f64, f64, Outline) -> Vec<(gtk::Widget, Rect)>;

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct Place {
        pub(super) placer: RefCell<Option<Box<Placer>>>,
        pub(super) outline: Cell<Option<Outline>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Place {
        const NAME: &'static str = "SafyreCodePlace";
        type Type = super::Place;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for Place {
        fn dispose(&self) {
            while let Some(c) = self.obj().first_child() {
                c.unparent();
            }
        }
    }

    impl WidgetImpl for Place {
        // The window may get as small as meniscus lets it; the layout gives way.
        fn measure(&self, _: gtk::Orientation, _: i32) -> (i32, i32, i32, i32) {
            (0, 0, -1, -1)
        }

        fn size_allocate(&self, width: i32, height: i32, _baseline: i32) {
            let obj = self.obj();
            let (w, h) = (f64::from(width), f64::from(height));
            let o = outline_for(self.outline.get(), w, h);
            let placed = match self.placer.borrow().as_ref() {
                Some(f) => f(w, h, o),
                None => Vec::new(),
            };
            let mut c = obj.first_child();
            while let Some(child) = c {
                c = child.next_sibling();
                // A popover (a menu parented on this) places itself: it is
                // never hidden here, and it gets its allocation from present().
                if let Some(pop) = child.downcast_ref::<gtk::Popover>() {
                    if pop.should_layout() {
                        pop.present();
                    }
                    continue;
                }
                if !child.should_layout() {
                    continue;
                }
                let rect = placed.iter().rev().find(|(x, _)| *x == child).map(|(_, r)| *r);
                let Some(r) = rect.and_then(pixels) else {
                    if child.is_child_visible() {
                        child.set_child_visible(false);
                    }
                    continue;
                };
                if !child.is_child_visible() {
                    child.set_child_visible(true);
                }
                // GTK wants a measure before every allocation. A child given
                // less than its minimum is cut at its own edge (overflow
                // hidden), never drawn past it.
                let (min_w, ..) = child.measure(gtk::Orientation::Horizontal, -1);
                let _ = child.measure(gtk::Orientation::Vertical, r.2.max(min_w));
                let at = gtk::gsk::Transform::new().translate(&graphene::Point::new(r.0 as f32, r.1 as f32));
                child.allocate(r.2, r.3, -1, Some(at));
            }
        }
    }
}

/// A rect in whole pixels, inside the given one (never past its edges).
fn pixels(r: Rect) -> Option<(i32, i32, i32, i32)> {
    if !(r.x.is_finite() && r.y.is_finite() && r.w.is_finite() && r.h.is_finite()) {
        return None;
    }
    let (x0, y0) = (r.x.ceil(), r.y.ceil());
    let (x1, y1) = ((r.x + r.w).floor(), (r.y + r.h).floor());
    (x1 > x0 && y1 > y0).then_some((x0 as i32, y0 as i32, (x1 - x0) as i32, (y1 - y0) as i32))
}

glib::wrapper! {
    /// Children placed by a placer inside the drop's outline.
    pub struct Place(ObjectSubclass<imp::Place>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Place {
    pub fn new(placer: impl Fn(f64, f64, Outline) -> Vec<(gtk::Widget, Rect)> + 'static) -> Place {
        let p: Place = glib::Object::new();
        p.set_placer(placer);
        p
    }

    pub fn set_placer(&self, placer: impl Fn(f64, f64, Outline) -> Vec<(gtk::Widget, Rect)> + 'static) {
        *self.imp().placer.borrow_mut() = Some(Box::new(placer));
        self.queue_allocate();
    }

    /// Add a child (it shows only where the placer puts it). Later children
    /// draw over earlier ones.
    pub fn add(&self, child: &impl IsA<gtk::Widget>) {
        child.set_parent(self);
    }

    pub fn remove(&self, child: &impl IsA<gtk::Widget>) {
        if child.parent().as_ref() == Some(self.upcast_ref()) {
            child.unparent();
        }
    }

    /// meniscus's outline for this drop (until one comes: the inscribed circle).
    pub fn set_outline(&self, o: Outline) {
        if self.imp().outline.get() != Some(o) {
            self.imp().outline.set(Some(o));
            self.queue_allocate();
        }
    }

    pub fn outline(&self) -> Option<Outline> {
        self.imp().outline.get()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pixels_stay_inside() {
        let r = Rect { x: 10.4, y: 20.6, w: 100.3, h: 50.2 };
        assert_eq!(pixels(r), Some((11, 21, 99, 49)));
        assert_eq!(pixels(Rect { x: 0.0, y: 0.0, w: 0.5, h: 10.0 }), None);
        assert_eq!(pixels(Rect { x: f64::NAN, y: 0.0, w: 5.0, h: 5.0 }), None);
    }
}
