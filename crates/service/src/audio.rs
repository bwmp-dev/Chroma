use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use bytes::Bytes;
use windows::Win32::Media::Audio::*;
use windows::Win32::Media::KernelStreaming::{
    SPEAKER_FRONT_LEFT, SPEAKER_FRONT_RIGHT, WAVE_FORMAT_EXTENSIBLE,
};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::Media::Multimedia::KSDATAFORMAT_SUBTYPE_IEEE_FLOAT;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::core::HSTRING;

use crate::buffer::{Packet, ReplayBuffer};
use crate::com::ComThread;
use crate::mux::AAC_BITRATE;
use crate::util::{HNS_PER_SEC, log, now_hns};
use crate::video::{copy_sample, enum_transforms};

const SAMPLE_RATE: u32 = 48_000;
const CHANNELS: usize = 2;
const FRAME: usize = 1024;
const MAX_BACKLOG: u64 = 2 * SAMPLE_RATE as u64;
/// Mixing runs this far behind real time so late device packets still land at their true position.
const LATENCY_FRAMES: u64 = SAMPLE_RATE as u64 / 10;
/// Timestamp disagreement tolerated before a source is resynchronised to its own clock.
const MAX_JITTER_FRAMES: u64 = SAMPLE_RATE as u64 / 20;

mod process;
use crate::video::Live;
use protocol::{AudioLevel, AudioLevels, AudioState, AudioTarget, Config};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Input {
    Desktop,
    Mic,
    Process(u32, bool),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Channel {
    System,
    Discord,
    Mic,
}

impl Channel {
    fn name(self, config: &Config) -> &'static str {
        match self {
            Self::System => match config.audio_target {
                AudioTarget::Desktop | AudioTarget::Exclude(_) => protocol::DESKTOP_AUDIO_TRACK,
                AudioTarget::Game => protocol::GAME_TRACK,
                AudioTarget::Include(_) => protocol::APP_TRACK,
            },
            Self::Discord => protocol::DISCORD_TRACK,
            Self::Mic => protocol::MIC_TRACK,
        }
    }

    fn target(self, config: &Config, pid: Option<u32>) -> Result<Option<Input>> {
        match self {
            Self::Mic => Ok(Some(Input::Mic)),
            Self::Discord => Ok(process::find("Discord.exe")?.map(|id| Input::Process(id, false))),
            Self::System => match &config.audio_target {
                AudioTarget::Desktop => Ok(Some(Input::Desktop)),
                AudioTarget::Game => Ok(pid.map(|id| Input::Process(id, false))),
                AudioTarget::Include(app) => {
                    Ok(process::find(app)?.map(|id| Input::Process(id, false)))
                }
                AudioTarget::Exclude(app) => {
                    Ok(process::find(app)?.map(|id| Input::Process(id, true)))
                }
            },
        }
    }
}

struct Slot {
    channel: Channel,
    gain: f32,
    source: Option<Source>,
    meter: AudioLevel,
    quiet: u64,
}

impl Slot {
    fn new(channel: Channel, gain: f32) -> Self {
        Self {
            channel,
            gain,
            source: None,
            meter: AudioLevel::default(),
            quiet: 0,
        }
    }
    fn failed(&mut self, error: anyhow::Error) {
        if self.meter.state != AudioState::Unavailable {
            log(&format!("audio: {:?} unavailable: {error:#}", self.channel));
        }
        self.source = None;
        self.meter = AudioLevel {
            state: AudioState::Unavailable,
            peak: 0.,
        };
        self.quiet = 0;
    }
    fn refresh(
        &mut self,
        config: &Config,
        pid: Option<u32>,
        primary: Option<Input>,
        emitted: u64,
    ) -> Result<()> {
        let target = self.channel.target(config, pid)?;
        if target.is_none() || target == primary {
            self.source = None;
            self.meter = AudioLevel::default();
            self.quiet = 0;
        } else if let Some(input) = target
            && self.source.as_ref().map(|s| s.input) != Some(input)
        {
            self.source = Some(Source::open(
                input,
                self.gain,
                emitted,
                config.mic_device.as_deref(),
            )?);
            self.meter = AudioLevel {
                state: AudioState::Active,
                peak: 0.,
            };
            self.quiet = 0;
        }
        Ok(())
    }
    fn measure(&mut self, samples: &[f32]) {
        let peak = samples.iter().fold(0f32, |p, s| p.max(s.abs()));
        self.meter.peak = peak.max(self.meter.peak * 0.94).min(1.);
        self.quiet = if peak > 0.00025 {
            0
        } else {
            self.quiet + FRAME as u64
        };
        self.meter.state = if self.quiet >= SAMPLE_RATE as u64 * 5 {
            AudioState::Silent
        } else {
            AudioState::Active
        };
    }
}

