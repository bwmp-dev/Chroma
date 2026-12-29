use std::path::PathBuf;
use std::rc::Rc;

use library::clips;
use library::platform;
use windows_reactor::*;

use super::card::CardAction;
use super::keys::{self, Command, Focus};
use super::shell::{self, Message, PAGE_MARGIN, SECONDARY_OPACITY, Shell};
use super::surface::{Surface, SurfaceInput};
use super::timeline::{Timeline, TimelineInput};
use crate::shared::annotate::Drawing;

pub use crate::shared::details::*;
use crate::shared::share::{Progress, Target};

/// What takes the keyboard focus on the page.
#[derive(Default)]
pub struct Elements {
    pub play_button: ElementRef<Button>,
    pub picture: ElementRef<Border>,
}

const PLAY_GLYPH: &str = "\u{E768}";
const PAUSE_GLYPH: &str = "\u{E769}";

impl Details {
    /// What a command does to the clip's file.
    pub fn action(&self, command: Command) -> Option<CardAction> {
        let action = match command {
            Command::Rename => CardAction::Rename,
            Command::Delete => CardAction::Delete,
            _ => return None,
        };
        Some(action(self.path()?.into()))
    }

    /// The heading and the content below it. None if no clip is open.
    pub fn view(
        &self,
        elements: &Elements,
        favorite: bool,
        context: &mut ViewContext<Shell>,
    ) -> Option<(View, View)> {
        let open = self.open.as_ref();
        let target = open.map(|open| {
            let typing = open.drawing.as_ref().map(Drawing::is_typing);
            let takes_focus = open.edit.is_some() || typing == Some(true);
            (self.opened, open.has_player(), takes_focus, typing)
        });
        let (play_button, picture) = (elements.play_button.clone(), elements.picture.clone());
        context.use_effect("details focus", target, move || {
            _ = match target? {
                // The trim strip and the text box take the focus themselves.
                (_, _, true, _) => return None,
                (_, true, ..) => play_button.request_focus(),
                (_, false, ..) => picture.request_focus(),
            };
            None
        });
        let open = open?;
        Some((
            open.heading(favorite, context),
            open.content(&elements.play_button, &elements.picture, context),
        ))
    }
}

impl Open {
    fn heading(&self, favorite: bool, context: &ViewContext<Shell>) -> View {
        let act = |action: fn(PathBuf) -> CardAction| {
            let path = self.clip.path.clone();
            context.callback(move |()| shell::card_message(action(path.clone())))
        };
        let button = |label: &str, icon, action| {
            AppBarButton::new()
                .label(label)
                .icon(icon)
                .on_click(act(action))
        };
        let (favorite_label, favorite_icon) = if favorite {
            ("Remove from favorites", Symbol::SolidStar)
        } else {
            ("Add to favorites", Symbol::OutlineStar)
        };
        let mut primary = vec![
            button(favorite_label, favorite_icon, CardAction::Favorite),
            AppBarButton::new()
                .label("Copy")
                .icon(Symbol::Copy)
                .is_enabled(self.can_copy())
                .on_click(context.callback(|()| Message::Details(Event::Copy))),
        ];
        let screenshot = self.clip.screenshot();
        if self.has_player() || screenshot {
            let can_edit = if screenshot {
                self.can_draw()
            } else {
                self.info.is_some() && self.edit.is_none()
            };
            primary.push(
                AppBarButton::new()
                    .label("Edit")
                    .icon(Symbol::Edit)
                    .is_enabled(can_edit)
                    .on_click(context.callback(|()| Message::Details(Event::Edit(true)))),
            );
        }
        let mut secondary = vec![
            button("Rename", Symbol::Rename, CardAction::Rename),
            button(platform::REVEAL_LABEL, Symbol::Folder, CardAction::Reveal),
            button(
                "Open in default app",
                Symbol::OpenFile,
                CardAction::OpenInApp,
            ),
            button("Delete", Symbol::Delete, CardAction::Delete),
        ];
        if screenshot {
            secondary.push(
                AppBarButton::new()
                    .label("Save as…")
                    .icon(Symbol::Save)
                    .is_enabled(self.can_output())
                    .on_click(context.callback(|()| Message::Details(Event::SaveAs))),
            );
        }
        secondary.extend(self.missing_tracks().into_iter().map(|game| {
            let track = if game { "game" } else { "microphone" };
            AppBarButton::new()
                .label(format!("Restore {track} track"))
                .icon(Symbol::Undo)
                .is_enabled(self.can_restore(game))
                .on_click(context.callback(move |()| Message::Details(Event::Restore(game))))
        }));
        let views = |buttons: Vec<AppBarButton>| buttons.into_iter().map(View::from);
        let bar = CommandBar::new()
            .primary_commands(views(primary).collect::<Vec<_>>())
            .secondary_commands(views(secondary).collect::<Vec<_>>());
        let share =
            (self.has_player() || screenshot).then(|| keyed("share", self.share_button(context)));
        let commands = StackPanel::new()
            .vertical_alignment(VerticalAlignment::Top)
            .orientation(Orientation::Horizontal)
            .spacing(8.0)
            .keyed_children(share.into_iter().chain([keyed("bar", bar)]));
        Grid::new()
            .columns([GridLength::STAR, GridLength::Auto])
            .column_spacing(16.0)
            .children((
                StackPanel::new().children((
                    shell::title(&self.clip.display_title())
                        .text_trimming(TextTrimming::CharacterEllipsis),
                    TextBlock::new()
                        .text(self.details())
                        .opacity(SECONDARY_OPACITY)
                        .text_trimming(TextTrimming::CharacterEllipsis),
                )),
                Border::new()
                    .grid_column(1)
                    .on_preview_key_down(on_key(Focus::Commands, context))
                    .content(commands),
            ))
            .into()
    }

