use adw::prelude::*;
use adw::subclass::prelude::ObjectSubclassIsExt;
use gtk::glib;

mod imp {
    use std::cell::OnceCell;

    use adw::prelude::*;
    use adw::subclass::prelude::*;
    use gtk::glib;

    #[derive(Default)]
    pub struct Preview {
        pub children: OnceCell<[gtk::Widget; 4]>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Preview {
        const NAME: &'static str = "ChromaPreview";
        type Type = super::Preview;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for Preview {
        fn dispose(&self) {
            for child in self.children.get().into_iter().flatten() {
                child.unparent();
            }
        }
    }

    impl WidgetImpl for Preview {
        fn request_mode(&self) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::HeightForWidth
        }

        fn measure(&self, orientation: gtk::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            if orientation == gtk::Orientation::Horizontal {
                return (0, 0, -1, -1);
            }
            let height = for_size.max(0) * 9 / 16;
            (height, height, -1, -1)
        }

        fn size_allocate(&self, width: i32, height: i32, _: i32) {
            for child in self.children.get().into_iter().flatten() {
                // A widget has to be measured before it is given a size.
                child.measure(gtk::Orientation::Horizontal, -1);
                child.allocate(width, height, -1, None);
            }
        }
    }

    pub struct Grid {
        pub menu: gtk::PopoverMenu,
        pub on_tab: OnceCell<Box<dyn Fn(bool) -> bool>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Grid {
        const NAME: &'static str = "ChromaGrid";
        type Type = super::Grid;
        type ParentType = adw::Bin;

        fn new() -> Self {
            let menu = gtk::PopoverMenu::from_model(None::<&gtk::gio::MenuModel>);
            menu.set_has_arrow(false);
            menu.set_halign(gtk::Align::Start);
            Self {
                menu,
                on_tab: OnceCell::new(),
            }
        }
    }

    impl ObjectImpl for Grid {
        fn constructed(&self) {
            self.parent_constructed();
            self.menu.set_parent(&*self.obj());
        }

        fn dispose(&self) {
            self.menu.unparent();
        }
    }

    impl WidgetImpl for Grid {
        fn focus(&self, direction: gtk::DirectionType) -> bool {
            let forward = match direction {
                gtk::DirectionType::TabForward => true,
                gtk::DirectionType::TabBackward => false,
                _ => return self.parent_focus(direction),
            };
            self.on_tab.get().is_some_and(|on_tab| on_tab(forward))
        }
    }

    impl BinImpl for Grid {}
}

glib::wrapper! {
    /// A picture over its placeholder and under what plays over it, always 16:9.
    pub struct Preview(ObjectSubclass<imp::Preview>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Preview {
    pub fn new(
        placeholder: &gtk::Image,
        picture: &gtk::Picture,
        playing: &gtk::Picture,
        progress: &gtk::ProgressBar,
    ) -> Self {
        let preview: Self = glib::Object::new();
        let children: [gtk::Widget; 4] = [
            placeholder.clone().upcast(),
            picture.clone().upcast(),
            playing.clone().upcast(),
            progress.clone().upcast(),
        ];
        for child in &children {
            child.set_parent(&preview);
        }
        _ = preview.imp().children.set(children);
        preview
    }
}

glib::wrapper! {
    /// Holds the list, and the menu of its cards.
    pub struct Grid(ObjectSubclass<imp::Grid>)
        @extends adw::Bin, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Grid {
    pub fn new(child: &gtk::ScrolledWindow) -> Self {
        glib::Object::builder().property("child", child).build()
    }

    /// Belongs to no card, so it stays open for its clip while the cards change.
    pub fn menu(&self) -> &gtk::PopoverMenu {
        &self.imp().menu
    }

    pub fn connect_tab(&self, on_tab: impl Fn(bool) -> bool + 'static) {
        _ = self.imp().on_tab.set(Box::new(on_tab));
    }
}