type PreviewRequests = std::sync::mpsc::Receiver<std::sync::mpsc::Sender<Vec<i16>>>;

fn append_preview(samples: &mut Vec<i16>, pcm: &[i16]) {
    // Average pairs of stereo frames to keep the IPC response within the message limit.
    samples.extend(
        pcm.as_chunks::<4>()
            .0
            .iter()
            .take(protocol::AUDIO_TEST_SAMPLES - samples.len())
            .map(|frame| (frame.iter().map(|s| i32::from(*s)).sum::<i32>() / 4) as i16),
    );
}

pub fn spawn(
    config: Config,
    tests: PreviewRequests,
    live: Arc<Mutex<Live>>,
    buffer: Arc<Mutex<ReplayBuffer>>,
    stop: Arc<AtomicBool>,
    error: Arc<Mutex<Option<String>>>,
) -> Result<Option<JoinHandle<()>>> {
    if !config.capture_system_audio && !config.capture_mic && !config.capture_discord {
        return Ok(None);
    }
    let handle = thread::Builder::new().name("audio".into()).spawn(move || {
        if let Err(e) = run(&config, tests, &live, &buffer, &stop) {
            let message = format!("audio stopped: {e:#}");
            log(&message);
            live.lock().unwrap().audio = AudioLevels::default();
            *error.lock().unwrap() = Some(message);
        }
    })?;
    Ok(Some(handle))
}

fn mix_target(now: i64, start: i64) -> u64 {
    let elapsed = ((now - start).max(0) as i128 * SAMPLE_RATE as i128 / HNS_PER_SEC as i128) as u64;
    elapsed.saturating_sub(LATENCY_FRAMES)
}