    fn share_button(&self, context: &ViewContext<Shell>) -> View {
        let targets = if self.clip.screenshot() {
            &Target::SCREENSHOT[..]
        } else {
            &Target::ALL
        };
        let items = targets
            .iter()
            .map(|target| MenuItem::item(target.label(), target.label()))
            .collect::<Vec<_>>();
        let menu = Menu::new(
            items,
            context.callback(|key: Key| {
                let target = Target::ALL
                    .into_iter()
                    .find(|target| key.as_str() == Some(&target.label()))
                    .expect("the menu only offers targets");
                Message::Details(Event::Share(target))
            }),
        );
        DropDownButton::new()
            .content("Share")
            .is_enabled(self.can_share())
            .vertical_alignment(VerticalAlignment::Center)
            .menu(menu)
    }

    fn content(
        &self,
        play_button: &ElementRef<Button>,
        picture: &ElementRef<Border>,
        context: &ViewContext<Shell>,
    ) -> View {
        let kind = if self.clip.screenshot() {
            "Screenshot"
        } else {
            "Video"
        };
        let name = format!("{kind} {}", self.clip.display_title());
        let drawn = self.drawing.as_ref().map(|drawing| &drawing.image);
        let image = drawn.or(self.image.as_ref()).cloned();
        let surface = View::component::<Surface>(SurfaceInput {
            image: image.filter(|_| self.problem.is_none()),
            fill: false,
            name: name.clone(),
        });
        let mut layers = vec![keyed("picture", surface)];
        if let Some(problem) = &self.problem {
            let text = TextBlock::new()
                .text(problem)
                .max_width(480.0)
                .text_wrapping(TextWrapping::Wrap)
                .text_alignment(TextAlignment::Center)
                .horizontal_alignment(HorizontalAlignment::Center)
                .vertical_alignment(VerticalAlignment::Center)
                .automation_live_setting(AutomationLiveSetting::Assertive);
            layers.push(keyed("problem", text));
        } else if self.image.is_none() {
            layers.push(keyed("loading", ProgressRing::new()));
        } else if let Some(drawing) = &self.drawing {
            layers.push(keyed("canvas", drawing.canvas(!self.busy, context)));
        }
        let focus = match self.drawing.as_ref().map(Drawing::is_typing) {
            None => Focus::Player,
            Some(false) => Focus::Drawing,
            Some(true) => Focus::Text,
        };
        // Without a player the picture takes the keyboard focus, so the page's keys still work.
        let mut focusable = Border::new()
            .element_ref(picture)
            .is_tab_stop(!self.has_player())
            .on_preview_key_down(on_key(focus, context))
            .content(Grid::new().keyed_children(layers));
        if !self.has_player() {
            focusable = focusable.automation_name(name);
        }
        let mut parts = vec![keyed("picture", focusable)];
        if self.has_player() {
            parts.push(keyed("player", self.player(play_button, context)));
        }
        if let Some(edit) = &self.edit {
            parts.push(keyed("trim", self.trim(edit, context)));
        }
        if let Some(drawing) = &self.drawing {
            parts.push(keyed("draw", self.draw(drawing, context)));
        }
        if let Some(sharing) = &self.sharing {
            parts.push(keyed("sharing", sharing.view(context)));
        }
        Grid::new()
            .rows([
                GridLength::STAR,
                GridLength::Auto,
                GridLength::Auto,
                GridLength::Auto,
            ])
            .margin(Thickness::new(0.0, 16.0, 0.0, PAGE_MARGIN))
            .row_spacing(12.0)
            .keyed_children(parts)
            .into()
    }

