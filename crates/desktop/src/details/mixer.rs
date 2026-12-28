use super::*;
#[cfg(any(not(windows), test))]
use std::process::Command;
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

fn channels(names: &[String]) -> Vec<(usize, String)> {
    let sources: Vec<_> = names
        .iter()
        .enumerate()
        .filter_map(|(i, name)| match name.as_str() {
            protocol::DESKTOP_AUDIO_TRACK => Some((i, "Game".into())),
            protocol::DISCORD_TRACK => Some((i, "Discord".into())),
            protocol::GAME_TRACK => Some((i, "Game".into())),
            protocol::APP_TRACK => Some((i, "App".into())),
            protocol::MIC_TRACK => Some((i, "Mic".into())),
            _ => None,
        })
        .collect();
    if !sources.is_empty() {
        return sources;
    }
    names
        .first()
        .map(|name| {
            vec![(
                0,
                if name.is_empty() || name == "Desktop + mic" {
                    "Volume".into()
                } else {
                    track_label(name, 0)
                },
            )]
        })
        .unwrap_or_default()
}

fn mix(source: &Path, levels: &[(usize, u32)]) -> anyhow::Result<TempDir> {
    let dir = tempfile::Builder::new().prefix("chroma-mix-").tempdir()?;
    let output = dir.path().join("mix.mp4");
    #[cfg(windows)]
    media::export::mix_audio(source, &output, levels)?;
    #[cfg(not(windows))]
    mix_ffmpeg(source, &output, levels)?;
    Ok(dir)
}

