use std::path::PathBuf;
use std::rc::Rc;

use library::clips::{self, Clip};
use library::platform;
use windows_reactor::*;

use super::hover::Preview;
use super::keys::{self, Command, Focus};
use super::library::clip_key;
use super::shell::{CAPTION_SIZE, SECONDARY_OPACITY};
use super::surface::{Surface, SurfaceInput};

/// The height of a card's stroke, title and details, which are below its thumbnail.
pub const DETAILS_HEIGHT: f64 = 58.0;

const CORNER_RADIUS: f64 = 4.0;
const PROGRESS_HEIGHT: f64 = 3.0;
const VIDEO_GLYPH: &str = "\u{E714}";
const PHOTO_GLYPH: &str = "\u{E91B}";
const STAR_GLYPH: &str = "\u{E734}";
const STAR_FILLED_GLYPH: &str = "\u{E735}";

#[derive(Clone, Debug, PartialEq)]
pub enum CardAction {
    Select(PathBuf),
    /// The card has the keyboard focus.
    Focused(PathBuf),
    Unfocused(PathBuf),
    /// The pointer is over the card.
    Entered(PathBuf),
    Left(PathBuf),
    /// The request with this number, from `CardInput::focus`, failed.
    FocusFailed(u32),
    /// A key was pressed on the focused card, or elsewhere on the page.
    Key(Command),
    /// Shows the clip on its own page.
    Open(PathBuf),
    OpenInApp(PathBuf),
    /// Adds the clip to the favorites, or removes it.
    Favorite(PathBuf),
    Copy(PathBuf),
    Reveal(PathBuf),
    Rename(PathBuf),
    Delete(PathBuf),
}

type ToAction = fn(PathBuf) -> CardAction;

const MENU: [(&str, ToAction); 6] = [
    ("Open", CardAction::Open),
    ("Open in default app", CardAction::OpenInApp),
    ("Copy", CardAction::Copy),
    (platform::REVEAL_LABEL, CardAction::Reveal),
    ("Rename", CardAction::Rename),
    ("Delete", CardAction::Delete),
];

/// Includes the clip, so a menu closes when its card shows another one.
fn menu_key(label: &str, clip: &Clip) -> String {
    format!("{label} {}", clip_key(clip))
}

/// The action chosen in a clip's menu. None if the menu was opened for another clip.
fn menu_action(key: &str, clip: &Clip) -> Option<CardAction> {
    let mut commands = MENU.into_iter();
    let (_, action) = commands.find(|(label, _)| menu_key(label, clip) == key)?;
    Some(action(clip.path.clone()))
}

#[derive(Clone, PartialEq)]
pub struct CardInput {
    pub clip: Rc<Clip>,
    pub image: Option<EncodedImage>,
    pub duration: Option<f64>,
    pub favorite: bool,
    pub selected: bool,
    /// Set to a new number each time the card should take the keyboard focus.
    pub focus: Option<u32>,
    /// Set to a new number each time the card should play its clip.
    pub preview: Option<u32>,
    pub on_action: Callback<CardAction>,
}

impl CardInput {
    fn accessible_name(&self) -> String {
        let kind = if self.clip.screenshot() {
            "screenshot"
        } else {
            "clip"
        };
        format!("{} {kind}", self.clip.display_title())
    }

    fn details(&self) -> String {
        let size = self.clip.size_label();
        match self.duration {
            Some(duration) => format!("{} · {size}", clips::format_duration(duration)),
            None => size,
        }
    }

    fn favorite_name(&self) -> String {
        let title = self.clip.display_title();
        if self.favorite {
            format!("Remove {title} from favorites")
        } else {
            format!("Add {title} to favorites")
        }
    }

    fn on_key(&self, focus: Focus) -> RoutedCallback<KeyEventInfo> {
        let on_action = self.on_action.clone();
        keys::on_key(focus, move |command| {
            on_action.call(CardAction::Key(command))
        })
    }

    fn menu(&self) -> Menu {
        let on_action = self.on_action.clone();
        let clip = Rc::clone(&self.clip);
        Menu::new(
            MENU.map(|(label, _)| MenuItem::item(menu_key(label, &self.clip), label)),
            move |key: Key| {
                let key = key.as_str().expect("menu keys are text");
                if let Some(action) = menu_action(key, &clip) {
                    on_action.call(action);
                }
            },
        )
    }

