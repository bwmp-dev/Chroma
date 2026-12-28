use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

use protocol::{Config, GameInfo, WindowTarget};

#[cfg(target_os = "linux")]
mod linux;
mod steam;
#[cfg(windows)]
mod windows;

#[derive(Default)]
pub struct Catalog {
    roots: HashMap<PathBuf, GameInfo>,
    ids: HashSet<String>,
}

fn key(path: &Path) -> PathBuf {
    #[cfg(windows)]
    return PathBuf::from(path.to_string_lossy().replace('/', "\\").to_lowercase());
    #[cfg(not(windows))]
    path.into()
}

fn local(path: &Path) -> bool {
    #[cfg(windows)]
    if !matches!(path.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(),std::path::Prefix::Disk(_)))
    {
        return false;
    }
    path.is_absolute() && !path.components().any(|c| c == Component::ParentDir)
}

#[cfg(windows)]
fn relative(root: &Path, name: &str) -> Option<PathBuf> {
    let p = Path::new(name);
    (!name.is_empty()
        && p.components()
            .all(|c| matches!(c, Component::Normal(_) | Component::CurDir)))
    .then(|| root.join(p))
}

fn text(path: &Path) -> Option<String> {
    if fs::metadata(path).ok()?.len() > 2 * 1024 * 1024 {
        return None;
    }
    fs::read_to_string(path).ok()
}

fn files(dir: &Path) -> impl Iterator<Item = PathBuf> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|e| e.path())
}

fn vdf<'a>(input: &'a str, field: &'a str) -> impl Iterator<Item = String> + 'a {
    input.lines().filter_map(move |line| {
        let rest = line.trim().strip_prefix('"')?;
        let (name, tail) = rest.split_once('"')?;
        let value = tail.trim().strip_prefix('"')?.strip_suffix('"')?;
        name.eq_ignore_ascii_case(field)
            .then(|| value.replace("\\\\", "\\"))
    })
}

fn helper(exe: &str) -> bool {
    let name = exe.to_ascii_lowercase();
    [
        "launcher",
        "crashreport",
        "crashpad",
        "unitycrash",
        "unins",
        "redist",
        "anticheat",
        "overlay",
        "updater",
        "vc_redist",
        "webhelper",
        "setup.exe",
        "start_protected_game",
    ]
    .iter()
    .any(|s| name.contains(s))
}

fn shared(exe: &str) -> bool {
    matches!(
        exe.to_ascii_lowercase().as_str(),
        "java"
            | "javaw"
            | "java.exe"
            | "javaw.exe"
            | "python"
            | "python.exe"
            | "pythonw.exe"
            | "dotnet"
            | "dotnet.exe"
            | "wine"
            | "wine64"
            | "wine-preloader"
            | "wine64-preloader"
    )
}

fn minecraft(title: &str) -> bool {
    title == "Minecraft"
        || title
            .strip_prefix("Minecraft ")
            .is_some_and(|s| s.starts_with(|c: char| c.is_ascii_digit() || c == '*'))
}

pub fn manual_match(game: &WindowTarget, exe: &str, title: &str) -> bool {
    if !game.executable.eq_ignore_ascii_case(exe) {
        return false;
    }
    !shared(exe)
        || game.title.eq_ignore_ascii_case(title)
        || (matches!(
            exe.to_ascii_lowercase().as_str(),
            "javaw.exe" | "java.exe" | "java"
        ) && minecraft(&game.title)
            && minecraft(title))
}

fn executable(root: &Path, title: &str) -> Option<PathBuf> {
    let normalize = |v: &str| {
        v.chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .map(|c| c.to_ascii_lowercase())
            .collect::<String>()
    };
    let expected = normalize(title);
    let mut candidates = files(root).filter(|p| {
        p.extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
            && p.file_name()
                .and_then(|v| v.to_str())
                .is_some_and(|s| !helper(s))
            && p.is_file()
    });
    let first = candidates.next()?;
    let matches = |p: &PathBuf| {
        p.file_stem()
            .and_then(|f| f.to_str())
            .is_some_and(|s| normalize(s) == expected)
    };
    if matches(&first) {
        return Some(first);
    }
    let Some(second) = candidates.next() else {
        return Some(first);
    };
    std::iter::once(second).chain(candidates).find(matches)
}

