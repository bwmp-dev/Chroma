use super::*;
use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives};
use winreg::{RegKey, enums::*};

pub(super) fn scan(c: &mut Catalog) {
    if let Ok(key) = RegKey::predef(HKEY_CURRENT_USER).open_subkey(r"Software\Valve\Steam")
        && let Ok(root) = key.get_value::<String, _>("SteamPath")
    {
        c.steam(Path::new(&root));
    }
    if let Some(data) = std::env::var_os("PROGRAMDATA") {
        epic(
            c,
            &PathBuf::from(data).join("Epic/EpicGamesLauncher/Data/Manifests"),
        );
    }
    for hive in [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER] {
        for view in [KEY_WOW64_32KEY, KEY_WOW64_64KEY] {
            registry(c, &RegKey::predef(hive), view);
        }
    }
    let drives = unsafe { GetLogicalDrives() };
    for i in 0..26 {
        if drives & (1 << i) == 0 {
            continue;
        }
        let root = format!("{}:\\", (b'A' + i) as char);
        let wide: Vec<_> = root.encode_utf16().chain([0]).collect();
        if unsafe { GetDriveTypeW(wide.as_ptr()) } == 3 {
            xbox(c, Path::new(&root))
        }
    }
}

pub(super) fn epic(c: &mut Catalog, dir: &Path) {
    for file in files(dir).filter(|p| p.extension().is_some_and(|e| e == "item")) {
        let Some(json) =
            text(&file).and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        else {
            continue;
        };
        let get = |k: &str| json.get(k)?.as_str();
        let (Some(id), Some(name), Some(location), Some(exe)) = (
            get("AppName"),
            get("DisplayName"),
            get("InstallLocation"),
            get("LaunchExecutable"),
        ) else {
            continue;
        };
        if json["bIsIncompleteInstall"] == true
            || json["bIsApplication"] == false
            || get("MainGameAppName").is_some_and(|s| !s.is_empty() && s != id)
            || id.starts_with("UE_")
        {
            continue;
        }
        let root = PathBuf::from(location);
        let binary = relative(&root, exe);
        c.add(root, format!("epic:{id}"), name.into(), binary, None);
    }
}

fn registry(c: &mut Catalog, hive: &RegKey, view: u32) {
    for (provider, branch, folder) in [
        ("gog", r"SOFTWARE\GOG.com\Games", "path"),
        (
            "ubisoft",
            r"SOFTWARE\Ubisoft\Launcher\Installs",
            "InstallDir",
        ),
        ("ea", r"SOFTWARE\EA Games", "Install Dir"),
        (
            "uninstall",
            r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall",
            "InstallLocation",
        ),
    ] {
        let flags = KEY_READ | view;
        let Ok(parent) = hive.open_subkey_with_flags(branch, flags) else {
            continue;
        };
        for id in parent.enum_keys().filter_map(Result::ok) {
            let Ok(app) = parent.open_subkey_with_flags(&id, flags) else {
                continue;
            };
            let get = |key: &str| {
                app.get_value::<String, _>(key)
                    .ok()
                    .filter(|s| !s.is_empty())
            };
            let Some(location) = get(folder) else {
                continue;
            };
            let root = PathBuf::from(location.trim_matches('"'));
            let Some(dir) = root.file_name().and_then(|v| v.to_str()) else {
                continue;
            };
            let mut store = provider;
            if store == "uninstall" {
                let command = get("UninstallString")
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                if command.contains("battle.net")
                    && command.contains("--uid=")
                    && !command.contains("--uid=battle.net")
                {
                    store = "battlenet";
                } else if command.contains("eagameinstaller")
                    || command.contains("eainstaller.exe") && command.contains("-uninstallgame")
                {
                    store = "ea";
                } else {
                    continue;
                }
            }
            let name = get("gameName")
                .or_else(|| get("DisplayName"))
                .unwrap_or_else(|| dir.into());
            let binary = get("exe")
                .or_else(|| get("DisplayIcon"))
                .map(|s| PathBuf::from(s.trim_end_matches(",0").trim_matches('"')));
            c.add(root, format!("{store}:{id}"), name, binary, None);
        }
    }
}

pub(super) fn xbox(c: &mut Catalog, drive: &Path) {
    let marker = drive.join(".GamingRoot");
    if !fs::metadata(&marker).is_ok_and(|m| m.len() <= 4096) {
        return;
    }
    let Ok(bytes) = fs::read(marker) else { return };
    if !bytes.starts_with(b"RGBX") || bytes.len() < 10 {
        return;
    }
    let units: Vec<_> = bytes[8..]
        .as_chunks::<2>()
        .0
        .iter()
        .copied()
        .map(u16::from_le_bytes)
        .collect();
    for part in units.split(|&x| x == 0) {
        let Ok(folder) = String::from_utf16(part) else {
            continue;
        };
        let Some(library) = relative(drive, &folder) else {
            continue;
        };
        for path in files(&library) {
            let root = path.join("Content");
            let Some(xml) = text(&root.join("MicrosoftGame.config")) else {
                continue;
            };
            let Ok(doc) = roxmltree::Document::parse(&xml) else {
                continue;
            };
            let attr = |element: &str, key: &str| {
                doc.descendants()
                    .find(|v| v.has_tag_name(element))?
                    .attribute(key)
            };
            let (Some(id), Some(exe)) = (attr("Identity", "Name"), attr("Executable", "Name"))
            else {
                continue;
            };
            let name = attr("ShellVisuals", "DefaultDisplayName")
                .filter(|v| !v.starts_with("ms-resource:"))
                .unwrap_or_else(|| path.file_name().and_then(|v| v.to_str()).unwrap_or(id));
            let art = attr("ShellVisuals", "Square44x44Logo").and_then(|p| relative(&root, p));
            let binary = relative(&root, exe);
            c.add(root, format!("xbox:{id}"), name.into(), binary, art);
        }
    }
}