#[cfg(not(windows))]
fn mix_ffmpeg(source: &Path, output: &Path, levels: &[(usize, u32)]) -> anyhow::Result<()> {
    let mut filter = String::new();
    for (i, (track, gain)) in levels.iter().enumerate() {
        filter.push_str(&format!("[0:a:{track}]volume={gain}/100[a{i}];"));
    }
    for i in 0..levels.len() {
        filter.push_str(&format!("[a{i}]"))
    }
    filter.push_str(&format!(
        "amix=inputs={}:normalize=0:duration=longest[out]",
        levels.len()
    ));
    let mut cmd = Command::new("ffmpeg");
    let result = cmd
        .args([
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-protocol_whitelist",
            "file",
            "-i",
        ])
        .arg(source)
        .arg("-filter_complex")
        .arg(filter)
        .args([
            "-map",
            "0:v:0",
            "-map",
            "[out]",
            "-c:v",
            "copy",
            "-c:a",
            "aac",
            "-b:a",
            "192k",
            "-metadata:s:a:0",
            "handler_name=Mix",
        ])
        .arg(output)
        .output()
        .map_err(|_| anyhow::anyhow!("Install FFmpeg on PATH to adjust audio levels."))?;
    anyhow::ensure!(
        result.status.success(),
        "Could not mix this clip. Reset levels to use its original audio."
    );
    Ok(())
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
            .map(|d| d.path().join("mix.mp4"))
            .unwrap_or_else(|| self.clip.path.clone())
    }
    pub(super) fn blocked(&self) -> bool {
        self.mixer.pending
            || self.mixer.error.is_some()
            || self.muting
            || self.deleting
            || self.exporting.is_some()
            || self.trimming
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

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(windows)]
    #[test]
    #[ignore = "uses FFmpeg to create and independently measure the audio fixture"]
    fn native_mix_applies_gains_without_reencoding_video() {
        fn amplitude(path: &Path, track: usize, hz: f64) -> f64 {
            let result = Command::new("ffmpeg")
                .args(["-v", "error", "-nostdin", "-i"])
                .arg(path)
                .args([
                    "-map",
                    &format!("0:a:{track}"),
                    "-ss",
                    "1",
                    "-t",
                    "1",
                    "-ac",
                    "1",
                    "-ar",
                    "48000",
                    "-f",
                    "f32le",
                    "pipe:1",
                ])
                .output()
                .unwrap();
            assert!(result.status.success());
            assert_eq!(result.stdout.len(), 48000 * 4);
            let mut sum = (0., 0.);
            for (i, &bytes) in result.stdout.as_chunks::<4>().0.iter().enumerate() {
                let sample = f32::from_le_bytes(bytes) as f64;
                let (s, c) = (std::f64::consts::TAU * hz * i as f64 / 48000.).sin_cos();
                sum.0 += s * sample;
                sum.1 += c * sample;
            }
            sum.0.hypot(sum.1)
        }
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("levels.mp4");
        let status = Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-nostdin",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=320x180:rate=30",
                "-f",
                "lavfi",
                "-i",
                "anullsrc=r=48000:cl=stereo",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:sample_rate=48000",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=880:sample_rate=48000",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=1330:sample_rate=48000",
                "-map",
                "0:v",
                "-map",
                "1:a",
                "-map",
                "2:a",
                "-map",
                "3:a",
                "-map",
                "4:a",
                "-t",
                "3",
                "-ac",
                "2",
                "-c:v",
                "libx264",
                "-bf",
                "0",
                "-c:a",
                "aac",
            ])
            .arg(&source)
            .status()
            .unwrap();
        assert!(status.success());
        let mixed = mix(&source, &[(1, 70), (2, 110), (3, 45)]).unwrap();
        let path = mixed.path().join("mix.mp4");
        let shared = dir.path().join("shared.mp4");
        for input in [&source, &path] {
            let audio = media::trim::probe(input).unwrap().audio_indices[0];
            encode_for_sharing(input, &shared, 0.3, 2.6, Some(audio), 500_000).unwrap();
            let info = media::trim::probe(&shared).unwrap();
            assert_eq!(info.audio_tracks.len(), 1);
            assert!((info.duration - 2.3).abs() < 0.1);
            assert!(shared.metadata().unwrap().len() <= 500_000);
            if input == &path {
                let gain = amplitude(&shared, 0, 1330.) / amplitude(&source, 3, 1330.);
                assert!((gain - 0.45).abs() < 0.05, "shared gain {gain}");
            }
            std::fs::remove_file(&shared).unwrap();
        }
        let video = |file: &Path| {
            let out = Command::new("ffmpeg")
                .args(["-v", "error", "-nostdin", "-i"])
                .arg(file)
                .args(["-map", "0:v", "-c:v", "copy", "-f", "hash", "pipe:1"])
                .output()
                .unwrap();
            assert!(out.status.success());
            out.stdout
        };
        assert_eq!(video(&path), video(&source));
        for (track, hz, want) in [(1, 440., 0.70), (2, 880., 1.10), (3, 1330., 0.45)] {
            let got = amplitude(&path, 0, hz) / amplitude(&source, track, hz);
            println!("Track {track}, measured gain {got:.4}");
            assert!((got - want).abs() < 0.03, "gain {got}, expected {want}");
        }
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires FFmpeg, Windows Media Foundation and an interactive D3D11 session"]
    fn playback_seeks_in_original_and_remixed_clips() {
        use std::{
            sync::mpsc,
            time::{Duration, Instant},
        };

        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("three audio tracks.mp4");
        let status = Command::new("ffmpeg")
            .args([
                "-nostdin",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=320x180:rate=30",
                "-f",
                "lavfi",
                "-i",
                "anullsrc=r=48000:cl=stereo",
                "-t",
                "4",
                "-map",
                "0:v",
                "-map",
                "1:a",
                "-map",
                "1:a",
                "-map",
                "1:a",
                "-c:v",
                "libx264",
                "-bf",
                "0",
                "-g",
                "30",
                "-c:a",
                "aac",
            ])
            .arg(&source)
            .status()
            .unwrap();
        assert!(status.success());
        let original = std::fs::read(&source).unwrap();
        let mixed = mix(&source, &[(1, 70), (2, 110)]).unwrap();
        for (path, count) in [(source.clone(), 3), (mixed.path().join("mix.mp4"), 1)] {
            let info = media::trim::probe(&path).unwrap();
            assert_eq!(info.audio_indices.len(), count);
            let (events, receiver) = mpsc::sync_channel(4);
            let player = Player::open(path, 160, info.audio_indices, events).unwrap();
            player.seek(1.);
            player.play();
            let mut frames = 0;
            let mut paused = false;
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                assert!(Instant::now() < deadline, "timed out waiting for playback");
                match receiver.recv_timeout(Duration::from_secs(4)).unwrap() {
                    PlayerEvent::Frame(frame) => {
                        assert_eq!(frame.width, 160);
                        frames += 1;
                    }
                    PlayerEvent::Status { time, playing, .. } => {
                        if !paused && playing && time > 1.5 && frames > 2 {
                            player.pause();
                            player.seek(0.5);
                            paused = true;
                        } else if paused && !playing && (time - 0.5).abs() < 0.1 {
                            break;
                        }
                    }
                    PlayerEvent::Error(e) => panic!("{e}"),
                }
            }
        }
        assert_eq!(std::fs::read(source).unwrap(), original);
    }

    #[test]
    fn choose_sources_without_double_counting_the_mix() {
        let tracks = vec![
            "Desktop + mic".into(),
            protocol::DESKTOP_AUDIO_TRACK.into(),
            protocol::MIC_TRACK.into(),
        ];
        assert_eq!(
            channels(&tracks),
            vec![(1, "Game".into()), (2, "Mic".into())]
        );
        assert_eq!(channels(&tracks[..1]), vec![(0, "Volume".into())]);
        assert!(channels(&[]).is_empty());
        let tracks = [
            "Mix",
            protocol::GAME_TRACK,
            protocol::DISCORD_TRACK,
            protocol::MIC_TRACK,
        ]
        .map(str::to_string);
        assert_eq!(
            channels(&tracks),
            vec![(1, "Game".into()), (2, "Discord".into()), (3, "Mic".into())]
        );
    }
}