    fn action(&self, action: ToAction) -> impl Fn() + 'static {
        let on_action = self.on_action.clone();
        let clip = Rc::clone(&self.clip);
        move || on_action.call(action(clip.path.clone()))
    }
}

/// A clip or screenshot in the grid.
pub struct Card {
    button: ElementRef<Button>,
    preview: Option<Preview>,
}

impl Card {
    fn preview(input: &CardInput, context: &ComponentContext<Self>) -> Option<Preview> {
        let completion = context.completion();
        Some(Preview::start(
            input.preview?,
            input.clip.path.clone(),
            input.duration.unwrap_or(0.0),
            move |number| completion.clone().complete(FrameReady(number)),
        ))
    }
}

/// The number of the preview that has a new frame.
pub struct FrameReady(u32);

impl Component for Card {
    type Input = CardInput;
    type Message = FrameReady;

    fn create(input: &CardInput, context: &ComponentContext<Self>) -> Self {
        Self {
            button: ElementRef::new(),
            preview: Self::preview(input, context),
        }
    }

    fn input_changed(&mut self, input: &CardInput, context: &ComponentContext<Self>) {
        if self.preview.as_ref().map(|preview| preview.number) != input.preview {
            self.preview = Self::preview(input, context);
        }
    }

    fn update(&mut self, FrameReady(number): FrameReady, _: &ComponentContext<Self>) {
        if let Some(preview) = &mut self.preview {
            preview.show(number);
        }
    }