    fn player(&self, play_button: &ElementRef<Button>, context: &ViewContext<Shell>) -> View {
        let (glyph, label) = if self.playing {
            (PAUSE_GLYPH, "Pause")
        } else {
            (PLAY_GLYPH, "Play")
        };
        let duration = self.duration();
        let time = |seconds| clips::format_duration(seconds);
        let play = Border::new()
            .vertical_alignment(VerticalAlignment::Center)
            .on_preview_key_down(on_key(Focus::Player, context))
            .content(
                Button::new()
                    .element_ref(play_button)
                    .automation_name(label)
                    .on_click(context.callback(|()| Message::Details(Event::TogglePlay)))
                    .content(FontIcon::new().glyph(glyph).font_size(16.0))
                    .tooltip(label),
            );
        let position = if let Some(edit) = &self.edit {
            let strip = View::component::<Timeline>(TimelineInput {
                duration,
                range: edit.range,
                position: self.position,
                frames: self.strip.clone(),
                is_enabled: !edit.saving,
                on_change: context.callback(|change| Message::Details(Event::Timeline(change))),
            });
            keyed(
                "strip",
                Border::new()
                    .grid_column(1)
                    .on_preview_key_down(on_key(Focus::Strip, context))
                    .content(strip),
            )
        } else {
            let slider = Slider::new()
                .automation_name("Position in seconds")
                .step_frequency(0.1)
                .maximum(duration)
                .value(self.position)
                .is_enabled(self.info.is_some())
                .on_value_changed(
                    context.callback(|seconds| Message::Details(Event::Seek(seconds))),
                );
            keyed(
                "position",
                Border::new()
                    .grid_column(1)
                    .vertical_alignment(VerticalAlignment::Center)
                    .on_preview_key_down(on_key(Focus::Player, context))
                    .content(slider),
            )
        };
        let time = TextBlock::new()
            .grid_column(2)
            .text(format!("{} / {}", time(self.position), time(duration)))
            .vertical_alignment(VerticalAlignment::Center);
        let levels = Border::new()
            .grid_column(3)
            .vertical_alignment(VerticalAlignment::Center)
            .on_preview_key_down(on_key(Focus::Commands, context))
            .content(self.mixer.view(context));
        Grid::new()
            .grid_row(1)
            .columns([
                GridLength::Auto,
                GridLength::STAR,
                GridLength::Auto,
                GridLength::Auto,
            ])
            .column_spacing(12.0)
            .keyed_children([
                keyed("play", play),
                position,
                keyed("time", time),
                keyed("levels", levels),
            ])
            .into()
    }

    /// The exact times of the part to save, and the buttons to do so.
    fn trim(&self, edit: &Edit, context: &ViewContext<Shell>) -> View {
        let label = |text: &str| {
            TextBlock::new()
                .text(text)
                .vertical_alignment(VerticalAlignment::Center)
        };
        let time_box = |start: bool, name: &str| {
            let enter = context.callback(|()| Message::Details(Event::EnterTime));
            let left = enter.clone();
            Border::new()
                .on_preview_key_down(RoutedCallback::new(move |event: KeyEventInfo| {
                    let entered = event.key == VirtualKey::ENTER;
                    if entered {
                        enter.call(());
                    }
                    entered
                }))
                .on_lost_focus(move |_| left.call(()))
                .content(
                    TextBox::new()
                        .automation_name(name)
                        .width(96.0)
                        .text(edit.text(start))
                        .is_enabled(!edit.saving)
                        .on_text_changed(context.callback(move |text: Rc<str>| {
                            Message::Details(Event::Type(start, text.to_string()))
                        })),
                )
        };
        let (start, end) = edit.range;
        let times = StackPanel::new()
            .orientation(Orientation::Horizontal)
            .spacing(8.0)
            .children((
                label("Start"),
                time_box(true, "Start time"),
                label("End"),
                time_box(false, "End time"),
                label(&format!("{:.1} s selected", end - start)).opacity(SECONDARY_OPACITY),
            ));
        let buttons = StackPanel::new()
            .grid_column(1)
            .orientation(Orientation::Horizontal)
            .spacing(8.0)
            .children((
                Button::new()
                    .content("Cancel")
                    .is_enabled(!edit.saving)
                    .on_click(context.callback(|()| Message::Details(Event::Edit(false)))),
                Button::new()
                    .style(ButtonStyle::Accent)
                    .content(if edit.saving {
                        "Saving…"
                    } else {
                        "Save copy"
                    })
                    .is_enabled(self.can_save())
                    .on_click(context.callback(|()| Message::Details(Event::SaveCopy)))
                    .tooltip("The copy may start slightly before the chosen time"),
            ));
        edit_row(Focus::Trim, times, buttons, context)
    }

