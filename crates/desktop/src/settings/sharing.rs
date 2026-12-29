use super::*;
use chroma_overlay::upload::{Account, Connection, History, Upload};

#[derive(Default)]
pub(super) struct Sharing {
    #[cfg(windows)]
    key: Option<Entity<InputState>>,
    busy: bool,
    message: Option<Result<String, String>>,
    history: Option<History>,
    confirming: Option<String>,
}

impl Sharing {
    pub(super) fn leave(&mut self) {
        #[cfg(windows)]
        {
            self.key = None;
        }
        self.confirming = None;
        self.history = None;
    }
}

enum Action {
    #[cfg(windows)]
    Connect(String),
    Import,
    Check,
    Forget,
    Load(u32),
    Trash(String, u32),
}

enum Outcome {
    Connected(Connection),
    Forgotten,
    Loaded(History),
    Removed(anyhow::Result<History>),
    Cancelled,
}

impl Action {
    fn run(self) -> anyhow::Result<Outcome> {
        Ok(match self {
            #[cfg(windows)]
            Self::Connect(key) => Outcome::Connected(Account::connect(&key)?),
            Self::Import => {
                let Some(path) = rfd::FileDialog::new()
                    .add_filter("ShareX uploader", &["sxcu", "json"])
                    .pick_file()
                else {
                    return Ok(Outcome::Cancelled);
                };
                Outcome::Connected(Account::import(&path)?)
            }
            Self::Check => Outcome::Connected(Account::current()?.check()?),
            Self::Forget => {
                Account::forget()?;
                Outcome::Forgotten
            }
            Self::Load(page) => Outcome::Loaded(Account::current()?.history(page)?),
            Self::Trash(id, page) => {
                let account = Account::current()?;
                account.trash(&id)?;
                Outcome::Removed(account.history(page))
            }
        })
    }
}