fn run(
    config: &Config,
    tests: PreviewRequests,
    live: &Mutex<Live>,
    buffer: &Mutex<ReplayBuffer>,
    stop: &AtomicBool,
) -> Result<()> {
    let _com = ComThread::mta()?;
    let mut sources = Vec::new();
    if config.capture_system_audio {
        sources.push(Slot::new(Channel::System, config.system_volume));
    }
    if config.capture_discord {
        sources.push(Slot::new(Channel::Discord, config.discord_volume));
    }
    if config.capture_mic {
        sources.push(Slot::new(Channel::Mic, config.mic_volume));
    }
    let mut preview = None;
    let start = now_hns();
    let mut emitted = 0u64;
    let mut refresh_at = 0;
    let mut previous_pid = None;
    // Keep stream indices stable across app launches, device loss and game switches.
    let mut tracks = vec![(None, AacEncoder::new()?)];
    let mut names = vec![
        match sources.as_slice() {
            [only] => only.channel.name(config),
            _ if config.capture_discord || config.audio_target != AudioTarget::Desktop => "Mix",
            _ => "Desktop + mic",
        }
        .to_owned(),
    ];
    if config.separate_audio_tracks && sources.len() > 1 {
        for (index, source) in sources.iter().enumerate() {
            tracks.push((Some(index), AacEncoder::new()?));
            names.push(source.channel.name(config).to_owned());
        }
    }
    buffer.lock().unwrap().set_audio_tracks(names);

    let mut parts = vec![[0f32; FRAME * CHANNELS]; sources.len()];
    let mut mix = [0f32; FRAME * CHANNELS];
    let mut pcm = [0i16; FRAME * CHANNELS];

    while !stop.load(Ordering::Relaxed) {
        if let Ok(reply) = tests.try_recv()
            && preview.is_none()
        {
            preview = Some((reply, Vec::with_capacity(protocol::AUDIO_TEST_SAMPLES)));
        }
        let pid = live.lock().unwrap().pid;
        let now = now_hns();
        let target = mix_target(now, start);
        if target.saturating_sub(emitted) > MAX_BACKLOG {
            // Don't synthesize the entire suspend interval or retain pre-sleep input.
            emitted = target;
            for slot in &mut sources {
                slot.source = None;
            }
            preview = None;
            refresh_at = 0;
        }
        if now >= refresh_at || pid != previous_pid {
            previous_pid = pid;
            refresh_at = now + HNS_PER_SEC;
            let mut primary = None;
            for slot in &mut sources {
                if let Err(e) = slot.refresh(config, pid, primary, emitted) {
                    slot.failed(e);
                }
                if slot.channel == Channel::System {
                    primary = slot.source.as_ref().map(|s| s.input);
                }
            }
        }
        let mut levels = AudioLevels::default();
        for slot in &mut sources {
            if let Some(source) = &mut slot.source
                && let Err(e) = source.read(start, emitted)
            {
                slot.failed(e);
            }
            match slot.channel {
                Channel::System => levels.system = Some(slot.meter),
                Channel::Discord => levels.discord = Some(slot.meter),
                Channel::Mic => levels.mic = Some(slot.meter),
            }
        }
        live.lock().unwrap().audio = levels;

        while emitted + FRAME as u64 <= target && !stop.load(Ordering::Relaxed) {
            mix.fill(0.0);
            for (source, part) in sources.iter_mut().zip(&mut parts) {
                part.fill(0.0);
                if let Some(input) = &mut source.source {
                    input.take(emitted, part);
                    source.measure(part);
                }
                for (total, sample) in mix.iter_mut().zip(part.iter()) {
                    *total += sample;
                }
            }
            let pts = start + (emitted as i128 * HNS_PER_SEC as i128 / SAMPLE_RATE as i128) as i64;
            for (index, (source, encoder)) in tracks.iter_mut().enumerate() {
                let samples = source.map_or(&mix, |i| &parts[i]);
                for (out, sample) in pcm.iter_mut().zip(samples) {
                    *out = (sample.clamp(-1.0, 1.0) * i16::MAX as f32) as i16;
                }
                if index == 0
                    && let Some((_, samples)) = &mut preview
                {
                    append_preview(samples, &pcm);
                    if samples.len() == protocol::AUDIO_TEST_SAMPLES
                        && let Some((reply, samples)) = preview.take()
                    {
                        let _ = reply.send(samples);
                    }
                }
                let packets = encoder.encode(pts, &pcm)?;
                let mut buffer = buffer.lock().unwrap();
                for (pts, data) in packets {
                    buffer.push_audio(
                        index,
                        Packet {
                            pts,
                            data: Bytes::from(data),
                            keyframe: true,
                        },
                    );
                }
            }
            emitted += FRAME as u64;
        }

        thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}

struct Source {
    input: Input,
    gain: f32,
    client: IAudioClient,
    capture: IAudioCaptureClient,
    timeline: Timeline,
}

impl Source {
    fn open(input: Input, gain: f32, emitted: u64, mic_device: Option<&str>) -> Result<Self> {
        unsafe {
            let client: IAudioClient = match input {
                Input::Process(pid, exclude) => process::activate(pid, exclude)?,
                _ => {
                    let enumerator: IMMDeviceEnumerator =
                        CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
                    let device = match (input, mic_device) {
                        (Input::Mic, Some(id)) => enumerator
                            .GetDevice(&HSTRING::from(id))
                            .context("the chosen microphone isn't connected")?,
                        (Input::Mic, None) => enumerator
                            .GetDefaultAudioEndpoint(eCapture, eConsole)
                            .context("no default microphone")?,
                        _ => enumerator
                            .GetDefaultAudioEndpoint(eRender, eConsole)
                            .context("no default output device")?,
                    };
                    device.Activate(CLSCTX_ALL, None)?
                }
            };
            // Ask for 48 kHz stereo float regardless of the device format; WASAPI converts for us.
            let format = WAVEFORMATEXTENSIBLE {
                Format: WAVEFORMATEX {
                    wFormatTag: WAVE_FORMAT_EXTENSIBLE as u16,
                    nChannels: CHANNELS as u16,
                    nSamplesPerSec: SAMPLE_RATE,
                    nAvgBytesPerSec: SAMPLE_RATE * 8,
                    nBlockAlign: 8,
                    wBitsPerSample: 32,
                    cbSize: 22,
                },
                Samples: WAVEFORMATEXTENSIBLE_0 {
                    wValidBitsPerSample: 32,
                },
                dwChannelMask: SPEAKER_FRONT_LEFT | SPEAKER_FRONT_RIGHT,
                SubFormat: KSDATAFORMAT_SUBTYPE_IEEE_FLOAT,
            };
            let mut flags =
                AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
            if input != Input::Mic {
                flags |= AUDCLNT_STREAMFLAGS_LOOPBACK;
            }
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                flags,
                2_000_000,
                0,
                &format.Format,
                None,
            )?;
            let capture: IAudioCaptureClient = client.GetService()?;
            client.Start()?;
            Ok(Self {
                input,
                gain,
                client,
                capture,
                timeline: Timeline::new(emitted),
            })
        }
    }

    fn read(&mut self, start: i64, emitted: u64) -> Result<()> {
        unsafe {
            while self.capture.GetNextPacketSize()? > 0 {
                let mut data = std::ptr::null_mut();
                let mut frames = 0;
                let mut flags = 0;
                let mut qpc = 0u64;
                self.capture
                    .GetBuffer(&mut data, &mut frames, &mut flags, None, Some(&mut qpc))?;

                let pos = if flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32 != 0 {
                    self.timeline.next_pos
                } else {
                    ((qpc as i64 - start).max(0) as i128 * SAMPLE_RATE as i128
                        / HNS_PER_SEC as i128) as u64
                };
                let samples = if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null()
                {
                    None
                } else {
                    Some(std::slice::from_raw_parts(
                        data as *const f32,
                        frames as usize * CHANNELS,
                    ))
                };
                self.timeline.place(pos, frames as u64, samples, emitted);
                self.capture.ReleaseBuffer(frames)?;
            }
        }
        Ok(())
    }

    fn take(&mut self, emitted: u64, mix: &mut [f32; FRAME * CHANNELS]) {
        self.timeline.take(emitted, mix, self.gain);
    }
}

