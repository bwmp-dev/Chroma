use super::*;
use ::library::game_icon;
use ::library::game_list::{Filter, Game, Kind, counts, find, merge, visible};
use gpui::{ImageSource, ListAlignment, ListState, RenderImage, img, list};
use gpui_component::{input::InputEvent, scroll::Scrollbar};
use protocol::GameInfo;
use std::{path::PathBuf, sync::Arc};

pub(super) type GameRow = Game<Fields, Arc<RenderImage>>;

pub(super) struct Fields {
    pub(super) fps: Entity<InputState>,
    pub(super) bitrate_kbps: Entity<InputState>,
    pub(super) output_height: Option<u32>,
}

impl Fields {
    fn new(quality: Quality, window: &mut Window, cx: &mut Context<SettingsPanel>) -> Self {
        let mut number =
            |n: u32| cx.new(|cx| InputState::new(window, cx).default_value(n.to_string()));
        Self {
            fps: number(quality.fps),
            bitrate_kbps: number(quality.bitrate_kbps),
            output_height: quality.output_height,
        }
    }
}

pub(super) fn game_row(
    target: WindowTarget,
    id: Option<String>,
    ignored: bool,
    window: &mut Window,
    cx: &mut Context<SettingsPanel>,
) -> GameRow {
    let quality = target.quality.map(|q| Fields::new(q, window, cx));
    GameRow {
        target,
        id,
        ignored,
        quality,
        art: None,
        icon: None,
    }
}

fn load_icon(art: Option<PathBuf>, binary: Option<PathBuf>) -> Option<Arc<RenderImage>> {
    let mut bgra = game_icon::load(art, binary)?;
    for p in bgra.pixels_mut() {
        p.0.swap(0, 2)
    }
    Some(Arc::new(RenderImage::new([image::Frame::new(bgra)])))
}

fn status(game: &GameRow, cx: &App) -> String {
    if game.ignored {
        return "Ignored".into();
    }
    if let Some(q) = &game.quality {
        let resolution = q
            .output_height
            .map_or_else(|| "Native".to_string(), |h| format!("{h}p"));
        return format!(
            "{resolution} · {} fps · {} kbps",
            q.fps.read(cx).value(),
            q.bitrate_kbps.read(cx).value()
        );
    }
    if game.id.is_none() {
        "Added by you".into()
    } else {
        String::new()
    }
}

pub(super) struct Library {
    pub(super) open: bool,
    adding: bool,
    expanded: Option<usize>,
    reveal: Option<usize>,
    search: Entity<InputState>,
    filter: Filter,
    list: ListState,
    visible: Option<Arc<[usize]>>,
    scanning: bool,
    generation: usize,
    pub(super) detection: bool,
    note: Option<SharedString>,
}
impl Library {
    pub(super) fn new(
        window: &mut Window,
        cx: &mut Context<SettingsPanel>,
        subs: &mut Vec<Subscription>,
    ) -> Self {
        let search =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search by title or executable"));
        subs.push(cx.subscribe(&search, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.library.visible = None;
                this.library.list.reset(0);
                cx.notify();
            }
        }));
        Self {
            reveal: None,
            open: false,
            adding: false,
            expanded: None,
            search,
            filter: Filter::All,
            visible: None,
            list: ListState::new(0, ListAlignment::Top, px(150.)),
            scanning: false,
            generation: 0,
            detection: false,
            note: None,
        }
    }
    pub(super) fn reset(&mut self, window: &mut Window, cx: &mut Context<SettingsPanel>) {
        self.search.update(cx, |s, cx| s.set_value("", window, cx));
        self.reveal = None;
        self.visible = None;
        self.adding = false;
        self.expanded = None;
        self.filter = Filter::All;
        self.list.reset(0);
    }
}

impl SettingsPanel {
    pub fn games_back(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.library.open {
            return false;
        }
        if self.library.adding {
            self.library.adding = false
        } else if self.library.expanded.take().is_some() {
            self.library.list.remeasure()
        } else {
            self.library.open = false
        }
        cx.notify();
        true
    }

    pub fn search_games(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.library.open {
            return false;
        }
        self.library.search.update(cx, |s, cx| s.focus(window, cx));
        true
    }

    pub(super) fn refresh_games(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if crate::platform::capture_picker() {
            return;
        }
        self.library.scanning = true;
        self.library.generation += 1;
        let generation = self.library.generation;
        cx.spawn_in(window, async move |this, cx| {
            let (found, note) = cx.background_spawn(async { find() }).await;
            this.update_in(cx, |panel, window, cx| {
                if generation != panel.library.generation {
                    return;
                }
                panel.library.scanning = false;
                panel.library.note = note.map(Into::into);
                panel.merge_games(found);
                panel.rebuild_capture_choices(window, cx);
                cx.notify()
            })
        })
        .detach()
    }

