#[cfg(any(windows, target_os = "linux"))]
pub mod annotate;
#[cfg(any(windows, target_os = "linux"))]
#[path = "overlay/raster.rs"]
pub mod raster;
#[cfg(any(windows, target_os = "linux"))]
pub mod selection;
pub mod upload;