    fn view(&self, input: &CardInput, context: &mut ViewContext<Self>) -> View {
        let request = input.focus;
        let target = self.button.clone();
        let path = input.clip.path.clone();
        let on_action = input.on_action.clone();
        context.use_effect("focus", request, move || {
            let request = request?;
            let failed = on_action.clone();
            let requested = target.request_focus_result(move |result| {
                on_action.call(if result == Ok(true) {
                    CardAction::Focused(path.clone())
                } else {
                    CardAction::FocusFailed(request)
                });
            });
            if !requested {
                failed.call(CardAction::FocusFailed(request));
            }
            None
        });
        let thumbnail: View = match &input.image {
            Some(image) => Image::new()
                .source_data(image.clone())
                .stretch(Stretch::UniformToFill)
                .horizontal_alignment(HorizontalAlignment::Center)
                .vertical_alignment(VerticalAlignment::Center)
                .into(),
            None => FontIcon::new()
                .glyph(if input.clip.screenshot() {
                    PHOTO_GLYPH
                } else {
                    VIDEO_GLYPH
                })
                .font_size(24.0)
                .opacity(0.4)
                .into(),
        };
        let mut layers = vec![keyed("thumbnail", thumbnail)];
        let playing = self.preview.as_ref();
        if let Some((image, progress)) = playing.and_then(|preview| preview.shown.as_ref()) {
            let surface = View::component::<Surface>(SurfaceInput {
                image: Some(Rc::clone(image)),
                fill: true,
                name: format!("Preview of {}", input.clip.display_title()),
            });
            layers.push(keyed("preview", surface));
            let progress = f64::from(*progress);
            let line = Grid::new()
                .height(PROGRESS_HEIGHT)
                .vertical_alignment(VerticalAlignment::Bottom)
                .columns([GridLength::Star(progress), GridLength::Star(1.0 - progress)])
                .children((Border::new().background(ThemeBrush::Accent),));
            layers.push(keyed("progress", line));
        }
        let text = StackPanel::new()
            .grid_row(1)
            // Leaves room for the favorite button.
            .margin(Thickness::new(12.0, 8.0, 44.0, 10.0))
            .children((
                TextBlock::new()
                    .text(input.clip.display_title())
                    .text_trimming(TextTrimming::CharacterEllipsis),
                TextBlock::new()
                    .text(input.details())
                    .font_size(CAPTION_SIZE)
                    .opacity(SECONDARY_OPACITY)
                    .text_trimming(TextTrimming::CharacterEllipsis),
            ));
        let button = Button::new()
            .element_ref(&self.button)
            .style(ButtonStyle::Subtle)
            .automation_name(input.accessible_name())
            .automation_help_text(if input.selected { "Selected" } else { "" })
            .padding(0.0)
            // Covers the gap of the button's own invisible border.
            .margin(-1.0)
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .vertical_alignment(VerticalAlignment::Stretch)
            .horizontal_content_alignment(HorizontalAlignment::Stretch)
            .vertical_content_alignment(VerticalAlignment::Stretch)
            .on_click(input.action(CardAction::Select))
            .content(
                Grid::new()
                    .rows([GridLength::STAR, GridLength::Auto])
                    .children((
                        Border::new()
                            .corner_radius(CornerRadius::new(
                                CORNER_RADIUS,
                                CORNER_RADIUS,
                                0.0,
                                0.0,
                            ))
                            .background(ThemeBrush::CardBackground)
                            .content(Grid::new().keyed_children(layers)),
                        text,
                    )),
            )
            .tooltip(&input.clip.name);
        let select = input.action(CardAction::Select);
        let got_focus = input.action(CardAction::Focused);
        let lost_focus = input.action(CardAction::Unfocused);
        let entered = input.action(CardAction::Entered);
        let left = input.action(CardAction::Left);
        let favorite_label = if input.favorite {
            "Remove from favorites"
        } else {
            "Add to favorites"
        };
        Border::new()
            .background(ThemeBrush::CardBackground)
            .border_brush(ThemeBrush::CardStroke)
            .border_thickness(1.0)
            .corner_radius(CORNER_RADIUS)
            .on_got_focus(move |_: FocusEventInfo| got_focus())
            .on_lost_focus(move |_: FocusEventInfo| lost_focus())
            .on_pointer_entered(move |_: PointerEventInfo| entered())
            .on_pointer_exited(move |_: PointerEventInfo| left())
            .on_pointer_pressed(move |pointer: PointerEventInfo| {
                if pointer.is_right_button_pressed {
                    select();
                }
            })
            .content(
                Grid::new().children((
                    Border::new()
                        .on_double_tapped(input.action(CardAction::Open))
                        .on_preview_key_down(input.on_key(Focus::Card))
                        .content(button),
                    Border::new()
                        .margin(Thickness::new(0.0, 0.0, 6.0, 11.0))
                        .horizontal_alignment(HorizontalAlignment::Right)
                        .vertical_alignment(VerticalAlignment::Bottom)
                        .on_preview_key_down(input.on_key(Focus::Favorite))
                        .content(
                            Button::new()
                                .style(ButtonStyle::Subtle)
                                .automation_name(input.favorite_name())
                                .padding(8.0)
                                .on_click(input.action(CardAction::Favorite))
                                .content(
                                    FontIcon::new()
                                        .glyph(if input.favorite {
                                            STAR_FILLED_GLYPH
                                        } else {
                                            STAR_GLYPH
                                        })
                                        .font_size(16.0),
                                )
                                .tooltip(favorite_label),
                        ),
                    Border::new()
                        .is_hit_test_visible(false)
                        .margin(-1.0)
                        .border_brush(ThemeBrush::Accent)
                        .border_thickness(if input.selected { 2.0 } else { 0.0 })
                        .corner_radius(CORNER_RADIUS),
                )),
            )
            .menu(input.menu())
    }
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use super::*;

    fn input(favorite: bool) -> CardInput {
        CardInput {
            clip: Rc::new(Clip {
                path: "Big play.mp4".into(),
                name: "Big play.mp4".into(),
                modified: SystemTime::UNIX_EPOCH,
                size: 0,
            }),
            image: None,
            duration: None,
            favorite,
            selected: false,
            focus: None,
            preview: None,
            on_action: Callback::new(|_| ()),
        }
    }

    #[test]
    fn the_favorite_button_names_its_clip() {
        assert_eq!(input(false).favorite_name(), "Add Big play to favorites");
        assert_eq!(
            input(true).favorite_name(),
            "Remove Big play from favorites"
        );
    }

    #[test]
    fn the_menu_has_the_commands_in_order() {
        let labels = MENU.map(|(label, _)| label);
        assert_eq!(
            labels,
            [
                "Open",
                "Open in default app",
                "Copy",
                "Show in Explorer",
                "Rename",
                "Delete"
            ]
        );
    }

    #[test]
    fn a_menu_never_acts_on_another_clip() {
        let clip = input(false).clip;
        let mut other = (*clip).clone();
        other.path = "Other.mp4".into();
        for (label, action) in MENU {
            let key = menu_key(label, &clip);
            assert_eq!(menu_action(&key, &clip), Some(action(clip.path.clone())));
            assert_eq!(menu_action(&key, &other), None);
        }
    }
}