    fn merge_games(&mut self, found: Vec<GameInfo>) {
        let selected = self
            .library
            .expanded
            .and_then(|i| self.games.get(i))
            .map(|g| (g.id.clone(), g.target.clone()));
        merge(&mut self.games, found);
        self.library.expanded = selected.and_then(|(id, target)| {
            self.games
                .iter()
                .position(|r| r.id == id && (id.is_some() || r.target == target))
        });
        self.library.visible = None;
        self.library.list.remeasure();
    }

    pub(super) fn added(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.library.reset(window, cx);
        self.library.expanded = self.games.len().checked_sub(1);
        self.library.reveal = self.library.expanded;
    }

    pub(super) fn show_game_error(
        &mut self,
        message: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(ix) = self.games.iter().position(|g| g.has_error(message)) {
            self.library.reset(window, cx);
            self.library.open = true;
            self.library.expanded = Some(ix);
            self.library.reveal = Some(ix);
        }
    }

    pub(super) fn game_summary(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        if crate::platform::capture_picker() {
            return vec![div().text_color(cx.theme().muted_foreground).child("Choose a monitor or window from Record. Automatic game switching requires an X11 session.").into_any_element()];
        }
        let [count, custom, ignored] = counts(&self.games);
        let summary = if self.library.scanning && count == 0 {
            "Finding installed games…".into()
        } else {
            format!(
                "{count} {} · {custom} custom · {ignored} ignored",
                if count == 1 { "game" } else { "games" }
            )
        };
        let detect = self.library.detection;
        let hint = if detect {
            "Finds supported games on this PC and records them while they run."
        } else {
            "Only games you add or customize are followed. Your library is kept."
        };
        vec![
            self.row(
                "Auto-detect games",
                Some(hint.into()),
                self.switch(
                    "auto-games",
                    "Auto-detect games",
                    detect,
                    |this, v| this.library.detection = v,
                    cx,
                ),
                cx,
            )
            .into_any_element(),
            self.row(
                "Games",
                Some(summary.into()),
                Button::new("manage-games")
                    .outline()
                    .label("Manage games")
                    .child(Icon::new(IconName::ChevronRight).small())
                    .disabled(self.base.is_none())
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.library.open = true;
                        this.refresh_sources(window, cx);
                        cx.notify()
                    })),
                cx,
            )
            .into_any_element(),
        ]
    }
    pub(super) fn render_manager(&mut self, compact: bool, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let header = h_flex()
            .h(px(48.))
            .flex_none()
            .gap_2()
            .child(
                Button::new("to-capture")
                    .ghost()
                    .small()
                    .icon(IconName::ArrowLeft)
                    .accessibility_label("Back to Capture")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.library.open = false;
                        cx.notify()
                    })),
            )
            .child(div().flex_1().font_semibold().child("Games"))
            .child(
                Button::new("add-game")
                    .outline()
                    .icon(IconName::Plus)
                    .label("Add game")
                    .selected(self.library.adding)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.library.adding = !this.library.adding;
                        if this.library.adding {
                            this.refresh_sources(window, cx)
                        }
                        cx.notify()
                    })),
            );
        let counts = counts(&self.games);
        let bar = h_flex()
            .flex_none()
            .py_2()
            .justify_between()
            .gap_2()
            .child(
                div().flex_1().min_w_0().max_w(px(320.)).child(
                    Input::new(&self.library.search)
                        .prefix(Icon::new(IconName::Search).small())
                        .cleanable(true),
                ),
            )
            .child(
                h_flex().children(
                    [
                        (Filter::All, "All"),
                        (Filter::Custom, "Custom"),
                        (Filter::Ignored, "Ignored"),
                    ]
                    .into_iter()
                    .enumerate()
                    .map(|(i, (filter, label))| {
                        Button::new(("game-filter", i))
                            .ghost()
                            .small()
                            .accessibility_label(label)
                            .child(
                                h_flex()
                                    .gap_1()
                                    .when(self.library.filter != filter, |el| el.text_color(muted))
                                    .child(label)
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(muted)
                                            .child(counts[i].to_string()),
                                    ),
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.library.filter = filter;
                                this.library.visible = None;
                                this.library.list.reset(0);
                                cx.notify()
                            }))
                    }),
                ),
            );
        let query = self.library.search.read(cx).value().trim().to_lowercase();
        let indices = self
            .library
            .visible
            .get_or_insert_with(|| visible(&self.games, self.library.filter, &query).into())
            .clone();
        let first_detected = indices
            .iter()
            .position(|&i| self.games[i].kind() == Kind::Detected);
        let state = &self.library.list;
        if state.item_count() != indices.len() {
            state.reset_with_uniform_height(indices.len(), px(44.))
        }
        if let Some(ix) = self.library.reveal.take()
            && let Some(pos) = indices.iter().position(|n| *n == ix)
        {
            state.scroll_to(gpui::ListOffset {
                item_ix: pos.saturating_sub(1),
                offset_in_item: px(0.),
            });
        }
        let empty = if self.library.scanning {
            "Finding installed games…"
        } else if !query.is_empty() {
            "No games match your search."
        } else if self.library.filter == Filter::Custom {
            "No custom settings."
        } else if self.library.filter == Filter::Ignored {
            "No ignored games."
        } else {
            "No games found. Add one from your open apps."
        };
        let content = if indices.is_empty() {
            div()
                .py_4()
                .text_sm()
                .text_color(muted)
                .child(empty)
                .into_any_element()
        } else {
            div()
                .size_full()
                .relative()
                .child(
                    list(
                        state.clone(),
                        cx.processor(move |this, pos: usize, _, cx| {
                            let heading = if Some(pos) == first_detected {
                                Some("Detected")
                            } else if pos == 0 {
                                Some("Changed by you")
                            } else {
                                None
                            };
                            this.render_game(indices[pos], heading, compact, cx)
                        }),
                    )
                    .size_full(),
                )
                .child(Scrollbar::vertical(state).viewport_from_layout())
                .into_any_element()
        };
        v_flex()
            .size_full()
            .child(header)
            .when(self.library.adding, |panel| {
                panel
                    .child(
                        h_flex()
                            .gap_2()
                            .py_1()
                            .child(
                                div().flex_1().min_w_0().child(
                                    Select::new(&self.capture)
                                        .placeholder("Choose an open app")
                                        .accessibility_label("Open apps"),
                                ),
                            )
                            .child(
                                Button::new("refresh-windows")
                                    .ghost()
                                    .icon(IconName::RefreshCw)
                                    .tooltip("Refresh apps and games")
                                    .accessibility_label("Refresh apps and games")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.refresh_sources(window, cx)
                                    })),
                            ),
                    )
                    .when_some(self.windows_note.clone(), |el, n| {
                        el.child(div().text_xs().text_color(muted).child(n))
                    })
            })
            .when_some(self.library.note.clone(), |el, msg| {
                el.child(div().text_xs().text_color(muted).child(msg))
            })
            .when(!self.library.detection, |el| {
                el.child(div().text_xs().text_color(muted).child(
                    "Auto-detection is off. Only added or customized games will be followed.",
                ))
            })
            .child(bar)
            .child(div().flex_1().min_h_0().child(content))
            .into_any_element()
    }

    fn render_game(
        &mut self,
        ix: usize,
        heading: Option<&'static str>,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(row) = self.games.get_mut(ix) else {
            return div().into_any_element();
        };
        if let Some((art, binary)) = row.art.take() {
            let id = row.id.clone();
            let exe = row.target.executable.clone();
            cx.spawn(async move |this, cx| {
                let Some(image) = cx
                    .background_spawn(async move { load_icon(art, binary) })
                    .await
                else {
                    return Ok(());
                };
                this.update(cx, |panel, cx| {
                    if let Some(r) = panel.games.get_mut(ix)
                        && r.id == id
                        && r.target.executable == exe
                    {
                        r.icon = Some(image);
                        cx.notify()
                    }
                })
            })
            .detach();
        }
        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;
        let title = row.target.title.clone();
        let exe = if row.target.executable.is_empty() {
            row.id
                .as_deref()
                .and_then(|id| id.split_once(':'))
                .map_or("", |(provider, _)| provider)
                .to_owned()
        } else {
            row.target.executable.clone()
        };
        let status = status(row, cx);
        let expanded = self.library.expanded == Some(ix);
        let icon = if let Some(icon) = &row.icon {
            img(ImageSource::Render(icon.clone()))
                .size_full()
                .into_any_element()
        } else {
            Icon::new(IconName::Gamepad2)
                .small()
                .text_color(muted)
                .into_any_element()
        };
        let name = div()
            .text_sm()
            .font_medium()
            .truncate()
            .child(title.clone());
        let binary = div().text_xs().text_color(muted).truncate().child(exe);
        let labels = if compact {
            v_flex()
                .flex_1()
                .min_w_0()
                .child(name)
                .child(binary)
                .into_any_element()
        } else {
            h_flex()
                .flex_1()
                .min_w_0()
                .gap_2()
                .child(name.w(px(185.)))
                .child(binary.flex_1().min_w_0())
                .into_any_element()
        };
        let button = Button::new(("expand-game", ix))
            .ghost()
            .w_full()
            .h(px(if compact { 50. } else { 43. }))
            .px_0()
            .accessibility_label(format!("{title} settings"))
            .child(
                h_flex()
                    .w_full()
                    .gap_3()
                    .when(row.ignored, |b| b.opacity(0.7))
                    .child(
                        div()
                            .size(px(24.))
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(4.))
                            .overflow_hidden()
                            .child(icon),
                    )
                    .child(labels)
                    .child(
                        div()
                            .text_xs()
                            .max_w(px(if compact { 155. } else { 205. }))
                            .truncate()
                            .child(status),
                    )
                    .child(
                        Icon::new(if expanded {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .small()
                        .text_color(muted),
                    ),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.library.expanded = (!expanded).then_some(ix);
                this.library.list.remeasure();
                cx.notify()
            }));
        v_flex()
            .w_full()
            .border_b_1()
            .border_color(border)
            .when_some(heading, |el, name| {
                el.child(h_flex().h(px(32.)).text_xs().text_color(muted).child(name))
            })
            .child(button)
            .when(expanded, |el| el.child(self.game_editor(ix, cx)))
            .into_any_element()
    }

    fn game_editor(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let row = &self.games[ix];
        let muted = cx.theme().muted_foreground;
        let manual = row.id.is_none();
        let ignored = row.ignored;
        let action = Button::new(("game-action", ix))
            .ghost()
            .small()
            .label(if manual {
                "Remove"
            } else if ignored {
                "Stop ignoring"
            } else {
                "Ignore game"
            })
            .when(!ignored, |b| {
                b.icon(if manual {
                    IconName::X
                } else {
                    IconName::EyeOff
                })
            })
            .on_click(cx.listener(move |this, _, window, cx| {
                if manual {
                    this.games.remove(ix);
                    this.refresh_games(window, cx);
                } else {
                    if !ignored
                        && let Err(message) = this.read_form(cx)
                        && this.games[ix].has_error(&message)
                    {
                        this.message = Some(Message::Error(message.into()));
                        cx.notify();
                        return;
                    }
                    this.games[ix].ignored = !ignored
                }
                this.library.expanded = None;
                this.library.visible = None;
                this.library.list.remeasure();
                this.rebuild_capture_choices(window, cx);
                cx.notify();
            }));
        if ignored {
            return h_flex()
                .pb_2()
                .gap_3()
                .child(
                    div()
                        .flex_1()
                        .text_xs()
                        .text_color(muted)
                        .child("This game can still appear in monitor recordings."),
                )
                .child(action)
                .into_any_element();
        }
        let switch = Switch::new(("game-quality", ix))
            .color(cx.theme().foreground)
            .checked(row.quality.is_some())
            .accessibility_label(format!("Custom quality for {}", row.target.title))
            .on_change(cx.listener(move |this, on: &bool, window, cx| {
                this.games[ix].quality = on.then(|| Fields::new(this.base_quality(cx), window, cx));
                this.library.visible = None;
                this.library.list.remeasure();
                this.library.reveal = Some(ix);
                cx.notify()
            }));
        v_flex()
            .gap_2()
            .pb_3()
            .child(
                h_flex()
                    .gap_3()
                    .child(switch)
                    .child(div().text_sm().flex_1().child("Custom quality"))
                    .child(action),
            )
            .when_some(row.quality.as_ref(), |el, q| {
                el.child(
                    h_flex()
                        .flex_wrap()
                        .gap_2()
                        .child(self.number_input(&q.fps, "fps", cx))
                        .child(self.number_input(&q.bitrate_kbps, "kbps", cx))
                        .child(self.resolution_group(
                            ("game-height", ix).into(),
                            q.output_height,
                            move |this, height| {
                                if let Some(q) = this.games[ix].quality.as_mut() {
                                    q.output_height = height
                                }
                            },
                            cx,
                        )),
                )
                .child(div().text_xs().text_color(muted).child(
                    "Switching to a different quality than the monitor restarts the replay buffer.",
                ))
            })
            .into_any_element()
    }
}
