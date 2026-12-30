use super::*;
use library::editing::{MIX_NAME, channels, mix};
use tempfile::TempDir;

pub(super) struct Level {
    pub label: String,
    pub track: usize,
    pub slider: Entity<SliderState>,
    pub volume: u32,
    previous: u32,
    _listen: Subscription,
}

#[derive(Default)]
pub(super) struct Mixer {
    pub open: bool,
    pub levels: Vec<Level>,
    pub preview: Option<Arc<TempDir>>,
    pub pending: bool,
    generation: u64,
    pub(super) resume: bool,
    error: Option<String>,
}

impl ClipDetails {
    pub(super) fn init_levels(&mut self, names: &[String], cx: &mut Context<Self>) {
        self.mixer.levels = channels(names)
            .into_iter()
            .enumerate()
            .map(|(ix, (track, label))| {
                let slider = cx.new(|_| {
                    SliderState::new()
                        .min(0.)
                        .max(200.)
                        .step(1.)
                        .default_value(100.)
                });
                let listen = cx.subscribe(&slider, move |this, _, event: &SliderEvent, cx| {
                    let level = &mut this.mixer.levels[ix];
                    let (SliderEvent::Change(value) | SliderEvent::Release(value)) = event;
                    let gain = value.start().round() as u32;
                    if level.volume == gain {
                        return;
                    }
                    level.volume = gain;
                    if gain != 0 {
                        level.previous = gain
                    }
                    this.update_mix(cx);
                });
                Level {
                    track,
                    label,
                    slider,
                    volume: 100,
                    previous: 100,
                    _listen: listen,
                }
            })
            .collect()
    }
    pub(super) fn source_path(&self) -> PathBuf {
        self.mixer
            .preview
            .as_ref()
            .map(|d| d.path().join(MIX_NAME))
            .unwrap_or_else(|| self.clip.path.clone())
    }
    pub(super) fn blocked(&self) -> bool {
        self.mixer.pending
            || self.mixer.error.is_some()
            || self.muting
            || self.deleting
            || self.exporting.is_some()
            || self.trimming.is_some()
    }
    fn update_mix(&mut self, cx: &mut Context<Self>) {
        self.mixer.generation += 1;
        let generation = self.mixer.generation;
        if let Some(play) = self.playback.take() {
            self.position = play.time;
            self.resync_scrub = true;
            self.mixer.resume = play.playing;
        }
        self.mixer.preview = None;
        self.mixer.error = None;
        let levels: Vec<_> = self
            .mixer
            .levels
            .iter()
            .map(|l| (l.track, l.volume))
            .collect();
        self.mixer.pending = levels.iter().any(|(_, v)| *v != 100);
        cx.notify();
        if !self.mixer.pending {
            return;
        }
        let source = self.clip.path.clone();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(260))
                .await;
            if !this
                .read_with(cx, |d, _| d.mixer.generation == generation)
                .unwrap_or(false)
            {
                return;
            }
            let result = cx
                .background_spawn(async move { mix(&source, &levels) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.mixer.generation != generation {
                    return;
                }
                this.mixer.pending = false;
                match result {
                    Ok(dir) => this.mixer.preview = Some(Arc::new(dir)),
                    Err(e) => {
                        this.mixer.error = Some(e.to_string());
                        this.mixer.resume = false;
                    }
                }
                cx.notify()
            });
        })
        .detach();
    }

    pub(super) fn resume_mix(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.mixer.pending && std::mem::take(&mut self.mixer.resume) {
            self.toggle_playback(window, cx)
        }
    }

    fn set_gain(
        &mut self,
        ix: Option<usize>,
        toggle: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for (i, l) in self.mixer.levels.iter_mut().enumerate() {
            if ix.is_some_and(|ix| i != ix) {
                continue;
            }
            l.volume = if toggle {
                if l.volume == 0 { l.previous } else { 0 }
            } else {
                l.previous = 100;
                100
            };
            l.slider
                .update(cx, |s, cx| s.set_value(l.volume as f32, w, cx));
        }
        self.update_mix(cx);
    }

    pub(super) fn mixer_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let msg = if let Some(error) = &self.mixer.error {
            error.clone()
        } else if self.mixer.pending {
            "Updating audio…".into()
        } else if self.mixer.levels.is_empty() {
            "This clip has no audio.".into()
        } else if self.mixer.levels.len() == 1 {
            "One audio track. Record separate tracks to mix Game and Mic.".into()
        } else {
            "Applies to playback and exported copies.".into()
        };
        v_flex()
            .absolute()
            .bottom_0()
            .right_0()
            .w(px(356.))
            .border_1()
            .border_color(theme.border)
            .rounded_lg()
            .bg(theme.popover)
            .shadow_md()
            .p_3()
            .gap_2()
            .child(
                h_flex()
                    .justify_between()
                    .child(div().text_sm().font_semibold().child("Clip audio"))
                    .child(
                        Button::new("reset")
                            .small()
                            .ghost()
                            .label("Reset")
                            .on_click(
                                cx.listener(|this, _, w, cx| this.set_gain(None, false, w, cx)),
                            ),
                    ),
            )
            .children(self.mixer.levels.iter().enumerate().map(|(i, l)| {
                let muted = l.volume == 0;
                let icon = match (l.label.as_str(), muted) {
                    ("Mic", true) => IconName::MicOff,
                    ("Mic", false) => IconName::Mic,
                    (_, true) => IconName::VolumeX,
                    _ => IconName::Volume2,
                };
                h_flex()
                    .gap_2()
                    .text_sm()
                    .child(
                        Button::new(("mute", i))
                            .ghost()
                            .small()
                            .icon(icon)
                            .tooltip(if muted { "Unmute" } else { "Mute" })
                            .accessibility_label(format!("Toggle {} mute", l.label))
                            .on_click(cx.listener(move |this, _, w, cx| {
                                this.set_gain(Some(i), true, w, cx)
                            })),
                    )
                    .child(div().w(px(52.)).truncate().child(l.label.clone()))
                    .child(
                        div()
                            .id(("level", i))
                            .relative()
                            .flex_1()
                            .on_mouse_down(
                                gpui::MouseButton::Left,
                                cx.listener(move |this, e: &gpui::MouseDownEvent, w, cx| {
                                    if e.click_count == 2 {
                                        this.set_gain(Some(i), false, w, cx)
                                    }
                                }),
                            )
                            .child(
                                div()
                                    .absolute()
                                    .left(relative(0.5))
                                    .top(relative(0.25))
                                    .h(relative(0.5))
                                    .w(px(2.))
                                    .bg(theme.muted_foreground),
                            )
                            .child(
                                Slider::new(&l.slider)
                                    .accessibility_label(format!("{} level", l.label)),
                            ),
                    )
                    .child(
                        div()
                            .w(px(48.))
                            .text_right()
                            .child(format!("{}%", l.volume)),
                    )
            }))
            .child(
                div()
                    .text_xs()
                    .text_color(if self.mixer.error.is_some() {
                        theme.danger
                    } else {
                        theme.muted_foreground
                    })
                    .child(msg),
            )
            .into_any_element()
    }
}