    /// The tools to draw on the screenshot, and the buttons to save the result.
    fn draw(&self, drawing: &Drawing, context: &ViewContext<Shell>) -> View {
        let buttons = StackPanel::new()
            .grid_column(1)
            .orientation(Orientation::Horizontal)
            .spacing(8.0)
            .children((
                Button::new()
                    .content("Cancel")
                    .is_enabled(!self.busy)
                    .on_click(context.callback(|()| Message::Details(Event::Edit(false)))),
                Button::new()
                    .style(ButtonStyle::Accent)
                    .content("Save copy")
                    .is_enabled(self.can_save_marks())
                    .on_click(context.callback(|()| Message::Details(Event::SaveCopy)))
                    .tooltip("Save next to the screenshot (Ctrl+S)"),
            ));
        let tools = drawing.toolbar(!self.busy, context);
        edit_row(Focus::Drawing, tools, buttons, context)
    }
}

fn edit_row(
    focus: Focus,
    left: impl Into<View>,
    buttons: StackPanel,
    context: &ViewContext<Shell>,
) -> View {
    Border::new()
        .grid_row(2)
        .on_preview_key_down(on_key(focus, context))
        .content(
            Grid::new()
                .columns([GridLength::STAR, GridLength::Auto])
                .column_spacing(12.0)
                .children((left.into(), buttons)),
        )
        .into()
}

impl Sharing {
    fn view(&self, context: &ViewContext<Shell>) -> View {
        let label = match (self.progress, self.target) {
            (Progress::Uploading, _) => "Uploading…",
            (_, Target::Discord(_)) => "Making a copy for Discord…",
            (_, Target::Upload) => "Preparing the upload…",
        };
        let bar = ProgressBar::new()
            .grid_column(1)
            .automation_name(label)
            .vertical_alignment(VerticalAlignment::Center);
        let bar = match self.progress {
            Progress::Encoding(value) => bar.value(f64::from(value) * 100.0),
            Progress::Uploading => bar.is_indeterminate(true),
        };
        let mut parts = vec![
            keyed(
                "label",
                TextBlock::new()
                    .text(label)
                    .vertical_alignment(VerticalAlignment::Center)
                    .automation_live_setting(AutomationLiveSetting::Polite),
            ),
            keyed("bar", bar),
        ];
        // An upload can't be stopped.
        if self.progress != Progress::Uploading {
            let stop = Button::new()
                .automation_name("Cancel sharing")
                .content("Cancel")
                .on_click(context.callback(|()| Message::Details(Event::StopSharing)));
            parts.push(keyed("stop", Border::new().grid_column(2).content(stop)));
        }
        Border::new()
            .grid_row(3)
            .on_preview_key_down(on_key(Focus::Trim, context))
            .content(
                Grid::new()
                    .columns([GridLength::Auto, GridLength::STAR, GridLength::Auto])
                    .column_spacing(12.0)
                    .min_height(32.0)
                    .keyed_children(parts),
            )
            .into()
    }
}

fn on_key(focus: Focus, context: &ViewContext<Shell>) -> RoutedCallback<KeyEventInfo> {
    let run = context.callback(Message::Key);
    keys::on_key(focus, move |command| run.call(command))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shared::details::tests::clip;

    #[test]
    fn file_keys_act_on_the_open_clip() {
        let mut details = Details::default();
        assert_eq!(details.action(Command::Rename), None);
        details.open(clip("a.mp4"));
        for (command, action) in [
            (Command::Rename, CardAction::Rename("a.mp4".into())),
            (Command::Delete, CardAction::Delete("a.mp4".into())),
        ] {
            assert_eq!(details.action(command), Some(action));
        }
    }
}