impl SettingsPanel {
    fn sharing_action(&mut self, action: Action, cx: &mut Context<Self>) {
        if self.sharing.busy {
            return;
        }
        self.sharing.busy = true;
        self.sharing.confirming = None;
        self.sharing.message = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async move { action.run() }).await;
            let _ = this.update(cx, |this, cx| {
                let sharing = &mut this.sharing;
                sharing.busy = false;
                sharing.message = match result {
                    Ok(Outcome::Connected(connection)) => {
                        sharing.history = None;
                        Some(Ok(match connection.limits {
                            Some(limits) => format!(
                                "Connected to {}. {} per file, {} used.",
                                connection.name,
                                clips::format_size(limits.max_file_size),
                                clips::format_size(limits.storage_used)
                            ),
                            None => format!(
                                "Connected to {}. The first upload shows whether it works.",
                                connection.name
                            ),
                        }))
                    }
                    Ok(Outcome::Forgotten) => {
                        sharing.history = None;
                        Some(Ok(
                            "Saved connection removed. Existing ShareX profiles still work.".into(),
                        ))
                    }
                    Ok(Outcome::Loaded(history)) => {
                        sharing.history = Some(history);
                        None
                    }
                    Ok(Outcome::Removed(result)) => {
                        sharing.history = result.ok();
                        Some(Ok(if sharing.history.is_some() {
                            "Moved to Trash."
                        } else {
                            "Moved to Trash. Reload history to see changes."
                        }
                        .into()))
                    }
                    Ok(Outcome::Cancelled) => None,
                    Err(error) => Some(Err(error.to_string())),
                };
                if !this.visible || this.section != SettingsSection::Sharing {
                    sharing.leave();
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn render_sharing(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let busy = self.sharing.busy;
        let muted = cx.theme().muted_foreground;
        let mut rows = vec![
            self.row(
                "Uploads",
                Some(SettingsSection::Sharing.description().into()),
                Button::new("check-sharing")
                    .outline()
                    .small()
                    .label("Check connection")
                    .disabled(busy)
                    .on_click(cx.listener(|this, _, _, cx| this.sharing_action(Action::Check, cx))),
                cx,
            )
            .into_any_element(),
        ];
        #[cfg(windows)]
        {
            let key = self
                .sharing
                .key
                .get_or_insert_with(|| {
                    cx.new(|cx| {
                        InputState::new(_window, cx)
                            .placeholder("twink.forsale API key")
                            .masked(true)
                    })
                })
                .clone();
            rows.push(
                v_flex()
                    .gap_2()
                    .pt_3()
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(Input::new(&key).disabled(busy)),
                            )
                            .child(
                                Button::new("connect-sharing")
                                    .primary()
                                    .label("Connect")
                                    .disabled(busy)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let Some(key) = this.sharing.key.take() else {
                                            return;
                                        };
                                        let value = key.read(cx).value().to_string();
                                        this.sharing_action(Action::Connect(value), cx);
                                    })),
                            ),
                    )
                    .child(div().text_xs().text_color(muted).child(
                        "Chroma verifies the key and saves it in Windows Credential Manager.",
                    ))
                    .into_any_element(),
            );
        }
        rows.push(
            h_flex()
                .gap_2()
                .py_3()
                .child(
                    Button::new("import-sharing")
                        .outline()
                        .small()
                        .label("Import .sxcu")
                        .disabled(busy)
                        .on_click(
                            cx.listener(|this, _, _, cx| this.sharing_action(Action::Import, cx)),
                        ),
                )
                .child(
                    Button::new("forget-sharing")
                        .ghost()
                        .small()
                        .label("Forget connection")
                        .disabled(busy)
                        .on_click(
                            cx.listener(|this, _, _, cx| this.sharing_action(Action::Forget, cx)),
                        ),
                )
                .into_any_element(),
        );
        #[cfg(not(windows))]
        rows.push(
            div()
                .text_xs()
                .text_color(muted)
                .child("Keep the selected profile in place. Chroma stores only its path.")
                .into_any_element(),
        );
        if busy {
            rows.push(
                div()
                    .text_sm()
                    .text_color(muted)
                    .child("Connecting...")
                    .into_any_element(),
            );
        } else if let Some(message) = &self.sharing.message {
            let (color, text) = match message {
                Ok(text) => (cx.theme().success, text),
                Err(text) => (cx.theme().danger, text),
            };
            rows.push(
                div()
                    .text_sm()
                    .text_color(color)
                    .child(text.clone())
                    .into_any_element(),
            );
        }
        let history = self.sharing.history.as_ref();
        rows.push(
            self.row(
                "Upload history",
                Some("All active files on the connected account, including uploads from other apps. Not available for ShareX uploaders.".into()),
                Button::new("sharing-history")
                    .outline()
                    .small()
                    .label(if history.is_some() {
                        "Refresh"
                    } else {
                        "Load history"
                    })
                    .disabled(busy)
                    .on_click(
                        cx.listener(|this, _, _, cx| this.sharing_action(Action::Load(1), cx)),
                    ),
                cx,
            )
            .into_any_element(),
        );
        if let Some(history) = history {
            if history.uploads.is_empty() {
                rows.push(
                    div()
                        .py_3()
                        .text_sm()
                        .text_color(muted)
                        .child("No active uploads.")
                        .into_any_element(),
                );
            }
            let page = history.page;
            for (index, upload) in history.uploads.iter().enumerate() {
                rows.push(self.upload_row(index, upload, page, cx));
            }
            let pages = history.filtered_total.div_ceil(history.page_size.max(1));
            if pages > 1 {
                rows.push(
                    h_flex()
                        .justify_between()
                        .py_3()
                        .text_sm()
                        .child(
                            Button::new("newer-uploads")
                                .small()
                                .outline()
                                .label("Newer")
                                .disabled(busy || page <= 1)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.sharing_action(Action::Load(page.saturating_sub(1)), cx)
                                })),
                        )
                        .child(format!("Page {page} of {pages}"))
                        .child(
                            Button::new("older-uploads")
                                .small()
                                .outline()
                                .label("Older")
                                .disabled(busy || page >= pages)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.sharing_action(Action::Load(page.saturating_add(1)), cx)
                                })),
                        )
                        .into_any_element(),
                );
            }
        }
        rows
    }

    fn upload_row(
        &self,
        index: usize,
        upload: &Upload,
        page: u32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = upload.id.clone();
        let busy = self.sharing.busy;
        let confirm = self.sharing.confirming.as_ref() == Some(&id);
        let controls = h_flex().gap_1();
        let controls = if confirm {
            controls
                .child(
                    Button::new(("cancel-trash", index))
                        .ghost()
                        .small()
                        .label("Cancel")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.sharing.confirming = None;
                            cx.notify();
                        })),
                )
                .child(
                    Button::new(("confirm-trash", index))
                        .outline()
                        .small()
                        .label("Move to Trash")
                        .disabled(busy)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.sharing_action(Action::Trash(id.clone(), page), cx)
                        })),
                )
        } else {
            let link = upload.link().map(String::from);
            controls
                .child(
                    Button::new(("copy-link", index))
                        .small()
                        .outline()
                        .label(if link.is_some() {
                            "Copy link"
                        } else {
                            "Unavailable"
                        })
                        .disabled(busy || link.is_none())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(link) = &link {
                                cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                    link.clone(),
                                ));
                                this.sharing.message = Some(Ok("Link copied.".into()));
                                cx.notify();
                            }
                        })),
                )
                .child(
                    Button::new(("trash", index))
                        .ghost()
                        .small()
                        .icon(IconName::Trash)
                        .disabled(busy)
                        .accessibility_label("Move upload to Trash")
                        .tooltip("Move upload to Trash")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.sharing.confirming = Some(id.clone());
                            cx.notify();
                        })),
                )
        };
        let details = if confirm {
            "Move to Trash?".to_string()
        } else {
            format!(
                "{}   {}",
                upload.created_at.get(..10).unwrap_or_default(),
                clips::format_size(upload.size)
            )
        };
        h_flex()
            .gap_2()
            .py_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .text_sm()
                            .truncate()
                            .child(upload.original_name.clone()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(details),
                    ),
            )
            .child(controls)
            .into_any_element()
    }
}
