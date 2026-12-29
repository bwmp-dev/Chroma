use std::collections::HashMap;

use protocol::{SourceChoice, WindowTarget};
use windows_reactor::*;

use super::shell::{Message, Shell};

pub use crate::shared::source::*;

const MAX_WIDTH: f64 = 220.0;

impl Source {
    pub fn button(
        &self,
        current: &SourceChoice,
        games: &[WindowTarget],
        context: &ViewContext<Shell>,
    ) -> View {
        let mut items = Vec::new();
        let mut choices = HashMap::new();
        for (index, entry) in entries(games, &self.windows).into_iter().enumerate() {
            let key = index.to_string();
            match entry {
                Entry::Choice(label, choice) => {
                    choices.insert(key.clone(), choice);
                    items.push(MenuItem::item(key, label));
                }
                Entry::Heading(label) => {
                    items.push(MenuItem::separator(format!("before {key}")));
                    items.push(MenuItem::disabled(key, label));
                }
            }
        }
        let menu = Menu::new(
            items,
            context.callback(move |key: Key| {
                let choice = key.as_str().and_then(|key| choices.get(key));
                Message::PickSource(choice.expect("the menu only offers choices").clone())
            }),
        );
        let label = match self.shown(current) {
            SourceChoice::Auto => "Auto",
            SourceChoice::Monitor => "Monitor",
            SourceChoice::Window(target) => &target.title,
        };
        let button = DropDownButton::new()
            .automation_name(format!("Choose what to record: {label}"))
            .max_width(MAX_WIDTH)
            .content(
                TextBlock::new()
                    .text(label)
                    .text_trimming(TextTrimming::CharacterEllipsis),
            )
            .menu(menu);
        // DropDownButton doesn't tell when its menu opens, but the menu takes the focus from it.
        Border::new()
            .on_pointer_entered(context.callback(|_| Message::HoldSources(false)))
            .on_got_focus(context.callback(|_| Message::HoldSources(false)))
            .on_lost_focus(context.callback(|_| Message::HoldSources(true)))
            .content(button)
            .into()
    }
}