/// A source's samples positioned on the shared mix timeline.
struct Timeline {
    /// Interleaved stereo; the front sample is at frame `emitted` of the mix timeline.
    samples: VecDeque<f32>,
    /// Timeline frame just past the last buffered sample.
    next_pos: u64,
}

impl Timeline {
    fn new(emitted: u64) -> Self {
        Self {
            samples: VecDeque::new(),
            next_pos: emitted,
        }
    }

    fn place(&mut self, pos: u64, frames: u64, samples: Option<&[f32]>, emitted: u64) {
        // A device can return a discontinuous timestamp before its stream is reopened.
        // Bound the silence allocation independently of the device clock.
        if pos.saturating_sub(emitted) > MAX_BACKLOG || pos + frames <= emitted {
            return;
        }
        let mut skip = 0;
        if pos > self.next_pos {
            // Loopback delivers nothing while the system is silent, so gaps are real silence.
            let gap = (pos - self.next_pos) as usize * CHANNELS;
            self.samples.extend(std::iter::repeat_n(0.0, gap));
            self.next_pos = pos;
        } else if self.next_pos - pos > MAX_JITTER_FRAMES {
            skip = (self.next_pos - pos).min(frames);
        }
        let range = skip as usize * CHANNELS..frames as usize * CHANNELS;
        match samples {
            Some(samples) => self.samples.extend(&samples[range]),
            None => self.samples.extend(std::iter::repeat_n(0.0, range.len())),
        }
        self.next_pos += frames - skip;
    }

