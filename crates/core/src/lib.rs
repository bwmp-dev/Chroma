use std::io::{self, BufReader, Read, Write};

use anyhow::{Context, Result, ensure};
use protocol::{
    AudioDevice, Capabilities, Check, Config, Frame, Mode, OpenWindow, Request, Response,
    Screenshot, SourceChoice, Status,
};

pub trait Replay: Send + Sync {
    fn replay_enabled(&self) -> bool;
    fn status(&self) -> Status;
    fn test_audio(&self) -> Result<Vec<i16>>;
    fn save(&self) -> Result<std::path::PathBuf>;
    fn start_recording(&self) -> Result<()>;
    fn stop_recording(&self) -> Result<std::path::PathBuf>;
    fn config(&self) -> Config;
    fn configure(&self, config: Config) -> Result<()>;
    fn windows(&self) -> Result<Vec<OpenWindow>>;
    fn games(&self) -> Result<Vec<protocol::GameInfo>>;
    fn set_source(&self, source: SourceChoice) -> Result<()>;
    fn monitors(&self) -> Result<Vec<String>>;
    fn microphones(&self) -> Result<Vec<AudioDevice>>;
    fn diagnostics(&self) -> Vec<Check>;
}

pub trait Screenshots: Send + Sync {
    fn modes(&self) -> &[Mode];
    fn has_desktop_frame(&self) -> bool;
    fn desktop_frame(&self) -> Result<Frame>;
    fn start(&self, shot: Screenshot) -> Result<()>;
}

pub struct Service {
    pub replay: Option<Box<dyn Replay>>,
    pub screenshots: Box<dyn Screenshots>,
}

impl Service {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            version: protocol::VERSION,
            replay: self.replay.as_ref().is_some_and(|r| r.replay_enabled()),
            configurable_replay: self.replay.is_some(),
            per_app_audio: cfg!(windows) && self.replay.is_some(),
            file_recording: self.replay.as_ref().is_some_and(|r| r.replay_enabled()),
            screenshot_modes: self.screenshots.modes().to_vec(),
            desktop_frame: self.screenshots.has_desktop_frame(),
        }
    }

    fn dispatch(&self, request: Request) -> Result<Response> {
        let recorder = || {
            self.replay
                .as_deref()
                .context("Replay is unavailable in this session")
        };
        let shots = &self.screenshots;
        Ok(match request {
            Request::Capabilities => Response::Capabilities(self.capabilities()),
            Request::DesktopFrame => {
                ensure!(
                    shots.has_desktop_frame(),
                    "This session requires the system screenshot picker"
                );
                Response::Frame(shots.desktop_frame()?)
            }
            Request::Screenshot(shot) => {
                ensure!(
                    shots.modes().contains(&shot.mode),
                    "Screenshot mode unavailable in this session"
                );
                ensure!(
                    shot.delay_seconds <= protocol::MAX_SCREENSHOT_DELAY,
                    "A screenshot can wait up to {} seconds",
                    protocol::MAX_SCREENSHOT_DELAY
                );
                shots.start(shot)?;
                Response::ScreenshotStarted
            }
            Request::Status => {
                let mut status = self.replay.as_ref().map(|r| r.status()).unwrap_or_default();
                status.capabilities = self.capabilities();
                Response::Status(status)
            }
            Request::TestAudio => Response::AudioSample(recorder()?.test_audio()?),
            Request::SaveClip => Response::ClipSaved(recorder()?.save()?),
            Request::StartRecording => {
                recorder()?.start_recording()?;
                Response::Ok
            }
            Request::StopRecording => Response::ClipSaved(recorder()?.stop_recording()?),
            Request::GetConfig => Response::Config(recorder()?.config()),
            Request::SetConfig(config) => {
                config.validate().map_err(anyhow::Error::msg)?;
                recorder()?.configure(*config)?;
                Response::Ok
            }
            Request::SetSource(choice) => {
                recorder()?.set_source(choice)?;
                Response::Ok
            }
            Request::ListGames => Response::Games(recorder()?.games()?),
            Request::ListWindows => Response::Windows(recorder()?.windows()?),
            Request::ListMonitors => Response::Monitors(recorder()?.monitors()?),
            Request::ListMicrophones => Response::Microphones(recorder()?.microphones()?),
            Request::Diagnostics => Response::Diagnostics(recorder()?.diagnostics()),
        })
    }

    pub fn handle(&self, request: Request) -> Response {
        self.dispatch(request)
            .unwrap_or_else(|error| Response::Error(format!("{error:#}")))
    }

    pub fn serve(&self, reader: impl Read, mut writer: impl Write) -> io::Result<()> {
        let mut reader = BufReader::new(reader);
        loop {
            let request = match protocol::read_message(&mut reader) {
                Ok(Some(request)) => request,
                Ok(None) => return Ok(()),
                Err(error) if error.kind() == io::ErrorKind::InvalidData => {
                    return protocol::write_response(
                        &mut writer,
                        &Response::Error("Invalid Chroma request".into()),
                    );
                }
                Err(error) => return Err(error),
            };
            protocol::write_response(&mut writer, &self.handle(request))?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Picker;
    impl Screenshots for Picker {
        fn modes(&self) -> &[Mode] {
            &[Mode::Region]
        }
        fn has_desktop_frame(&self) -> bool {
            false
        }
        fn desktop_frame(&self) -> Result<Frame> {
            panic!("private frames are not supported")
        }
        fn start(&self, shot: Screenshot) -> Result<()> {
            assert_eq!(
                shot,
                Screenshot {
                    mode: Mode::Region,
                    save: true,
                    delay_seconds: 0,
                }
            );
            Ok(())
        }
    }

    #[test]
    fn picker_only_backend_rejects_unsupported_commands_and_keeps_serving() {
        let service = Service {
            replay: None,
            screenshots: Box::new(Picker),
        };
        let input = b"\"Capabilities\"\n\"SaveClip\"\n\"DesktopFrame\"\n{\"Screenshot\":{\"mode\":\"active\"}}\n{\"Screenshot\":{\"mode\":\"region\",\"save\":true}}\n";
        let mut replies = Vec::new();
        service.serve(&input[..], &mut replies).unwrap();
        let mut wire = replies.as_slice();
        let Response::Capabilities(features) = protocol::read_response(&mut wire, false).unwrap()
        else {
            panic!()
        };
        assert_eq!(features.version, 1);
        assert!(!features.replay && !features.desktop_frame);
        assert_eq!(features.screenshot_modes, [Mode::Region]);
        for _ in 0..3 {
            assert!(matches!(
                protocol::read_response(&mut wire, false).unwrap(),
                Response::Error(_)
            ));
        }
        assert!(matches!(
            protocol::read_response(&mut wire, false).unwrap(),
            Response::ScreenshotStarted
        ));
        assert!(wire.is_empty());
    }

    #[test]
    fn invalid_input_cannot_invoke_an_action() {
        let service = Service {
            replay: None,
            screenshots: Box::new(Picker),
        };
        for data in [
            b"\"SaveClip\"".to_vec(),
            vec![b'a'; 1024 * 1024 + 2],
            b"{\"Screenshot\":{\"mode\":\"region\",\"exec\":\"bad\"}}\n".to_vec(),
        ] {
            let mut replies = Vec::new();
            service.serve(&data[..], &mut replies).unwrap();
            assert!(matches!(
                protocol::read_response(&mut replies.as_slice(), false).unwrap(),
                Response::Error(_)
            ));
        }
    }
}
