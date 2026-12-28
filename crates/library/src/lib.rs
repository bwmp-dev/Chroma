pub mod batch;
pub mod browse;
pub mod clips;
pub mod editing;
#[cfg_attr(windows, path = "platform/windows.rs")]
#[cfg_attr(target_os = "linux", path = "platform/linux.rs")]
pub mod platform;
pub mod recorder;
pub mod selection;
pub mod session;
pub mod thumbnail;
