use protocol::{Check, Config, Status};

pub fn run(config: &Config, status: &Status, voice_error: Option<String>) -> Vec<Check> {
    let result = media::linux::initialize();
    let encoders = if result.is_ok() {
        crate::pipeline::available_encoders(crate::engine::codec(config.codec))
    } else {
        Vec::new()
    };
    let audio = crate::devices::microphones();
    let folder = std::fs::create_dir_all(&config.clips_dir).and_then(|()| {
        let path = config
            .clips_dir
            .join(format!(".chroma-write-check-{}", std::process::id()));
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        drop(file);
        std::fs::remove_file(path)
    });
    let mut checks = vec![
        Check {
            name: "Recording".into(),
            ok: status.recording && status.error.is_none(),
            detail: status
                .error
                .clone()
                .unwrap_or_else(|| status.source.clone()),
        },
        Check {
            name: "GStreamer".into(),
            ok: result.is_ok(),
            detail: result.err().map_or_else(
                || gstreamer::version_string().to_string(),
                |error| format!("{error:#}"),
            ),
        },
        Check {
            name: format!("{} encoder", config.codec.label()),
            ok: !encoders.is_empty(),
            detail: if let Some(encoder) = &status.encoder {
                let device = if encoder.hardware { "GPU" } else { "CPU" };
                format!("Using {} on the {device}", encoder.name)
            } else if encoders.is_empty() {
                "Install GStreamer va, nvcodec or x264 (H.264 only)".into()
            } else {
                format!(
                    "Available: {}. Recording must start to verify the driver.",
                    encoders.join(", ")
                )
            },
        },
        Check {
            name: "Audio server".into(),
            ok: audio.is_ok(),
            detail: audio.map_or_else(
                |error| format!("{error:#}"),
                |devices| format!("{} microphones available", devices.len()),
            ),
        },
        Check {
            name: "Clips folder".into(),
            ok: folder.is_ok(),
            detail: folder.map_or_else(
                |error| error.to_string(),
                |()| config.clips_dir.display().to_string(),
            ),
        },
    ];
    if config.voice_clip {
        checks.push(Check {
            name: "Local speech".into(),
            ok: voice_error.is_none(),
            detail: voice_error.unwrap_or_else(|| "Vosk microphone recognition is running".into()),
        });
    }
    checks
}
