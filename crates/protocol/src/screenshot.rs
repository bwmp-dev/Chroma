use std::io::{self, BufRead, Write};

use crate::{Response, read_message, write_message};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Region,
    Controls,
    Active,
    /// The area of the last screenshot.
    LastRegion,
    /// The monitor under the pointer.
    FullScreen,
}

impl Mode {
    const ALL: [Self; 5] = [
        Self::Region,
        Self::Controls,
        Self::Active,
        Self::LastRegion,
        Self::FullScreen,
    ];

    /// What the command line calls it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Region => "region",
            Self::Controls => "controls",
            Self::Active => "active",
            Self::LastRegion => "last-region",
            Self::FullScreen => "full-screen",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|mode| mode.name() == name)
    }
}

/// The longest wait before a screenshot, as another can't be taken meanwhile.
pub const MAX_SCREENSHOT_DELAY: u32 = 60;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Screenshot {
    pub mode: Mode,
    #[serde(default)]
    pub save: bool,
    /// Seconds to wait first. Left out when zero, as older recorders don't know it.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub delay_seconds: u32,
}

impl From<Mode> for Screenshot {
    fn from(mode: Mode) -> Self {
        Self {
            mode,
            save: false,
            delay_seconds: 0,
        }
    }
}

fn is_zero(number: &u32) -> bool {
    *number == 0
}

#[derive(Default, Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Capabilities {
    pub version: u32,
    pub replay: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub configurable_replay: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub per_app_audio: bool,
    /// Whether what is captured can be recorded to a file.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub file_recording: bool,
    pub screenshot_modes: Vec<Mode>,
    pub desktop_frame: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Point {
    pub x: u32,
    pub y: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Frame {
    pub origin: (i32, i32),
    pub pointer: Point,
    pub width: u32,
    pub height: u32,
    // Top-down BGRX8 immediately after the JSON line. No screenshot is persisted to disk.
    #[serde(skip)]
    pub pixels: Vec<u32>,
}

impl Frame {
    pub fn pixel_count(width: u32, height: u32) -> io::Result<usize> {
        width
            .checked_mul(height)
            .filter(|count| (1..=64 * 1024 * 1024).contains(count))
            .map(|count| count as usize)
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid desktop frame dimensions",
                )
            })
    }

    fn validate(&self) -> io::Result<usize> {
        if self.pointer.x >= self.width || self.pointer.y >= self.height {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid desktop cursor",
            ));
        }
        Self::pixel_count(self.width, self.height)
    }
}

pub fn write_response(writer: &mut impl Write, response: &Response) -> io::Result<()> {
    if let Response::Frame(frame) = response {
        if frame.validate()? != frame.pixels.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid desktop pixel count",
            ));
        }
        write_message(writer, response)?;
        #[cfg(target_endian = "little")]
        writer.write_all(bytemuck::cast_slice(&frame.pixels))?;
        #[cfg(target_endian = "big")]
        for pixel in &frame.pixels {
            writer.write_all(&pixel.to_le_bytes())?;
        }
        writer.flush()
    } else {
        write_message(writer, response)
    }
}

pub fn read_response(reader: &mut impl BufRead, frame_requested: bool) -> io::Result<Response> {
    let mut response = read_message(reader)?.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "Chroma service closed the connection",
        )
    })?;
    if let Response::Frame(frame) = &mut response {
        if !frame_requested {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unexpected desktop frame",
            ));
        }
        let count = frame.validate()?;
        frame.pixels.resize(count, 0);
        reader.read_exact(bytemuck::cast_slice_mut(&mut frame.pixels))?;
        #[cfg(target_endian = "big")]
        for pixel in &mut frame.pixels {
            *pixel = u32::from_le(*pixel);
        }
    }
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binary_frames_preserve_the_next_message_and_negative_screen_coordinates() {
        let frame = Frame {
            origin: (-1920, 0),
            pointer: Point { x: 1, y: 0 },
            width: 2,
            height: 1,
            pixels: vec![0x12340a, 0x00ff33],
        };
        let mut data = Vec::new();
        write_response(&mut data, &Response::Frame(frame.clone())).unwrap();
        assert!(data.ends_with(&[10, 52, 18, 0, 51, 255, 0, 0]));
        assert!(read_response(&mut &data[..data.len() - 1], true).is_err());
        assert!(read_response(&mut &data[..], false).is_err());
        write_response(&mut data, &Response::Ok).unwrap();
        let mut wire = data.as_slice();
        let Response::Frame(got) = read_response(&mut wire, true).unwrap() else {
            panic!()
        };
        assert_eq!(got.origin, frame.origin);
        assert_eq!(got.pixels, frame.pixels);
        assert!(matches!(
            read_response(&mut wire, false).unwrap(),
            Response::Ok
        ));
    }

    #[test]
    fn a_screenshot_without_a_delay_is_one_older_recorders_understand() {
        let mut shot = Screenshot::from(Mode::Region);
        let json = serde_json::to_string(&shot).unwrap();
        assert_eq!(json, r#"{"mode":"region","save":false}"#);
        assert_eq!(serde_json::from_str::<Screenshot>(&json).unwrap(), shot);
        shot.delay_seconds = 5;
        let json = serde_json::to_string(&shot).unwrap();
        assert_eq!(serde_json::from_str::<Screenshot>(&json).unwrap(), shot);
    }

    #[test]
    fn every_mode_is_found_by_its_name() {
        for mode in Mode::ALL {
            assert_eq!(Mode::from_name(mode.name()), Some(mode));
        }
        assert_eq!(Mode::from_name("window"), None);
    }

    #[test]
    fn rejects_excessive_frames_before_allocating() {
        assert!(Frame::pixel_count(0, 1080).is_err());
        assert!(Frame::pixel_count(16384, 16384).is_err());
        assert!(Frame::pixel_count(u32::MAX, 2).is_err());
    }
}
