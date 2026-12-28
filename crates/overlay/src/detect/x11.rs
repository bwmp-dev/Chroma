use super::{Frame, Rect, Target};
use anyhow::Result;
use x11rb::{
    connection::Connection,
    protocol::xproto::{AtomEnum, ConnectionExt, MapState, Window, WindowClass},
};

fn top_level(conn: &impl Connection, root: Window) -> Option<Window> {
    let atom = conn
        .intern_atom(true, b"_NET_ACTIVE_WINDOW")
        .ok()?
        .reply()
        .ok()?
        .atom;
    let active = (atom != 0)
        .then(|| {
            conn.get_property(false, root, atom, AtomEnum::WINDOW, 0, 1)
                .ok()?
                .reply()
                .ok()?
                .value32()?
                .next()
        })
        .flatten()
        .filter(|id| *id != 0);
    let mut window = active.or_else(|| Some(conn.get_input_focus().ok()?.reply().ok()?.focus))?;
    // Reparenting window managers put decorations above the focused client.
    for _ in 0..32 {
        if window <= 1 || window == root {
            break;
        }
        let parent = conn.query_tree(window).ok()?.reply().ok()?.parent;
        if parent == root {
            return Some(window);
        }
        window = parent;
    }
    None
}

fn bounds(conn: &impl Connection, root: Window, id: Window, clip: Rect) -> Option<Rect> {
    let attributes = conn.get_window_attributes(id).ok()?.reply().ok()?;
    if attributes.map_state != MapState::VIEWABLE || attributes.class == WindowClass::INPUT_ONLY {
        return None;
    }
    let geometry = conn.get_geometry(id).ok()?;
    let position = conn.translate_coordinates(id, root, 0, 0).ok()?;
    let g = geometry.reply().ok()?;
    let p = position.reply().ok()?;
    let x = i32::from(p.dst_x);
    let y = i32::from(p.dst_y);
    Rect::from_screen(
        (0, 0),
        [x, y, x + i32::from(g.width), y + i32::from(g.height)],
        clip,
    )
}

pub(super) fn snapshot(frame: &Frame, advanced: bool) -> Result<Vec<Target>> {
    let (conn, index) = x11rb::connect(None)?;
    let root = conn.setup().roots[index].root;
    let active = top_level(&conn, root);
    let desktop = Rect::at(0, 0, frame.width, frame.height);
    let mut windows = Vec::new();
    let mut budget = 2048;
    for id in conn.query_tree(root)?.reply()?.children.into_iter().rev() {
        let Some(outer) = bounds(&conn, root, id, desktop) else {
            continue;
        };
        let mut children = Vec::new();
        let mut pending = vec![(id, outer)];
        while let Some((parent, clip)) = pending.pop() {
            if budget == 0 {
                break;
            }
            let Ok(tree) = conn.query_tree(parent)?.reply() else {
                continue;
            };
            for child in tree.children.into_iter().rev().take(budget) {
                budget -= 1;
                if let Some(area) = bounds(&conn, root, child, clip) {
                    if advanced
                        || area.width() >= outer.width() / 2 && area.height() >= outer.height() / 2
                    {
                        children.push(area);
                    }
                    if advanced {
                        pending.push((child, area));
                    }
                }
            }
        }
        windows.push(Target {
            bounds: outer,
            active: Some(id) == active,
            children,
            document: None,
        });
    }
    Ok(windows)
}
