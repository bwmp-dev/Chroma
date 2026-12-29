use std::collections::HashMap;
use std::rc::Rc;

use library::config::{Choice, Field};
use library::game_list::{self, Filter};
use windows_reactor::*;

use super::super::shell::{CAPTION_SIZE, Message, SECONDARY_OPACITY, Shell};
use super::rows::{beside, caption, choice_box, error, number_box, row, switch, text};
use super::{Edit, Event, Form, Settings};
use crate::shared::settings::capture::resolution_choices;
use crate::shared::settings::games::*;

const DETECT_GLYPH: &str = "\u{E721}";
const ADD_GLYPH: &str = "\u{E710}";
const GAME_GLYPH: &str = "\u{E7FC}";
const ICON_SIZE: f64 = 24.0;

fn header(game: &GameRow) -> Grid {
    let icon: View = match &game.icon {
        Some(icon) => Image::new()
            .source_data(icon.clone())
            .width(ICON_SIZE)
            .height(ICON_SIZE)
            .into(),
        None => FontIcon::new().glyph(GAME_GLYPH).font_size(20.0).into(),
    };
    let line = |text: &str| {
        TextBlock::new()
            .text(text)
            .text_trimming(TextTrimming::CharacterEllipsis)
    };
    let small = |text: &str| {
        line(text)
            .font_size(CAPTION_SIZE)
            .opacity(SECONDARY_OPACITY)
    };
    let mut lines: Vec<View> = vec![line(&game.title).into()];
    if !game.detail.is_empty() {
        lines.push(small(&game.detail).into());
    }
    Grid::new()
        .columns([GridLength::Pixel(42.0), GridLength::STAR, GridLength::Auto])
        .min_height(60.0)
        .children((
            Border::new()
                .horizontal_alignment(HorizontalAlignment::Left)
                .vertical_alignment(VerticalAlignment::Center)
                .content(icon),
            StackPanel::new()
                .grid_column(1)
                .vertical_alignment(VerticalAlignment::Center)
                .children(lines),
            small(&status(game))
                .grid_column(2)
                .margin(Thickness::new(24.0, 0.0, 8.0, 0.0))
                .vertical_alignment(VerticalAlignment::Center),
        ))
}

fn editor(game: &GameRow, problem: Option<&str>, act: &Callback<GameAction>) -> View {
    let on = |action: fn(GameKey) -> GameAction| {
        let (act, key) = (act.clone(), game.key.clone());
        move || act.call(action(key.clone()))
    };
    let button = Button::new().horizontal_alignment(HorizontalAlignment::Right);
    let button = match game.key {
        GameKey::Added { .. } => button.content("Remove").on_click(on(GameAction::Remove)),
        GameKey::Found(_) if game.ignored => button
            .content("Stop ignoring")
            .on_click(on(|key| GameAction::Ignore(key, false))),
        GameKey::Found(_) => button
            .content("Ignore game")
            .on_click(on(|key| GameAction::Ignore(key, true))),
    };
    let first_line = |start: View| {
        Grid::new()
            .columns([GridLength::STAR, GridLength::Auto])
            .column_spacing(24.0)
            .children((
                Border::new()
                    .vertical_alignment(VerticalAlignment::Center)
                    .content(start),
                button.grid_column(1),
            ))
    };
    if game.ignored {
        let note = caption("This game can still appear in monitor recordings.");
        return first_line(note.into()).into();
    }
    let (change, key) = (act.clone(), game.key.clone());
    let custom = switch(
        &format!("Custom quality for {}", game.title),
        game.quality.is_some(),
        Some("Custom quality"),
        true,
        Callback::new(move |on| change.call(GameAction::Customize(key.clone(), on))),
    );
    let mut lines: Vec<View> = vec![first_line(custom.into()).into()];
    if let Some(quality) = &game.quality {
        let name = |setting: &str| format!("{setting} for {}", game.title);
        let typed = |action: fn(GameKey, String) -> GameAction| {
            let (act, key) = (act.clone(), game.key.clone());
            Callback::new(move |text| act.call(action(key.clone(), text)))
        };
        let (change, key) = (act.clone(), game.key.clone());
        lines.push(
            beside(vec![
                number_box(
                    &format!("{} in fps", name(Field::FrameRate.label())),
                    &quality.frame_rate,
                    "fps",
                    typed(GameAction::FrameRate),
                )
                .into(),
                number_box(
                    &format!("{} in kbps", name(Field::Bitrate.label())),
                    &quality.bitrate,
                    "kbps",
                    typed(GameAction::Bitrate),
                )
                .into(),
                choice_box(
                    &name(Field::Resolution.label()),
                    resolution_choices(quality.resolution),
                    quality.resolution,
                    Callback::new(move |height| {
                        change.call(GameAction::Resolution(key.clone(), height));
                    }),
                )
                .into(),
            ])
            .spacing(16.0)
            .into(),
        );
        lines.extend(problem.map(|problem| error(problem).into()));
        lines.push(
            caption(
                "Switching to a different quality than the monitor restarts the replay buffer.",
            )
            .into(),
        );
    }
    StackPanel::new().spacing(12.0).children(lines).into()
}