impl Catalog {
    pub fn discover() -> Self {
        let mut catalog = Self::default();
        #[cfg(windows)]
        windows::scan(&mut catalog);
        #[cfg(target_os = "linux")]
        linux::scan(&mut catalog);
        catalog
    }

    fn add(
        &mut self,
        root: PathBuf,
        id: String,
        title: String,
        binary: Option<PathBuf>,
        artwork: Option<PathBuf>,
    ) {
        if !local(&root)
            || root.parent().and_then(Path::parent).is_none()
            || title.trim().is_empty()
            || title.len() > 300
            || id.len() > 512
            || !root.is_dir()
        {
            return;
        }
        let root_key = key(&root);
        if self.roots.contains_key(&root_key) || !self.ids.insert(id.clone()) {
            return;
        }
        let binary = binary
            .filter(|p| local(p) && key(p).starts_with(&root_key) && p.is_file())
            .or_else(|| executable(&root, &title));
        let artwork = artwork.filter(|p| local(p) && p.is_file());
        self.roots.insert(
            root_key,
            GameInfo {
                id,
                title,
                binary,
                artwork,
            },
        );
    }

    fn steam(&mut self, root: &Path) {
        if !local(root) {
            return;
        }
        let types = steam::app_types(root);
        let index = text(&root.join("steamapps/libraryfolders.vdf")).unwrap_or_default();
        let mut libraries = vec![root.to_owned()];
        libraries.extend(vdf(&index, "path").map(PathBuf::from));
        libraries.sort();
        libraries.dedup();
        for library in libraries.into_iter().filter(|p| local(p)) {
            let apps = library.join("steamapps");
            for file in files(&apps).filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("appmanifest_") && n.ends_with(".acf"))
            }) {
                let Some(data) = text(&file) else { continue };
                let (Some(id), Some(name), Some(dir)) = (
                    vdf(&data, "appid").next(),
                    vdf(&data, "name").next(),
                    vdf(&data, "installdir").next(),
                ) else {
                    continue;
                };
                let Ok(appid) = id.parse::<u32>() else {
                    continue;
                };
                if types.get(&appid) == Some(&false)
                    || dir.is_empty()
                    || Path::new(&dir).components().count() != 1
                    || !matches!(
                        Path::new(&dir).components().next(),
                        Some(Component::Normal(_))
                    )
                {
                    continue;
                }
                let lower = name.to_lowercase();
                if !types.contains_key(&appid)
                    && [
                        "blender",
                        "steamworks",
                        "steam linux runtime",
                        "proton ",
                        "dedicated server",
                        "wallpaper engine",
                        "soundpad",
                        "benchmark",
                        "redistributable",
                        "steamvr",
                        "sdk base",
                        "development kit",
                        "source filmmaker",
                        "obs studio",
                        "lossless scaling",
                    ]
                    .iter()
                    .any(|s| lower.contains(s))
                {
                    continue;
                }
                let art = root.join("appcache/librarycache").join(&id);
                let icon = files(&art).find(|p| {
                    p.extension().is_some_and(|e| e == "jpg")
                        && p.file_stem().and_then(|f| f.to_str()).is_some_and(|s| {
                            s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
                        })
                });
                self.add(
                    apps.join("common").join(dir),
                    format!("steam:{id}"),
                    name,
                    None,
                    icon,
                );
            }
        }
    }

    pub fn entries(&self) -> Vec<GameInfo> {
        self.roots.values().cloned().collect()
    }

    pub fn identify(&self, path: &Path, title: &str) -> Option<GameInfo> {
        let exe = path.file_name()?.to_str()?;
        if helper(exe) {
            return None;
        }
        if !shared(exe) {
            let normalized = key(path);
            for root in normalized.ancestors() {
                if let Some(game) = self.roots.get(root) {
                    let mut found = game.clone();
                    found.binary = Some(path.to_owned());
                    return Some(found);
                }
            }
        }
        let (id, name) = match exe.to_ascii_lowercase().as_str() {
            "javaw.exe" | "java" | "java.exe" if minecraft(title) => {
                ("minecraft-java", "Minecraft")
            }
            "minecraft.windows.exe" => ("minecraft-bedrock", "Minecraft for Windows"),
            "valorant-win64-shipping.exe" => ("valorant", "Valorant"),
            "league of legends.exe" => ("league", "League of Legends"),
            "fortniteclient-win64-shipping.exe" => ("fortnite", "Fortnite"),
            "robloxplayerbeta.exe" => ("roblox", "Roblox"),
            "osu!.exe" | "osu!" => ("osu", "osu!"),
            "genshinimpact.exe" => ("genshin", "Genshin Impact"),
            "starrail.exe" => ("star-rail", "Honkai: Star Rail"),
            "wow.exe" => ("wow", "World of Warcraft"),
            "overwatch.exe" => ("overwatch", "Overwatch 2"),
            _ => return None,
        };
        Some(GameInfo {
            id: format!("standalone:{id}"),
            title: name.into(),
            binary: Some(path.to_owned()),
            artwork: None,
        })
    }

    pub fn target(&self, config: &Config, path: &Path, title: &str) -> Option<WindowTarget> {
        let exe = path.file_name()?.to_str()?;
        if let Some(game) = config.games.iter().find(|g| manual_match(g, exe, title)) {
            return Some(game.clone());
        }
        if !config.auto_detect_games && config.game_rules.is_empty() {
            return None;
        }
        let game = self.identify(path, title)?;
        let rule = config.game_rules.iter().find(|r| r.id == game.id);
        let quality = rule.and_then(|r| r.quality);
        if rule.is_some_and(|r| r.ignored) || (!config.auto_detect_games && quality.is_none()) {
            return None;
        }
        Some(WindowTarget {
            title: game.title,
            executable: exe.into(),
            quality,
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use protocol::{GameRule, Quality};
    struct Fixture(PathBuf);
    impl Fixture {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("chroma-{name}-{}", std::process::id()));
            fs::create_dir(&dir).unwrap();
            Self(dir)
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap()
        }
    }

    #[test]
    fn steam_external_library_matches_only_game_windows() {
        let base = Fixture::new("steam");
        let index = base.0.join("steamapps");
        fs::create_dir(&index).unwrap();
        let library = base.0.join("second");
        fs::write(
            index.join("libraryfolders.vdf"),
            format!(
                "\"path\"\t\"{}\"",
                library.display().to_string().replace('\\', "\\\\")
            ),
        )
        .unwrap();
        let apps = library.join("steamapps");
        let home = apps.join("common/Sample");
        fs::create_dir_all(&home).unwrap();
        let game = home.join("Sample.exe");
        fs::write(&game, []).unwrap();
        for (id, name, dir) in [
            (1, "Sample", "Sample"),
            (2, "Absent", "Missing"),
            (3, "Malformed", ".."),
        ] {
            fs::write(
                apps.join(format!("appmanifest_{id}.acf")),
                format!("\"appid\" \"{id}\"\n\"name\" \"{name}\"\n\"installdir\" \"{dir}\""),
            )
            .unwrap()
        }
        let mut c = Catalog::default();
        c.steam(&base.0);
        assert_eq!(c.entries().len(), 1);
        assert_eq!(c.entries()[0].executable(), "Sample.exe");
        assert!(c.identify(&home.join("Launcher.exe"), "Launch").is_none());
        assert!(
            c.identify(&apps.join("common/SampleOther/Sample.exe"), "Other")
                .is_none()
        );
        let mut config = Config::default();
        assert_eq!(c.target(&config, &game, "Level 3").unwrap().title, "Sample");
        config.auto_detect_games = false;
        assert!(c.target(&config, &game, "Level 3").is_none());
        let quality = Quality {
            fps: 90,
            bitrate_kbps: 30000,
            output_height: Some(1080),
        };
        config.game_rules.push(GameRule {
            id: "steam:1".into(),
            title: "Sample".into(),
            quality: Some(quality),
            ignored: false,
        });
        assert_eq!(
            c.target(&config, &game, "Level 3").unwrap().quality,
            Some(quality)
        );
        config.game_rules[0].ignored = true;
        config.auto_detect_games = true;
        assert!(c.target(&config, &game, "Level 3").is_none());
    }

    #[test]
    fn standalone_and_shared_runtime_are_distinct() {
        let c = Catalog::default();
        assert_eq!(
            c.identify(Path::new("VALORANT-Win64-Shipping.exe"), "Match")
                .unwrap()
                .title,
            "Valorant"
        );
        let java = Path::new("javaw.exe");
        assert!(c.identify(java, "Minecraft Launcher").is_none());
        assert_eq!(
            c.identify(java, "Minecraft 1.21").unwrap().title,
            "Minecraft"
        );
        let mut cfg = Config {
            auto_detect_games: false,
            ..Default::default()
        };
        cfg.games.push(WindowTarget {
            title: "My Java Game".into(),
            executable: "javaw.exe".into(),
            quality: None,
        });
        assert!(c.target(&cfg, java, "Another app").is_none());
        assert!(c.target(&cfg, java, "My Java Game").is_some());
        cfg.games[0].title = "Minecraft 1.21".into();
        assert!(c.target(&cfg, java, "Minecraft 1.22").is_some());
        assert!(c.target(&cfg, java, "Minecraft Launcher").is_none());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_shortcuts_only_match_the_game_binary() {
        let base = Fixture::new("desktop");
        let executable = base.0.join("Space Game");
        let launcher = base.0.join("steam");
        fs::write(&executable, []).unwrap();
        fs::write(&launcher, []).unwrap();
        for (file, path) in [("game.desktop", &executable), ("store.desktop", &launcher)] {
            fs::write(
                base.0.join(file),
                format!(
                    "[Desktop Entry]\nName=Game\nCategories=Game;\nExec=\"{}\" %u\n",
                    path.display()
                ),
            )
            .unwrap();
        }
        let mut catalog = Catalog::default();
        linux::desktop_files(&mut catalog, &base.0);
        assert_eq!(catalog.entries().len(), 1);
        assert_eq!(
            catalog.identify(&executable, "Game").unwrap().id,
            "desktop:game"
        );
        assert!(catalog.identify(&launcher, "Steam").is_none());
    }

    #[cfg(windows)]
    #[test]
    fn epic_and_xbox_installations() {
        let base = Fixture::new("stores");
        let root = base.0.join("EpicGame");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("app.exe"), []).unwrap();
        let data = serde_json::json!({"AppName":"test","DisplayName":"Example","InstallLocation":root,"LaunchExecutable":"app.exe"});
        fs::write(base.0.join("game.item"), data.to_string()).unwrap();
        fs::write(base.0.join("bad.item"), "{").unwrap();
        let mut catalog = Catalog::default();
        windows::epic(&mut catalog, &base.0);
        assert_eq!(catalog.entries()[0].id, "epic:test");
        let mut marker = b"RGBX\x01\x00\x00\x00".to_vec();
        marker.extend("Xbox Games\0".encode_utf16().flat_map(u16::to_le_bytes));
        fs::write(base.0.join(".GamingRoot"), marker).unwrap();
        let content = base.0.join("Xbox Games/Studio/Content");
        fs::create_dir_all(&content).unwrap();
        fs::write(content.join("MicrosoftGame.config"),r#"<Game><Identity Name="studio.game"/><ExecutableList><Executable Name="real.exe"/></ExecutableList></Game>"#).unwrap();
        windows::xbox(&mut catalog, &base.0);
        assert_eq!(
            catalog.identify(&content.join("real.exe"), "").unwrap().id,
            "xbox:studio.game"
        )
    }
}
