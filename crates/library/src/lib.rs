#[cfg(windows)]
pub mod audio_test;
pub mod batch;
pub mod browse;
pub mod clips;
pub mod config;
pub mod editing;
pub mod game_icon;
pub mod game_list;
#[cfg_attr(target_os = "linux", path = "platform/meter.rs")]
pub mod meter;
#[cfg_attr(windows, path = "platform/windows.rs")]
#[cfg_attr(target_os = "linux", path = "platform/linux.rs")]
pub mod platform;
pub mod preview;
pub mod recorder;
pub mod selection;
pub mod session;
pub mod thumbnail;
#[cfg(windows)]
pub mod update;
