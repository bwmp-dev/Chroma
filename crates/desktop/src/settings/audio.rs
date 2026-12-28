use super::*;
use gpui_component::slider::Slider;
use protocol::{AudioLevel, AudioState};

#[derive(Clone)]
pub(super) struct AudioChoice(AudioTarget);

impl SelectItem for AudioChoice {
    type Value = AudioTarget;
    fn value(&self) -> &AudioTarget {
        &self.0
    }
    fn title(&self) -> SharedString {
        match &self.0 {
            AudioTarget::Desktop => "All desktop audio".into(),
            AudioTarget::Game => "Captured game or window".into(),
            AudioTarget::Include(app) => format!("Only {app}").into(),
            AudioTarget::Exclude(app) => format!("All except {app}").into(),
        }
    }
}

#[cfg(windows)]
pub(super) enum AudioTest {
    Idle,
    Recording,
    Ready(Vec<i16>),
    Playing,
    Failed(SharedString),
}

fn choices(windows: &[protocol::OpenWindow], saved: &AudioTarget) -> Vec<AudioChoice> {
    let mut apps: Vec<_> = windows
        .iter()
        .map(|w| w.target.executable.clone())
        .collect();
    if let AudioTarget::Include(app) | AudioTarget::Exclude(app) = saved {
        apps.insert(0, app.clone());
    }
    apps.sort_by_key(|s| s.to_ascii_lowercase());
    apps.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    let mut items = vec![
        AudioChoice(AudioTarget::Desktop),
        AudioChoice(AudioTarget::Game),
    ];
    for app in &apps {
        items.push(AudioChoice(AudioTarget::Include(app.clone())));
    }
    for app in apps {
        items.push(AudioChoice(AudioTarget::Exclude(app)));
    }
    items
}

impl SettingsPanel {
    pub(super) fn rebuild_audio_choices(&self, window: &mut Window, cx: &mut Context<Self>) {
        let items = choices(&self.windows, &self.audio_target);
        self.audio_select.update(cx, |select, cx| {
            select.set_items(SearchableVec::new(items), window, cx);
            select.set_selected_value(&self.audio_target, window, cx);
        });
    }
    pub(super) fn can_split_discord(&self) -> bool {
        !self.capture_system_audio || self.audio_target.allows_discord()
    }

