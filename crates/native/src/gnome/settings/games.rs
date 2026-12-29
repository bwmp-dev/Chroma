use library::config::{Choice, Field};
use library::game_list::{self, Filter};
use library::platform::capture_picker;

use super::rows::{
    self, Group, Picture, Row, button, choice, field, group, label, menu, note, number, row,
    spinner, switch,
};
use crate::shared::settings::capture::resolution_choices;
use crate::shared::settings::games::*;
use crate::shared::settings::{Edit, Event, Form, Settings};

fn game_rows(game: &GameRow, problem: Option<&str>) -> Vec<Row> {
    let on = |action: fn(GameKey) -> GameAction| {
        let key = game.key.clone();
        move || Event::Game(action(key.clone()))
    };
    let key = |part: &str| format!("{part} {:?}", game.key);
    let picture = match &game.icon {
        Some(icon) => Picture::Texture(icon.clone()),
        None => Picture::Icon("input-gaming-symbolic"),
    };
    let (open, expanded) = (game.key.clone(), game.expanded);
    let mut header = row(&game.title, &game.detail)
        .key(key("game"))
        .picture(picture)
        .with(label(status(game)))
        .opens(move || Event::Game(GameAction::Expand(open.clone(), !expanded)));
    header.expanded = Some(expanded);
    let mut rows = vec![header];
    if !expanded {
        return rows;
    }
    if game.ignored {
        rows.push(
            row(
                "Ignored",
                "This game can still appear in monitor recordings.",
            )
            .key(key("ignored"))
            .inset()
            .with(button(
                "Stop Ignoring",
                on(|key| GameAction::Ignore(key, false)),
            )),
        );
        return rows;
    }
    let custom = game.key.clone();
    rows.push(
        row(
            "Custom Quality",
            "Switching to a different quality than the monitor restarts the replay buffer.",
        )
        .key(key("custom"))
        .inset()
        .with(switch(game.quality.is_some(), move |on| {
            Event::Game(GameAction::Customize(custom.clone(), on))
        })),
    );
    if let Some(quality) = &game.quality {
        let typed = |action: fn(GameKey, String) -> GameAction| {
            let key = game.key.clone();
            move |text| Event::Game(action(key.clone(), text))
        };
        let resolution = game.key.clone();
        rows.extend([
            row("Frame Rate", "")
                .key(key("frame rate"))
                .inset()
                .problem(problem.filter(|text| text.starts_with("Game frame rate")))
                .with(number(
                    &quality.frame_rate,
                    "fps",
                    typed(GameAction::FrameRate),
                )),
            row("Bitrate", "")
                .key(key("bitrate"))
                .inset()
                .problem(problem.filter(|text| text.starts_with("Game bitrate")))
                .with(number(&quality.bitrate, "kbps", typed(GameAction::Bitrate))),
            row("Output Resolution", "")
                .key(key("resolution"))
                .inset()
                .problem(problem.filter(|text| text.starts_with("Game output height")))
                .with(choice(
                    resolution_choices(quality.resolution),
                    &quality.resolution,
                    move |height| Event::Game(GameAction::Resolution(resolution.clone(), height)),
                )),
        ]);
    }
    rows.push(match game.key {
        GameKey::Added { .. } => row("Remove Game", "")
            .key(key("remove"))
            .inset()
            .with(button("Remove", on(GameAction::Remove))),
        GameKey::Found(_) => row("Ignore Game", "")
            .key(key("ignore"))
            .inset()
            .with(button("Ignore", on(|key| GameAction::Ignore(key, true)))),
    });
    rows
}

fn search_row(settings: &Settings) -> Row {
    let games = &settings.games;
    let [all, custom, ignored] = game_list::counts(&games.list);
    let filters = [
        (Filter::All, format!("All ({all})")),
        (Filter::Custom, format!("Custom ({custom})")),
        (Filter::Ignored, format!("Ignored ({ignored})")),
    ];
    let filters = filters.map(|(value, title)| Choice { value, title });
    row("", "")
        .key("search")
        .with(
            field(rows::Field::Search, &games.search, "Search Games", |text| {
                Event::Game(GameAction::Search(text))
            })
            .named("Search Games by Title or Executable"),
        )
        .with(
            choice(filters.into(), &games.filter, |filter| {
                Event::Game(GameAction::Filter(filter))
            })
            .named("Show Games"),
        )
}

/// The headings of the list, which are the titles of its groups.
const HEADINGS: [&str; 2] = ["Changed by you", "Detected"];

fn list(settings: &Settings) -> [Group; 2] {
    let games = &settings.games;
    let problem = settings.problem(Field::Games).filter(|problem| {
        let expanded = games.expanded.as_ref();
        expanded.is_some_and(|expanded| games.has_error(expanded, problem))
    });
    let mut groups = HEADINGS.map(|_| Group::default());
    let mut current = 0;
    for listed in &games.rows {
        match listed {
            ListRow::Heading(heading) => {
                current = usize::from(*heading == HEADINGS[1]);
                groups[current].title = if current == 0 {
                    "Changed by You"
                } else {
                    "Detected"
                };
            }
            ListRow::Game(game) => groups[current].rows.extend(game_rows(game, problem)),
        }
    }
    groups
}

pub fn groups(settings: &Settings, form: &Form) -> Vec<Group> {
    if capture_picker() {
        return vec![note(
            "Choose the monitor or window to record next to Save Clip in the library. Switching to \
             your games automatically needs an X11 session.",
        )];
    }
    let games = &settings.games;
    let apps = match &settings.windows_note {
        Some(note) => note,
        None => "Pick one of your open apps.",
    };
    let choices = game_list::addable(&settings.windows, &games.list);
    let (titles, targets): (Vec<_>, Vec<_>) = choices
        .into_iter()
        .map(|choice| (choice.title, settings.windows[choice.value].target.clone()))
        .unzip();
    let add = menu("Add Game", titles, move |index| {
        let target = targets.get(index)?.clone();
        Some(Event::Game(GameAction::Add(target)))
    });
    let can_add = !game_list::addable(&settings.windows, &games.list).is_empty();
    let mut result = vec![
        group(
            "",
            vec![
                row(
                    "Auto-Detect Games",
                    if form.auto_detect {
                        "Finds supported games on this PC and records them while they run."
                    } else {
                        "Only games you add or customize are followed. Your library is kept."
                    },
                )
                .with(switch(form.auto_detect, |on| {
                    Event::Edit(Edit::AutoDetect(on))
                })),
                row("Add a Game", apps)
                    .with(spinner("Finding installed games", games.scanning))
                    .with(
                        button("Refresh", || Event::Game(GameAction::Refresh))
                            .named("Refresh Apps and Games")
                            .enabled(!games.scanning),
                    )
                    .with(add.enabled(can_add)),
            ],
        ),
        group("", vec![search_row(settings)]),
    ];
    let empty = games.rows.is_empty().then(|| games.empty_text());
    let notes = games.note.into_iter().chain(empty);
    result.push(note(notes.collect::<Vec<_>>().join("\n")));
    result.extend(list(settings));
    let more = (games.more > 0).then(|| {
        row(format!("{} More Games", games.more), "")
            .key("more")
            .with(button("Show More", || Event::Game(GameAction::ShowMore)))
    });
    result.push(group("", more.into_iter().collect()));
    result
}
