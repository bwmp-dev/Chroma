use adw::subclass::prelude::ObjectSubclassIsExt;
use chroma_overlay::selection::Tool;
use gtk::{glib, gsk};

/// The side of the square that the paths are drawn in.
const SIDE: f32 = 24.0;

mod imp {
    use std::cell::OnceCell;

    use adw::prelude::*;
    use adw::subclass::prelude::*;
    use gtk::{gdk, glib, graphene, gsk};

    #[derive(Default)]
    pub struct StrokeIcon {
        pub path: OnceCell<gsk::Path>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for StrokeIcon {
        const NAME: &'static str = "ChromaStrokeIcon";
        type Type = super::StrokeIcon;
        type Interfaces = (gdk::Paintable, gtk::SymbolicPaintable);
    }

    impl ObjectImpl for StrokeIcon {}

    impl PaintableImpl for StrokeIcon {
        fn snapshot(&self, snapshot: &gdk::Snapshot, width: f64, height: f64) {
            self.snapshot_symbolic(snapshot, width, height, &[gdk::RGBA::BLACK]);
        }
    }

    impl SymbolicPaintableImpl for StrokeIcon {
        fn snapshot_symbolic(
            &self,
            snapshot: &gdk::Snapshot,
            width: f64,
            height: f64,
            colors: &[gdk::RGBA],
        ) {
            let snapshot = snapshot
                .downcast_ref::<gtk::Snapshot>()
                .expect("GTK passes its own snapshots");
            let (Some(path), Some(color)) = (self.path.get(), colors.first()) else {
                return;
            };
            let side = width.min(height) as f32;
            snapshot.save();
            snapshot.translate(&graphene::Point::new(
                (width as f32 - side) / 2.0,
                (height as f32 - side) / 2.0,
            ));
            snapshot.scale(side / super::SIDE, side / super::SIDE);
            let stroke = gsk::Stroke::new(2.0);
            stroke.set_line_cap(gsk::LineCap::Round);
            stroke.set_line_join(gsk::LineJoin::Round);
            snapshot.append_stroke(path, &stroke, color);
            snapshot.restore();
        }
    }
}

glib::wrapper! {
    /// A Lucide icon, for what the icon theme has no icon for. It follows the text color.
    pub struct StrokeIcon(ObjectSubclass<imp::StrokeIcon>)
        @implements gtk::gdk::Paintable, gtk::SymbolicPaintable;
}

impl StrokeIcon {
    fn new(path: &str) -> Self {
        let icon: Self = glib::Object::new();
        let path = gsk::Path::parse(path).expect("the icons are valid paths");
        _ = icon.imp().path.set(path);
        icon
    }
}

const EXTERNAL_LINK: &str =
    "M15 3h6v6M10 14 21 3M18 13v6a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h6";

pub fn external_link() -> gtk::Image {
    image(EXTERNAL_LINK)
}

const MERGE: &str = "m8 6 4-4 4 4M12 2v10.3a4 4 0 0 1-1.172 2.872L4 22m16 0-5-5";

pub fn merge() -> gtk::Image {
    image(MERGE)
}

pub fn tool(tool: Tool) -> gtk::Image {
    image(path(tool))
}

fn image(path: &str) -> gtk::Image {
    let icon = StrokeIcon::new(path);
    let image = gtk::Image::from_paintable(Some(&icon));
    image.set_pixel_size(16);
    image
}

fn path(tool: Tool) -> &'static str {
    match tool {
        Tool::Move => "M12 2v20m3-3-3 3-3-3M19 9l3 3-3 3M2 12h20M5 9l-3 3 3 3M9 5l3-3 3 3",
        Tool::Pen => {
            "M21.174 6.812a1 1 0 0 0-3.986-3.987L3.842 16.174a2 2 0 0 0-.5.83l-1.321 4.352a.5.5 0 \
             0 0 .623.622l4.353-1.32a2 2 0 0 0 .83-.497zM15 5l4 4"
        }
        Tool::Line => "M5 19 19 5",
        Tool::Arrow => "M7 7h10v10M7 17 17 7",
        Tool::Box => "M5 3h14a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2z",
        Tool::Ellipse => "M2 12a10 10 0 1 0 20 0 10 10 0 1 0-20 0z",
        Tool::Highlight => {
            "M9 11l-6 6v3h9l3-3M22 12l-4.6 4.6a2 2 0 0 1-2.8 0l-5.2-5.2a2 2 0 0 1 0-2.8L14 4"
        }
        Tool::Text => "M12 4v16M4 7V5a1 1 0 0 1 1-1h14a1 1 0 0 1 1 1v2M9 20h6",
        Tool::Step => {
            "M11 5h10M11 12h10M11 19h10M4 4h1v5M4 9h2M6.5 20H3.4c0-1 2.6-1.925 2.6-3.5a1.5 1.5 0 \
             0 0-2.6-1.02"
        }
        Tool::Redact => {
            "M10.733 5.076a10.744 10.744 0 0 1 11.205 6.575 1 1 0 0 1 0 .696 10.8 10.8 0 0 1-1.444 \
             2.49M14.084 14.158a3 3 0 0 1-4.242-4.242M17.479 17.499a10.75 10.75 0 0 1-15.417-5.151 \
             1 1 0 0 1 0-.696 10.75 10.75 0 0 1 4.446-5.143M2 2l20 20"
        }
        Tool::Pixelate => {
            "M5 3h14a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2zM3 9h18M3 15h18\
             M9 3v18M15 3v18"
        }
        Tool::Crop => "M6 2v14a2 2 0 0 0 2 2h14M18 22V8a2 2 0 0 0-2-2H2",
    }
}

#[cfg(test)]
mod tests {
    use chroma_overlay::annotate::TOOLS;

    use super::*;

    #[test]
    fn every_tool_has_an_icon_within_its_square() {
        for (tool, name, _) in TOOLS {
            let path = gsk::Path::parse(path(tool)).unwrap_or_else(|_| panic!("{name}"));
            let bounds = path.bounds().unwrap();
            assert!(
                bounds.x() >= 1.0 && bounds.x() + bounds.width() <= SIDE - 1.0,
                "{name}"
            );
            assert!(
                bounds.y() >= 1.0 && bounds.y() + bounds.height() <= SIDE - 1.0,
                "{name}"
            );
        }
    }
}
