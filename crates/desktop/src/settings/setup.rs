use super::*;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Step {
    Welcome,
    Shortcuts,
    Storage,
}

impl SettingsPanel {
    pub(super) fn open_setup(&mut self) {
        self.setup_autostart = self.autostart;
        self.setup = Some(Step::Welcome);
    }

    pub(super) fn browse_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.choosing_folder = true;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let folder = cx
                .background_spawn(async { rfd::FileDialog::new().pick_folder() })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.choosing_folder = false;
                if let Some(folder) = folder {
                    this.clips_dir.update(cx, |input, cx| {
                        input.set_value(folder.display().to_string(), window, cx)
                    });
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn setup_back(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(step) = self.setup else { return false };
        if self.choosing_folder || self.applying {
            return true;
        }
        self.recording_hotkey = None;
        self.message = None;
        self.setup = match step {
            Step::Welcome => {
                self.revert(window, cx);
                None
            }
            Step::Shortcuts => Some(Step::Welcome),
            Step::Storage => Some(Step::Shortcuts),
        };
        cx.notify();
        true
    }

    fn advance_setup(&mut self, step: Step, window: &mut Window, cx: &mut Context<Self>) {
        self.recording_hotkey = None;
        self.message = None;
        match step {
            Step::Welcome => {
                if self.screenshots_only
                    && let Some(config) = &self.base
                {
                    self.replay_seconds.update(cx, |state, cx| {
                        state.set_value(config.replay_seconds.to_string(), window, cx)
                    });
                }
                let seconds = self.replay_seconds.read(cx).value();
                if !self.screenshots_only
                    && !seconds
                        .trim()
                        .parse::<u32>()
                        .is_ok_and(|s| protocol::REPLAY_SECONDS.contains(&s))
                {
                    self.message = Some(Message::Error(
                        format!(
                            "Enter a replay length between {} and {} seconds.",
                            protocol::REPLAY_SECONDS.start(),
                            protocol::REPLAY_SECONDS.end()
                        )
                        .into(),
                    ));
                } else {
                    self.setup = Some(Step::Shortcuts);
                }
            }
            Step::Shortcuts => {
                let keys = self.hotkeys.each_ref().map(|input| input.read(cx).value());
                let valid = self.read_save_shortcuts(cx).and_then(|extra| {
                    protocol::validate_shortcuts(
                        keys.each_ref().map(|k| k.trim()),
                        self.read_optional_hotkeys(cx)
                            .each_ref()
                            .map(Option::as_deref),
                        &extra,
                    )
                });
                match valid {
                    Ok(()) => self.setup = Some(Step::Storage),
                    Err(e) => self.message = Some(Message::Error(e.into())),
                }
            }
            Step::Storage => self.apply(window, cx),
        }
        cx.notify();
    }

    pub(super) fn render_setup(
        &self,
        step: Step,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let busy = self.applying || self.choosing_folder;
        let (number, title, description) = match step {
            Step::Welcome => (
                1,
                "Set up Chroma",
                "Choose how Chroma runs in the tray. Changes apply when you finish setup.",
            ),
            Step::Shortcuts => (
                2,
                "Capture shortcuts",
                if self.screenshots_only {
                    "Choose how to take screenshots."
                } else {
                    "Choose how to save the last few moments or take a screenshot."
                },
            ),
            Step::Storage => (
                3,
                "Your library",
                "Chroma uses the selected folder in place. Editing or deleting a recording changes the original file.",
            ),
        };
        let rows = match step {
            Step::Welcome => {
                let mut rows = vec![
                    self.row(
                        crate::platform::STARTUP_LABEL,
                        Some(if self.screenshots_only {
                            "Start screenshot shortcuts in the tray when you sign in."
                        } else {
                            "Start the replay recorder and screenshot shortcuts when you sign in."
                        }.into()),
                        self.switch("setup-startup", crate::platform::STARTUP_LABEL,
                            self.setup_autostart, |s, v| s.setup_autostart = v, cx),
                        cx,
                    ).into_any_element(),
                    self.screenshots_only_row(cx),
                ];
                if !self.screenshots_only {
                    rows.extend([
                        self.row(
                            "Replay length",
                            Some("Seconds saved with each clip.".into()),
                            self.number_input(&self.replay_seconds, "s", cx),
                            cx,
                        )
                        .into_any_element(),
                        self.row(
                            "System audio",
                            Some("Include playback from your computer.".into()),
                            self.switch(
                                "setup-system",
                                "System audio",
                                self.capture_system_audio,
                                |s, v| s.capture_system_audio = v,
                                cx,
                            ),
                            cx,
                        )
                        .into_any_element(),
                        self.row(
                            "Microphone",
                            Some("Include your voice in saved clips.".into()),
                            self.switch(
                                "setup-mic",
                                "Microphone",
                                self.capture_mic,
                                |s, v| s.capture_mic = v,
                                cx,
                            ),
                            cx,
                        )
                        .into_any_element(),
                    ]);
                }
                rows
            }
            Step::Shortcuts => self.shortcut_rows(cx),
            Step::Storage => self.storage_rows(compact, cx),
        };
        let content = v_flex()
            .size_full()
            .max_w(px(660.))
            .when(compact, |el| el.py_3().gap_2())
            .when(!compact, |el| el.py_5().gap_3())
            .child(
                h_flex()
                    .justify_between()
                    .child(div().text_xl().font_semibold().child(title))
                    .child(
                        div()
                            .text_sm()
                            .text_color(muted)
                            .child(format!("Step {number} of 3")),
                    ),
            )
            .child(div().text_sm().text_color(muted).child(description))
            .child(
                v_flex()
                    .id(("setup-rows", number as usize))
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .children(rows),
            )
            .when_some(self.message.as_ref(), |el, msg| {
                let (color, text) = match msg {
                    Message::Error(text) => (cx.theme().danger, text),
                    Message::Success(text) => (cx.theme().success, text),
                };
                el.child(div().text_sm().text_color(color).child(text.clone()))
            })
            .child(
                h_flex()
                    .justify_between()
                    .child(
                        Button::new("setup-back")
                            .ghost()
                            .label(if step == Step::Welcome {
                                "Cancel"
                            } else {
                                "Back"
                            })
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, w, cx| {
                                if this.setup == Some(Step::Welcome) {
                                    cx.emit(SettingsEvent::Close);
                                }
                                this.setup_back(w, cx);
                            })),
                    )
                    .child(
                        Button::new("setup-forward")
                            .primary()
                            .label(if step == Step::Storage {
                                "Finish setup"
                            } else {
                                "Continue"
                            })
                            .loading(self.applying)
                            .disabled(busy)
                            .on_click(cx.listener(move |this, _, w, cx| {
                                this.advance_setup(step, w, cx);
                            })),
                    ),
            );
        v_flex()
            .size_full()
            .items_center()
            .px_6()
            .child(content)
            .into_any_element()
    }
}