fn game_view(game: &GameRow, problem: Option<&str>, act: &Callback<GameAction>) -> View {
    let (expand, key) = (act.clone(), game.key.clone());
    let content = if game.expanded {
        editor(game, problem, act)
    } else {
        StackPanel::new().into()
    };
    Expander::new()
        .automation_name(&game.title)
        .automation_help_text(status(game))
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .horizontal_content_alignment(HorizontalAlignment::Stretch)
        .header(header(game))
        .content(content)
        .is_expanded(game.expanded)
        .on_is_expanded_changed(move |on: bool| expand.call(GameAction::Expand(key.clone(), on)))
        .into()
}

fn list(settings: &Settings, act: Callback<GameAction>) -> View {
    let games = &settings.games;
    if games.rows.is_empty() {
        return text(games.empty_text())
            .opacity(SECONDARY_OPACITY)
            .margin(Thickness::new(0.0, 16.0, 0.0, 0.0))
            .automation_live_setting(AutomationLiveSetting::Polite)
            .into();
    }
    let problem = settings.problem(Field::Games).filter(|problem| {
        let expanded = games.expanded.as_ref();
        expanded.is_some_and(|expanded| games.has_error(expanded, problem))
    });
    let rows = games.rows.iter().map(|row| match row {
        ListRow::Heading(heading) => {
            let view = TextBlock::new()
                .text(heading)
                .font_weight(FontWeight::SEMI_BOLD)
                .automation_heading_level(AutomationHeadingLevel::Level2)
                .margin(Thickness::new(0.0, 16.0, 0.0, 4.0));
            keyed(*heading, view)
        }
        ListRow::Game(game) => keyed(format!("{:?}", game.key), game_view(game, problem, &act)),
    });
    let more = (games.more > 0).then(|| {
        let act = act.clone();
        let button = Button::new()
            .content(format!("Show more ({} left)", games.more))
            .margin(Thickness::new(0.0, 8.0, 0.0, 0.0))
            .on_click(move || act.call(GameAction::ShowMore));
        keyed("more", button)
    });
    StackPanel::new()
        .spacing(4.0)
        .keyed_children(rows.chain(more).collect::<Vec<_>>())
        .into()
}

fn add_button(settings: &Settings, act: &Callback<GameAction>) -> View {
    let choices = game_list::addable(&settings.windows, &settings.games.list);
    let button = DropDownButton::new()
        .content("Add game")
        .is_enabled(!choices.is_empty());
    let items = choices
        .iter()
        .map(|choice| MenuItem::item(choice.value.to_string(), choice.title.as_str()));
    let targets: HashMap<_, _> = choices
        .iter()
        .map(|choice| {
            let target = settings.windows[choice.value].target.clone();
            (choice.value.to_string(), target)
        })
        .collect();
    let act = act.clone();
    button.menu(Menu::new(items.collect::<Vec<_>>(), move |key: Key| {
        if let Some(target) = key.as_str().and_then(|key| targets.get(key)) {
            act.call(GameAction::Add(target.clone()));
        }
    }))
}

fn search_bar(settings: &Settings, act: &Callback<GameAction>) -> View {
    let games = &settings.games;
    let [all, custom, ignored] = game_list::counts(&games.list);
    let filters = [
        (Filter::All, format!("All ({all})")),
        (Filter::Custom, format!("Custom ({custom})")),
        (Filter::Ignored, format!("Ignored ({ignored})")),
    ];
    let filters = filters.map(|(value, title)| Choice { value, title });
    let (search, filter) = (act.clone(), act.clone());
    Grid::new()
        .columns([GridLength::STAR, GridLength::Auto])
        .column_spacing(8.0)
        .margin(Thickness::new(0.0, 16.0, 0.0, 0.0))
        .children((
            AutoSuggestBox::new()
                .automation_name("Search games")
                .placeholder_text("Search by title or executable")
                .query_icon(Symbol::Find)
                .text(&games.search)
                .on_text_changed(move |text: Rc<str>| {
                    search.call(GameAction::Search(text.to_string()));
                }),
            choice_box(
                "Show games",
                filters.into(),
                games.filter,
                Callback::new(move |value| filter.call(GameAction::Filter(value))),
            )
            .grid_column(1),
        ))
        .into()
}

pub fn rows(settings: &Settings, form: &Form, context: &ViewContext<Shell>) -> Vec<View> {
    let act = context.callback(|action| Message::Settings(Event::Game(action)));
    let games = &settings.games;
    let refresh = act.clone();
    let apps = match &settings.windows_note {
        Some(note) => note,
        None => "Pick one of your open apps.",
    };
    let mut rows = vec![
        row(
            DETECT_GLYPH,
            "Auto-detect games",
            if form.auto_detect {
                "Finds supported games on this PC and records them while they run."
            } else {
                "Only games you add or customize are followed. Your library is kept."
            },
            None,
            switch(
                "Auto-detect games",
                form.auto_detect,
                None,
                true,
                context.callback(|on| Message::Settings(Event::Edit(Edit::AutoDetect(on)))),
            ),
        ),
        row(
            ADD_GLYPH,
            "Add a game",
            apps,
            None,
            beside(vec![
                Button::new()
                    .automation_name("Refresh apps and games")
                    .content("Refresh")
                    .is_enabled(!games.scanning)
                    .on_click(move || refresh.call(GameAction::Refresh))
                    .into(),
                add_button(settings, &act),
            ]),
        ),
        search_bar(settings, &act),
    ];
    rows.extend(games.note.map(|note| caption(note).into()));
    if games.scanning && !games.rows.is_empty() {
        rows.push(caption("Finding installed games…").into());
    }
    rows.push(list(settings, act));
    rows
}
