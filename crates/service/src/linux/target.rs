use anyhow::{Context, Result};
use protocol::{Config, OpenWindow, Quality, SourceChoice, WindowTarget};
use x11rb::connection::Connection;
use x11rb::protocol::randr::ConnectionExt as _;
use x11rb::protocol::xproto::{AtomEnum, ConnectionExt, MapState, Window};
use x11rb::rust_connection::RustConnection;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Source {
    pub xid: u32,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub name: String,
    pub executable: Option<String>,
    path: Option<std::path::PathBuf>,
    pub quality: Quality,
}

pub fn wayland() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some()
}

fn atom(connection: &RustConnection, name: &str) -> Result<u32> {
    Ok(connection
        .intern_atom(false, name.as_bytes())?
        .reply()?
        .atom)
}

fn property(connection: &RustConnection, window: Window, name: &str) -> Result<Vec<u8>> {
    Ok(connection
        .get_property(
            false,
            window,
            atom(connection, name)?,
            AtomEnum::ANY,
            0,
            65536,
        )?
        .reply()?
        .value)
}

fn windows(connection: &RustConnection, root: u32, quality: Quality) -> Result<Vec<Source>> {
    let ids = property(connection, root, "_NET_CLIENT_LIST")?;
    let mut windows = Vec::new();
    for id in ids.as_chunks::<4>().0 {
        let xid = u32::from_ne_bytes(*id);
        let Ok(attributes) = connection.get_window_attributes(xid)?.reply() else {
            continue;
        };
        if attributes.map_state != MapState::VIEWABLE {
            continue;
        }
        let Ok(geometry) = connection.get_geometry(xid)?.reply() else {
            continue;
        };
        let pid = property(connection, xid, "_NET_WM_PID")?;
        let Some(pid) = pid.get(..4) else {
            continue;
        };
        let pid = u32::from_ne_bytes(pid.try_into()?);
        let Ok(path) = std::fs::read_link(format!("/proc/{pid}/exe")) else {
            continue;
        };
        let Some(executable) = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
        else {
            continue;
        };
        if matches!(
            executable.as_str(),
            "chroma" | "chroma-service" | "chroma-overlay"
        ) {
            continue;
        }
        let title = String::from_utf8_lossy(&property(connection, xid, "_NET_WM_NAME")?)
            .trim_end_matches('\0')
            .to_owned();
        windows.push(Source {
            xid,
            x: 0,
            y: 0,
            width: geometry.width.into(),
            height: geometry.height.into(),
            name: title,
            executable: Some(executable),
            path: Some(path),
            quality,
        });
    }
    windows.sort_by_key(|source| {
        std::cmp::Reverse(u64::from(source.width) * u64::from(source.height))
    });
    Ok(windows)
}

fn open_windows() -> Result<Vec<Source>> {
    if wayland() {
        return Ok(Vec::new());
    }
    let (connection, screen) = x11rb::connect(None)?;
    let quality = Quality {
        fps: 60,
        bitrate_kbps: 10000,
        output_height: None,
    };
    windows(&connection, connection.setup().roots[screen].root, quality)
}

pub fn running_games(catalog: &games::Catalog) -> Result<Vec<protocol::GameInfo>> {
    Ok(open_windows()?
        .into_iter()
        .filter_map(|s| catalog.identify(s.path.as_ref()?, &s.name))
        .collect())
}

pub fn list() -> Result<Vec<OpenWindow>> {
    let mut targets: Vec<OpenWindow> = Vec::new();
    for source in open_windows()? {
        if let Some(executable) = source.executable
            && !targets
                .iter()
                .any(|t| games::manual_match(&t.target, &executable, &source.name))
        {
            targets.push(OpenWindow {
                binary: source.path,
                target: WindowTarget {
                    executable,
                    title: source.name,
                    quality: None,
                },
            })
        }
    }
    Ok(targets)
}

pub fn monitors() -> Result<Vec<Source>> {
    let (connection, screen) = x11rb::connect(None)?;
    let root = &connection.setup().roots[screen];
    let quality = Quality {
        fps: 60,
        bitrate_kbps: 10000,
        output_height: None,
    };
    let mut sources = Vec::new();
    if let Ok(reply) = connection.randr_get_monitors(root.root, true)?.reply() {
        for monitor in reply.monitors {
            let name = connection.get_atom_name(monitor.name)?.reply()?.name;
            sources.push(Source {
                xid: 0,
                x: monitor.x.into(),
                y: monitor.y.into(),
                width: monitor.width.into(),
                height: monitor.height.into(),
                name: String::from_utf8_lossy(&name).into_owned(),
                executable: None,
                path: None,
                quality,
            });
        }
    }
    if sources.is_empty() {
        sources.push(Source {
            xid: 0,
            x: 0,
            y: 0,
            width: root.width_in_pixels.into(),
            height: root.height_in_pixels.into(),
            name: "Desktop".into(),
            executable: None,
            path: None,
            quality,
        });
    }
    Ok(sources)
}

pub fn select(config: &Config, choice: &SourceChoice) -> Result<Source> {
    let quality = Quality {
        fps: config.fps,
        bitrate_kbps: config.bitrate_kbps,
        output_height: config.output_height,
    };
    let monitor = || -> Result<Source> {
        let mut source = monitors()?
            .get(config.monitor as usize)
            .cloned()
            .context("selected monitor is not connected")?;
        source.quality = quality;
        Ok(source)
    };
    if matches!(choice, SourceChoice::Monitor) {
        return monitor();
    }
    let (connection, screen) = x11rb::connect(None)?;
    let root = connection.setup().roots[screen].root;
    let mut sources = windows(&connection, root, quality)?;
    let focused = property(&connection, root, "_NET_ACTIVE_WINDOW")?;
    let focused = focused
        .get(..4)
        .map(|bytes| u32::from_ne_bytes(bytes.try_into().expect("four-byte window ID")));
    sources.sort_by_key(|source| Some(source.xid) != focused);
    let catalog = crate::discovery::catalog();
    for source in &mut sources {
        let Some(path) = source.path.as_ref() else {
            continue;
        };
        let selected = match choice {
            SourceChoice::Window(w)
                if games::manual_match(
                    w,
                    source.executable.as_deref().unwrap_or_default(),
                    &source.name,
                ) =>
            {
                Some(
                    catalog
                        .target(config, path, &source.name)
                        .unwrap_or_else(|| w.clone()),
                )
            }
            SourceChoice::Window(_) => None,
            _ => catalog.target(config, path, &source.name),
        };
        if let Some(target) = selected {
            source.quality = target.quality.unwrap_or(quality);
            source.name = target.title;
            return Ok(source.clone());
        }
    }
    monitor()
}
