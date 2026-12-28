use games::Catalog;
use protocol::GameInfo;
use std::sync::{Arc, LazyLock, Mutex, RwLock};
use std::time::{Duration, Instant};

static GAMES: LazyLock<RwLock<Arc<Catalog>>> = LazyLock::new(|| RwLock::new(Arc::default()));
static LAST_SCAN: Mutex<Option<Instant>> = Mutex::new(None);

// Manifest and registry reads never hold the capture thread's snapshot lock.
pub fn refresh() {
    let mut scanned = LAST_SCAN.lock().unwrap();
    if scanned.is_some_and(|last| last.elapsed() < Duration::from_secs(3)) {
        return;
    }
    let next = Arc::new(Catalog::discover());
    *GAMES.write().unwrap() = next;
    *scanned = Some(Instant::now());
}

pub fn catalog() -> Arc<Catalog> {
    GAMES.read().unwrap().clone()
}

pub fn list() -> anyhow::Result<Vec<GameInfo>> {
    refresh();
    let catalog = catalog();
    let mut entries = catalog.entries();
    for game in crate::target::running_games(&catalog)? {
        if let Some(entry) = entries.iter_mut().find(|e| e.id == game.id) {
            entry.binary = game.binary;
        } else {
            entries.push(game)
        }
    }
    Ok(entries)
}
