use std::cell::OnceCell;

use adw::prelude::*;
use gtk::glib;

const ALL_GAMES: &str = "All Games";

/// Chooses the game whose clips are shown.
pub struct GameFilter {
    list: gtk::DropDown,
    names: gtk::StringList,
    on_select: OnceCell<glib::SignalHandlerId>,
}

impl GameFilter {
    pub fn new() -> Self {
        let names = gtk::StringList::new(&[ALL_GAMES]);
        let list = gtk::DropDown::builder()
            .model(&names)
            .tooltip_text("Game")
            .visible(false)
            .build();
        // Like the other buttons of a header bar, which the theme makes flat itself.
        if let Some(button) = list.first_child() {
            button.add_css_class("flat");
        }
        // Only the button has to be short.
        list.set_list_factory(list.factory().as_ref());
        let button = gtk::SignalListItemFactory::new();
        button.connect_setup(|_, item| {
            let label = gtk::Label::builder()
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .max_width_chars(16)
                .build();
            if let Some(item) = item.downcast_ref::<gtk::ListItem>() {
                item.set_child(Some(&label));
            }
        });
        button.connect_bind(|_, item| {
            if let Some(item) = item.downcast_ref::<gtk::ListItem>()
                && let Some(name) = item.item().and_downcast::<gtk::StringObject>()
                && let Some(label) = item.child().and_downcast::<gtk::Label>()
            {
                label.set_label(&name.string());
            }
        });
        list.set_factory(Some(&button));
        list.update_property(&[gtk::accessible::Property::Label("Game")]);
        Self {
            list,
            names,
            on_select: OnceCell::new(),
        }
    }

    pub fn widget(&self) -> &gtk::DropDown {
        &self.list
    }

    pub fn connect_select(&self, select: impl Fn(Option<String>) + 'static) {
        let names = self.names.clone();
        let handler = self.list.connect_selected_notify(move |list| {
            let game = Some(list.selected()).filter(|index| *index > 0);
            select(game.and_then(|index| names.string(index)).map(Into::into));
        });
        _ = self.on_select.set(handler);
    }

    pub fn show(&self, games: &[String], game: Option<&str>) {
        let shown = (1..self.names.n_items()).filter_map(|index| self.names.string(index));
        let same = shown.eq(games.iter().map(String::as_str));
        let selected = games.iter().position(|other| Some(other.as_str()) == game);
        let selected = selected.map_or(0, |index| index as u32 + 1);
        if same && self.list.selected() == selected {
            return;
        }
        if let Some(handler) = self.on_select.get() {
            self.list.block_signal(handler);
        }
        if !same {
            let games: Vec<_> = games.iter().map(String::as_str).collect();
            self.names.splice(1, self.names.n_items() - 1, &games);
        }
        self.list.set_selected(selected);
        if let Some(handler) = self.on_select.get() {
            self.list.unblock_signal(handler);
        }
    }
}
