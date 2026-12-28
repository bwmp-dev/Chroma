use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};

use crate::linux::Event;
use anyhow::{Context, Result, bail};
use chrono::Local;
use gst::prelude::*;
use gstreamer as gst;
use gstreamer_app::AppSink;
use libloading::Library;
use media::linux::{PipelineGuard, check_bus};
use protocol::{HeardPhrase, VoicePhrase};

pub struct VoiceTrigger {
    stop: mpsc::Sender<()>,
    worker: Option<JoinHandle<()>>,
    error: Arc<Mutex<Option<String>>>,
    heard: Arc<Mutex<Option<HeardPhrase>>>,
}

impl VoiceTrigger {
    pub fn start(
        phrases: &[VoicePhrase],
        device: Option<String>,
        events: mpsc::Sender<Event>,
    ) -> Result<Self> {
        let model = protocol::config_path().with_file_name("speech-model");
        if !model.is_dir() {
            bail!(
                "install a Vosk speech model in {} and install libvosk.so to use local voice clipping",
                model.display()
            );
        }
        let (stop, receiver) = mpsc::channel();
        let (ready, startup) = mpsc::channel();
        let error = Arc::new(Mutex::new(None));
        let heard = Arc::new(Mutex::new(None));
        let worker = {
            let (phrases, error, heard) = (phrases.to_vec(), error.clone(), heard.clone());
            thread::Builder::new().name("voice".into()).spawn(move || {
                let result = (|| -> Result<()> {
                    media::linux::initialize()?;
                    let model = CString::new(model.as_os_str().as_encoded_bytes())?;
                    let mut recognizer = Recognizer::open(&model)?;
                    let source = gst::ElementFactory::make("pulsesrc").build()?;
                    if let Some(device) = device {
                        source.set_property("device", device);
                    }
                    let pipeline = gst::Pipeline::new();
                    let guard = PipelineGuard(pipeline.clone().upcast());
                    let convert = gst::ElementFactory::make("audioconvert").build()?;
                    let resample = gst::ElementFactory::make("audioresample").build()?;
                    let sink = AppSink::builder()
                        .sync(false)
                        .max_buffers(10)
                        .caps(
                            &gst::Caps::builder("audio/x-raw")
                                .field("format", "S16LE")
                                .field("rate", 16000i32)
                                .field("channels", 1i32)
                                .field("layout", "interleaved")
                                .build(),
                        )
                        .build();
                    pipeline.add_many([&source, &convert, &resample, sink.upcast_ref()])?;
                    gst::Element::link_many([&source, &convert, &resample, sink.upcast_ref()])?;
                    pipeline.set_state(gst::State::Playing)?;
                    let _ = ready.send(Ok(()));
                    while matches!(receiver.try_recv(), Err(mpsc::TryRecvError::Empty)) {
                        check_bus(&guard.0)?;
                        let Some(sample) = sink.try_pull_sample(gst::ClockTime::from_mseconds(200))
                        else {
                            continue;
                        };
                        let data = sample
                            .buffer()
                            .context("speech input has no audio")?
                            .map_readable()?;
                        if let Some(text) = recognizer.accept(&data)? {
                            let seconds = phrases
                                .iter()
                                .find(|phrase| normalize(&phrase.phrase) == text)
                                .map(|phrase| phrase.seconds.unwrap_or(0));
                            *heard.lock().unwrap() = Some(HeardPhrase {
                                text,
                                accepted: seconds.is_some(),
                                at: Local::now().format("%H:%M:%S").to_string(),
                            });
                            if let Some(seconds) = seconds {
                                events.send(Event::SaveVoice(seconds))?;
                            }
                        }
                    }
                    Ok(())
                })();
                if let Err(failure) = result {
                    let message = format!("{failure:#}");
                    let _ = ready.send(Err(message.clone()));
                    crate::util::log(&format!("voice: {message}"));
                    *error.lock().unwrap() = Some(message);
                }
            })?
        };
        if let Err(message) = startup
            .recv()
            .context("speech worker stopped during startup")?
        {
            let _ = worker.join();
            bail!("{message}");
        }
        Ok(Self {
            stop,
            worker: Some(worker),
            error,
            heard,
        })
    }
    pub fn error(&self) -> Option<String> {
        self.error.lock().unwrap().clone()
    }
    pub fn last_heard(&self) -> Option<HeardPhrase> {
        self.heard.lock().unwrap().clone()
    }
}