    fn gain(
        &self,
        slider: &Entity<SliderState>,
        label: &'static str,
        meter: Option<AudioLevel>,
        cx: &App,
    ) -> impl IntoElement {
        let volume = slider.read(cx).value().start();
        let pending = self.base.as_ref().is_some_and(|base| {
            if slider == &self.system_volume {
                !base.capture_system_audio
                    || base.audio_target != self.audio_target
                    || (base.system_volume * 100. - volume).abs() > 0.01
            } else if slider == &self.discord_volume {
                !base.capture_discord || (base.discord_volume * 100. - volume).abs() > 0.01
            } else {
                !base.capture_mic
                    || base.mic_device != self.mic_device
                    || (base.mic_volume * 100. - volume).abs() > 0.01
            }
        });
        let meter = meter.filter(|_| !pending);
        let text = match meter.map(|m| m.state) {
            _ if pending => "Apply to monitor",
            Some(AudioState::Unavailable) => "Unavailable",
            Some(AudioState::Waiting) => "Waiting for app",
            _ if volume == 0. => "Muted",
            Some(AudioState::Silent) => "No signal",
            Some(AudioState::Active) => "Recording",
            None => "Recorder idle",
        };
        v_flex()
            .w(px(280.))
            .gap_1()
            .child(
                h_flex()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .child(Slider::new(slider).accessibility_label(label)),
                    )
                    .child(
                        div()
                            .w(px(44.))
                            .text_right()
                            .text_sm()
                            .child(format!("{volume:.0}%")),
                    ),
            )
            .when(cfg!(windows), |el| {
                el.child(level_meter(meter.map_or(0., |m| m.peak), text, cx))
            })
    }

    pub(super) fn render_audio(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut rows = Vec::new();
        let enabled = self.capture_system_audio;
        rows.push(
            self.row(
                "System audio",
                None,
                self.switch(
                    "system-audio",
                    "System audio",
                    enabled,
                    |s, v| {
                        s.capture_system_audio = v;
                        if !s.can_split_discord() {
                            s.capture_discord = false;
                        }
                    },
                    cx,
                ),
                cx,
            )
            .into_any_element(),
        );
        if enabled {
            if cfg!(windows) {
                let hint = match self.audio_target {
                    AudioTarget::Desktop => "Records everything on the default output.",
                    AudioTarget::Game => {
                        "Follows the captured window. Silent during monitor capture."
                    }
                    AudioTarget::Include(_) => {
                        "Only this app and its child processes are recorded."
                    }
                    AudioTarget::Exclude(_) => {
                        "Excludes one process tree. Waits for a single matching app to be running."
                    }
                };
                let picker =
                    h_flex()
                        .gap_1()
                        .w(px(300.))
                        .child(div().flex_1().min_w_0().child(
                            Select::new(&self.audio_select).accessibility_label("Audio source"),
                        ))
                        .child(
                            Button::new("refresh-audio")
                                .ghost()
                                .small()
                                .label("Refresh")
                                .on_click(cx.listener(|s, _, w, cx| s.refresh_sources(w, cx))),
                        );
                rows.push(
                    self.row("Audio source", Some(hint.into()), picker, cx)
                        .into_any_element(),
                );
            }
            let label = match self.audio_target {
                AudioTarget::Game => "Game volume",
                AudioTarget::Include(_) => "App volume",
                _ => "System volume",
            };
            rows.push(
                self.row(
                    label,
                    None,
                    self.gain(&self.system_volume, label, self.audio_levels.system, cx),
                    cx,
                )
                .into_any_element(),
            );
        }
        if cfg!(windows) && self.can_split_discord() {
            rows.push(
                self.row(
                    "Discord",
                    Some("Record the Discord desktop app independently.".into()),
                    self.switch(
                        "discord",
                        "Discord",
                        self.capture_discord,
                        |s, v| s.capture_discord = v,
                        cx,
                    ),
                    cx,
                )
                .into_any_element(),
            );
            if self.capture_discord {
                rows.push(
                    self.row(
                        "Discord volume",
                        None,
                        self.gain(
                            &self.discord_volume,
                            "Discord volume",
                            self.audio_levels.discord,
                            cx,
                        ),
                        cx,
                    )
                    .into_any_element(),
                );
            }
        } else if cfg!(windows) {
            rows.push(
                self.row(
                    "Discord",
                    Some("Choose a game or a single app to control Discord separately.".into()),
                    div(),
                    cx,
                )
                .into_any_element(),
            );
        }
        rows.push(
            self.row(
                "Microphone",
                None,
                self.switch(
                    "microphone",
                    "Microphone",
                    self.capture_mic,
                    |s, v| s.capture_mic = v,
                    cx,
                ),
                cx,
            )
            .into_any_element(),
        );
        if self.capture_mic {
            rows.push(
                self.row(
                    "Microphone device",
                    Some("Choose the input carrying your voice.".into()),
                    v_flex()
                        .w(px(280.))
                        .gap_2()
                        .child(
                            Select::new(&self.mic_select).accessibility_label("Microphone device"),
                        )
                        .child(level_meter(
                            self.mic_level,
                            if self.mic_unavailable {
                                "Input unavailable"
                            } else {
                                "Input level"
                            },
                            cx,
                        )),
                    cx,
                )
                .into_any_element(),
            );
            rows.push(
                self.row(
                    "Mic volume",
                    None,
                    self.gain(&self.mic_volume, "Mic volume", self.audio_levels.mic, cx),
                    cx,
                )
                .into_any_element(),
            );
        }
        rows.push(
            self.row(
                "Separate tracks",
                Some("Save each source alongside the mix for editing.".into()),
                self.switch(
                    "separate-tracks",
                    "Separate tracks",
                    self.separate_audio_tracks,
                    |s, v| s.separate_audio_tracks = v,
                    cx,
                ),
                cx,
            )
            .into_any_element(),
        );
        #[cfg(windows)]
        {
            let dirty = self.is_dirty(cx);
            let running = self.audio_levels.system.is_some()
                || self.audio_levels.discord.is_some()
                || self.audio_levels.mic.is_some();
            let busy = matches!(self.audio_test, AudioTest::Recording | AudioTest::Playing);
            let ready = matches!(self.audio_test, AudioTest::Ready(_)) && !dirty;
            let message = match &self.audio_test {
                AudioTest::Recording => "Recording five seconds of the current mix...".into(),
                AudioTest::Playing => "Playing the sample...".into(),
                AudioTest::Failed(e) => e.clone(),
                _ if !running && !dirty => {
                    "Start the recorder with an audio source enabled.".into()
                }
                _ if dirty => "Apply changes to test the new mix.".into(),
                AudioTest::Ready(samples) if samples.iter().all(|s| s.unsigned_abs() <= 8) => {
                    "No signal detected. Check your input and levels.".into()
                }
                _ => "Five seconds of audio only. Nothing is saved to disk.".into(),
            };
            let actions = h_flex()
                .gap_2()
                .when(ready, |el| {
                    el.child(
                        Button::new("play-test")
                            .outline()
                            .label("Play")
                            .on_click(cx.listener(|s, _, _, cx| s.play_test(cx))),
                    )
                })
                .child(
                    Button::new("audio-test")
                        .outline()
                        .label(if ready { "Retest" } else { "Test audio" })
                        .disabled(busy || dirty || !running)
                        .on_click(cx.listener(|s, _, _, cx| s.test_audio(cx))),
                );
            rows.push(
                self.row("Test recording", Some(message), actions, cx)
                    .into_any_element(),
            );
        }
        rows
    }

    #[cfg(windows)]
    fn test_audio(&mut self, cx: &mut Context<Self>) {
        self.audio_test = AudioTest::Recording;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let response = cx
                .background_spawn(async { protocol::send(&Request::TestAudio) })
                .await;
            let _ = this.update(cx, |s, cx| {
                if !matches!(s.audio_test, AudioTest::Recording) {
                    return;
                }
                s.audio_test = match response {
                    Ok(Response::AudioSample(samples))
                        if samples.len() == protocol::AUDIO_TEST_SAMPLES =>
                    {
                        AudioTest::Ready(samples)
                    }
                    Ok(Response::Error(e)) => AudioTest::Failed(e.into()),
                    _ => AudioTest::Failed("Start or update the recorder to test audio.".into()),
                };
                cx.notify();
            });
        })
        .detach();
    }
    #[cfg(windows)]
    fn play_test(&mut self, cx: &mut Context<Self>) {
        let AudioTest::Ready(samples) = &self.audio_test else {
            return;
        };
        let samples = samples.clone();
        self.audio_test = AudioTest::Playing;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    if play(&samples) {
                        AudioTest::Ready(samples)
                    } else {
                        AudioTest::Failed("Couldn't play the sample.".into())
                    }
                })
                .await;
            let _ = this.update(cx, |s, cx| {
                if matches!(s.audio_test, AudioTest::Playing) {
                    s.audio_test = result;
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

#[cfg(windows)]
fn play(samples: &[i16]) -> bool {
    use windows::{
        Win32::Media::Audio::{PlaySoundW, SND_MEMORY, SND_NODEFAULT, SND_SYNC},
        core::PCWSTR,
    };
    let size = samples.len() as u32 * 2;
    let rate = protocol::AUDIO_TEST_RATE as u32;
    // SND_MEMORY needs an aligned RIFF buffer that lives until synchronous playback returns.
    let mut wav = Vec::with_capacity(samples.len() + 22);
    for word in [
        u32::from_le_bytes(*b"RIFF"),
        36 + size,
        u32::from_le_bytes(*b"WAVE"),
        u32::from_le_bytes(*b"fmt "),
        16,
        0x00010001, // PCM, one channel
        rate,
        rate * 2,
        0x00100002, // Two-byte frames, 16 bits per sample
        u32::from_le_bytes(*b"data"),
        size,
    ] {
        wav.extend([word as u16, (word >> 16) as u16]);
    }
    wav.extend(samples.iter().map(|s| *s as u16));
    unsafe {
        PlaySoundW(
            PCWSTR(wav.as_ptr()),
            None,
            SND_MEMORY | SND_NODEFAULT | SND_SYNC,
        )
        .as_bool()
    }
}
