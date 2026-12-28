use super::*;

pub(super) fn scan(c: &mut Catalog) {
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        for dir in [
            ".local/share/Steam",
            ".steam/steam",
            ".var/app/com.valvesoftware.Steam/.local/share/Steam",
        ] {
            c.steam(&home.join(dir))
        }
        let data = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|p| local(p))
            .unwrap_or_else(|| home.join(".local/share"));
        desktop_files(c, &data.join("applications"));
    }
    desktop_files(c, Path::new("/usr/share/applications"));
}

pub(super) fn desktop_files(c: &mut Catalog, apps: &Path) {
    for file in files(apps).filter(|p| p.extension().is_some_and(|ext| ext == "desktop")) {
        let Some(data) = text(&file) else { continue };
        let value = |k: &str| data.lines().find_map(|line| line.strip_prefix(k));
        if !value("Categories=").is_some_and(|s| s.split(';').any(|v| v == "Game")) {
            continue;
        }
        let Some(name) = value("Name=") else { continue };
        let Some(command) = value("Exec=") else {
            continue;
        };
        let binary = if let Some(quoted) = command.trim_start().strip_prefix('"') {
            quoted.split_once('"').map(|(path, _)| path)
        } else {
            command.split_whitespace().next()
        };
        let Some(path) = binary.map(PathBuf::from) else {
            continue;
        };
        if !local(&path)
            || !path.is_file()
            || path.file_name().and_then(|n| n.to_str()).is_none_or(|s| {
                shared(s)
                    || matches!(
                        s,
                        "steam"
                            | "env"
                            | "bash"
                            | "sh"
                            | "flatpak"
                            | "lutris"
                            | "heroic"
                            | "xdg-open"
                    )
            })
        {
            continue;
        }
        let Ok(path) = path.canonicalize() else {
            continue;
        };
        if c.identify(&path, name).is_some() {
            continue;
        }
        let art = value("Icon=")
            .map(PathBuf::from)
            .filter(|p| local(p) && p.is_file());
        c.roots.entry(path.clone()).or_insert_with(|| GameInfo {
            id: format!(
                "desktop:{}",
                file.file_stem().unwrap_or_default().to_string_lossy()
            ),
            title: name.into(),
            binary: Some(path),
            artwork: art,
        });
    }
}