    fn take(&mut self, emitted: u64, mix: &mut [f32; FRAME * CHANNELS], gain: f32) {
        for out in mix.iter_mut() {
            *out += self.samples.pop_front().unwrap_or(0.0) * gain;
        }
        self.next_pos = self.next_pos.max(emitted + FRAME as u64);
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        let _ = unsafe { self.client.Stop() };
    }
}

struct AacEncoder {
    transform: IMFTransform,
    output_size: u32,
}

impl AacEncoder {
    fn new() -> Result<Self> {
        let input = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Audio,
            guidSubtype: MFAudioFormat_PCM,
        };
        let output = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Audio,
            guidSubtype: MFAudioFormat_AAC,
        };
        let activates = enum_transforms(
            MFT_CATEGORY_AUDIO_ENCODER,
            MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER,
            &input,
            Some(&output),
        )?;
        let activate = activates
            .first()
            .ok_or_else(|| anyhow!("no AAC encoder installed"))?;
        let transform: IMFTransform = unsafe { activate.ActivateObject()? };

        unsafe {
            let output = MFCreateMediaType()?;
            output.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            output.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)?;
            output.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
            output.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, SAMPLE_RATE)?;
            output.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, CHANNELS as u32)?;
            output.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, AAC_BITRATE / 8)?;
            output.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0)?;
            output.SetUINT32(&MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, 0x29)?;
            transform
                .SetOutputType(0, &output, 0)
                .context("AAC encoder rejected output type")?;

            let input = MFCreateMediaType()?;
            input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            input.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
            input.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
            input.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, SAMPLE_RATE)?;
            input.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, CHANNELS as u32)?;
            input.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, (CHANNELS * 2) as u32)?;
            input.SetUINT32(
                &MF_MT_AUDIO_AVG_BYTES_PER_SECOND,
                SAMPLE_RATE * (CHANNELS * 2) as u32,
            )?;
            transform
                .SetInputType(0, &input, 0)
                .context("AAC encoder rejected PCM input")?;

            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            let output_size = transform.GetOutputStreamInfo(0)?.cbSize.max(8192);
            Ok(Self {
                transform,
                output_size,
            })
        }
    }

    fn encode(&mut self, pts: i64, pcm: &[i16]) -> Result<Vec<(i64, Vec<u8>)>> {
        let bytes = pcm.len() * 2;
        let duration = (pcm.len() / CHANNELS) as i64 * HNS_PER_SEC / SAMPLE_RATE as i64;
        let mut packets = Vec::new();
        unsafe {
            let buffer = MFCreateMemoryBuffer(bytes as u32)?;
            let mut data = std::ptr::null_mut();
            buffer.Lock(&mut data, None, None)?;
            std::ptr::copy_nonoverlapping(pcm.as_ptr() as *const u8, data, bytes);
            buffer.Unlock()?;
            buffer.SetCurrentLength(bytes as u32)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(pts)?;
            sample.SetSampleDuration(duration)?;
            self.transform
                .ProcessInput(0, &sample, 0)
                .context("encoding audio")?;

            loop {
                let out = MFCreateSample()?;
                out.AddBuffer(&MFCreateMemoryBuffer(self.output_size)?)?;
                let mut buffers = [MFT_OUTPUT_DATA_BUFFER {
                    dwStreamID: 0,
                    pSample: std::mem::ManuallyDrop::new(Some(out.clone())),
                    dwStatus: 0,
                    pEvents: std::mem::ManuallyDrop::new(None),
                }];
                let mut status = 0;
                let result = self.transform.ProcessOutput(0, &mut buffers, &mut status);
                std::mem::ManuallyDrop::drop(&mut buffers[0].pSample);
                std::mem::ManuallyDrop::drop(&mut buffers[0].pEvents);
                match result {
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => break,
                    Err(e) => return Err(e).context("reading encoded audio"),
                    Ok(()) => packets.push((out.GetSampleTime()?, copy_sample(&out)?)),
                }
            }
        }
        Ok(packets)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_resume_gap_cannot_allocate_hours_of_silence() {
        let target = mix_target(3600 * HNS_PER_SEC, 0);
        let mut timeline = Timeline::new(0);
        timeline.place(target, 1, Some(&ones(1)), 0);
        assert!(timeline.samples.is_empty());
        let mut fresh = Timeline::new(target);
        fresh.place(target, 1, Some(&ones(1)), target);
        assert_eq!(fresh.samples.len(), CHANNELS);
    }

    #[test]
    fn preview_preserves_gain_and_stops_at_five_seconds() {
        let mut sample = Vec::new();
        append_preview(&mut sample, &[-1200, 800, 0, 800, -800, -400, -200, -200]);
        assert_eq!(sample, [100, -400]);
        for _ in 0..240 {
            append_preview(&mut sample, &[i16::MIN; FRAME * 2]);
        }
        assert_eq!(sample.len(), protocol::AUDIO_TEST_SAMPLES);
        assert_eq!(sample.last(), Some(&i16::MIN));
        let mut message = Vec::new();
        protocol::write_message(&mut message, &protocol::Response::AudioSample(sample)).unwrap();
        assert!(message.len() <= 1024 * 1024);
    }

    #[test]
    fn silence_is_distinct_from_a_missing_source_and_recovers() {
        let mut slot = Slot::new(Channel::Mic, 1.);
        assert_eq!(slot.meter.state, AudioState::Waiting);
        for _ in 0..235 {
            slot.measure(&[0.; FRAME * 2]);
        }
        assert_eq!(slot.meter.state, AudioState::Silent);
        slot.measure(&[-0.75, 0.25]);
        assert_eq!(slot.meter.state, AudioState::Active);
        assert_eq!(slot.meter.peak, 0.75);
    }

    #[test]
    fn game_capture_never_falls_back_to_desktop_audio() {
        let config = Config {
            audio_target: AudioTarget::Game,
            ..Default::default()
        };
        assert_eq!(Channel::System.target(&config, None).unwrap(), None);
        assert_eq!(
            Channel::System.target(&config, Some(43)).unwrap(),
            Some(Input::Process(43, false))
        );
    }

    fn ones(frames: usize) -> Vec<f32> {
        vec![1.0; frames * CHANNELS]
    }

    #[test]
    fn gap_before_packet_is_filled_with_silence() {
        let mut timeline = Timeline::new(0);
        timeline.place(100, 10, Some(&ones(10)), 0);
        assert_eq!(timeline.next_pos, 110);
        assert_eq!(timeline.samples.len(), 110 * CHANNELS);
        assert_eq!(timeline.samples[0], 0.0);
        assert_eq!(timeline.samples[100 * CHANNELS], 1.0);
    }

    #[test]
    fn small_jitter_is_treated_as_contiguous() {
        let mut timeline = Timeline::new(0);
        timeline.place(0, 480, Some(&ones(480)), 0);
        timeline.place(470, 480, Some(&ones(480)), 0);
        assert_eq!(timeline.next_pos, 960);
    }

    #[test]
    fn large_overlap_drops_the_repeated_part() {
        let mut timeline = Timeline::new(0);
        timeline.place(0, 4800, Some(&ones(4800)), 0);
        timeline.place(0, 6000, Some(&ones(6000)), 0);
        assert_eq!(timeline.next_pos, 6000);
        assert_eq!(timeline.samples.len(), 6000 * CHANNELS);
    }

    #[test]
    fn packets_entirely_before_mix_position_are_dropped() {
        let mut timeline = Timeline::new(2048);
        timeline.place(0, 1024, Some(&ones(1024)), 2048);
        assert!(timeline.samples.is_empty());
    }

    #[test]
    fn take_pads_starved_source_and_advances_position() {
        let mut timeline = Timeline::new(0);
        timeline.place(0, 100, Some(&ones(100)), 0);
        let mut mix = [0f32; FRAME * CHANNELS];
        timeline.take(0, &mut mix, 0.5);
        assert_eq!(mix[0], 0.5);
        assert_eq!(mix[100 * CHANNELS], 0.0);
        assert_eq!(timeline.next_pos, FRAME as u64);
        assert!(timeline.samples.is_empty());
    }
}
