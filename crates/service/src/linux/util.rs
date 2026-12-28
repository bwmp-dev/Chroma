use chrono::{Datelike, Local, Timelike};
use std::fs::OpenOptions;
use std::io::Write;
use std::sync::OnceLock;
use std::time::Instant;

pub const HNS_PER_SEC: i64 = 10_000_000;

pub fn now_hns() -> i64 {
    static START: OnceLock<Instant> = OnceLock::new();
    (START.get_or_init(Instant::now).elapsed().as_nanos() / 100) as i64
}

pub fn clip_time() -> ([u16; 3], [u16; 3]) {
    let t = Local::now();
    (
        [t.year() as u16, t.month() as u16, t.day() as u16],
        [t.hour() as u16, t.minute() as u16, t.second() as u16],
    )
}

pub fn log(message: &str) {
    let line = format!("{} {message}\n", Local::now().format("%Y-%m-%d %H:%M:%S"));
    eprint!("{line}");
    let path = protocol::config_path().with_file_name("recorder.log");
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = file.write_all(line.as_bytes());
    }
}
