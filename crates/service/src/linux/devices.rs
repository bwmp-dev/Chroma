use anyhow::{Context, Result, bail};
use protocol::AudioDevice;
use std::process::Command;

pub fn pulse(args: &[&str]) -> Result<String> {
    let output = Command::new("pactl")
        .args(args)
        .output()
        .context("install pulseaudio-utils (pactl) for audio device discovery")?;
    if !output.status.success() {
        bail!(
            "audio server: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

pub fn microphones() -> Result<Vec<AudioDevice>> {
    let sources: Vec<serde_json::Value> =
        serde_json::from_str(&pulse(&["--format=json", "list", "sources"])?)?;
    Ok(sources
        .into_iter()
        .filter_map(|source| {
            let id = source.get("name")?.as_str()?;
            if id.ends_with(".monitor") {
                return None;
            }
            Some(AudioDevice {
                id: id.into(),
                name: source
                    .get("description")
                    .and_then(|name| name.as_str())
                    .unwrap_or(id)
                    .into(),
            })
        })
        .collect())
}

pub fn desktop_source() -> Result<String> {
    Ok(format!("{}.monitor", pulse(&["get-default-sink"])?))
}