impl Drop for VoiceTrigger {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn normalize(text: &str) -> String {
    text.chars()
        .filter(|ch| !ch.is_ascii_punctuation())
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

type ModelNew = unsafe extern "C" fn(*const c_char) -> *mut c_void;
type RecognizerNew = unsafe extern "C" fn(*mut c_void, f32) -> *mut c_void;
type Free = unsafe extern "C" fn(*mut c_void);
type Accept = unsafe extern "C" fn(*mut c_void, *const c_char, c_int) -> c_int;
type Words = unsafe extern "C" fn(*mut c_void, c_int);
type GetResult = unsafe extern "C" fn(*mut c_void) -> *const c_char;

struct Recognizer {
    _library: Library,
    model: *mut c_void,
    recognizer: *mut c_void,
    free_model: Free,
    free_recognizer: Free,
    accept: Accept,
    result: GetResult,
}

impl Recognizer {
    fn open(path: &CStr) -> Result<Self> {
        // The library outlives every function pointer and both objects allocated through its C API.
        unsafe {
            let library = Library::new("libvosk.so")
                .context("loading libvosk.so for local speech recognition")?;
            let model_new: ModelNew = *library.get(b"vosk_model_new\0")?;
            let recognizer_new: RecognizerNew = *library.get(b"vosk_recognizer_new\0")?;
            let free_model: Free = *library.get(b"vosk_model_free\0")?;
            let free_recognizer: Free = *library.get(b"vosk_recognizer_free\0")?;
            let accept: Accept = *library.get(b"vosk_recognizer_accept_waveform\0")?;
            let result: GetResult = *library.get(b"vosk_recognizer_result\0")?;
            let set_words: Words = *library.get(b"vosk_recognizer_set_words\0")?;
            let model = model_new(path.as_ptr());
            if model.is_null() {
                bail!("Vosk could not load the speech model");
            }
            let recognizer = recognizer_new(model, 16000.0);
            if recognizer.is_null() {
                free_model(model);
                bail!("Vosk could not create the speech recognizer");
            }
            set_words(recognizer, 1);
            Ok(Self {
                _library: library,
                model,
                recognizer,
                free_model,
                free_recognizer,
                accept,
                result,
            })
        }
    }

    fn accept(&mut self, data: &[u8]) -> Result<Option<String>> {
        let accepted = unsafe {
            (self.accept)(
                self.recognizer,
                data.as_ptr().cast(),
                data.len().try_into()?,
            )
        };
        if accepted < 0 {
            bail!("Vosk rejected the microphone audio");
        }
        if accepted == 0 {
            return Ok(None);
        }
        let pointer = unsafe { (self.result)(self.recognizer) };
        if pointer.is_null() {
            bail!("Vosk returned no recognition result");
        }
        let response: serde_json::Value =
            serde_json::from_slice(unsafe { CStr::from_ptr(pointer) }.to_bytes())?;
        let confident = response
            .get("result")
            .and_then(|words| words.as_array())
            .is_some_and(|words| {
                !words.is_empty()
                    && words.iter().all(|word| {
                        word.get("conf")
                            .and_then(|conf| conf.as_f64())
                            .is_some_and(|conf| conf >= 0.8)
                    })
            });
        Ok(confident
            .then(|| {
                normalize(
                    response
                        .get("text")
                        .and_then(|text| text.as_str())
                        .unwrap_or_default(),
                )
            })
            .filter(|text| !text.is_empty()))
    }
}

impl Drop for Recognizer {
    fn drop(&mut self) {
        unsafe {
            (self.free_recognizer)(self.recognizer);
            (self.free_model)(self.model);
        }
    }
}
