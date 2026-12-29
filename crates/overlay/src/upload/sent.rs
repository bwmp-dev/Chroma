use super::*;
use image::{DynamicImage, codecs::jpeg::JpegEncoder};
use std::io;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

/// The longest side of a picture, in pixels.
const PICTURE_SIZE: u32 = 400;
const PICTURE_QUALITY: u8 = 85;

/// Something Chroma uploaded, as remembered on this PC.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Sent {
    /// The name of its files. Later uploads have a higher one.
    #[serde(skip)]
    pub id: String,
    pub name: String,
    pub service: String,
    pub link: String,
    pub clip: bool,
    /// In seconds since 1970.
    pub time: i64,
}

/// The remembered uploads. Each has its own files, because several Chroma programs add to them at
/// the same time.
pub struct SentLog(pub(super) PathBuf);

impl SentLog {
    pub fn open() -> Self {
        Self(protocol::config_path().with_file_name("uploads"))
    }

    fn file(&self, id: &str, extension: &str) -> PathBuf {
        self.0.join(format!("{id}.{extension}"))
    }

    pub(super) fn add(&self, mut sent: Sent, picture: Option<RgbaImage>) -> Result<()> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?;
        sent.time = now.as_secs() as i64;
        let id = format!("{:013}-{:016x}", now.as_millis(), random());
        create_private(&self.0)?;
        if let Some(picture) = picture {
            fs::write(self.file(&id, "jpg"), small_jpeg(picture)?)?;
        }
        // Readers only see a finished record, after its picture.
        let partial = self.file(&id, "part");
        fs::write(&partial, serde_json::to_vec(&sent)?)?;
        fs::rename(partial, self.file(&id, "json"))?;
        Ok(())
    }

    /// Changes whenever an upload is added or removed.
    pub fn version(&self) -> Option<SystemTime> {
        fs::metadata(&self.0).and_then(|info| info.modified()).ok()
    }

    /// All uploads, latest first. Leaves out damaged ones.
    pub fn read(&self) -> io::Result<Vec<Sent>> {
        let files = match fs::read_dir(&self.0) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            files => files?,
        };
        let mut uploads = Vec::new();
        for file in files {
            let path = file?.path();
            if path.extension().is_none_or(|extension| extension != "json") {
                continue;
            }
            let sent = fs::read(&path).ok();
            let sent = sent.and_then(|bytes| serde_json::from_slice::<Sent>(&bytes).ok());
            let id = path.file_stem().and_then(|stem| stem.to_str());
            if let Some((sent, id)) = sent.zip(id).filter(|(sent, _)| is_link(&sent.link)) {
                uploads.push(Sent {
                    id: id.into(),
                    ..sent
                });
            }
        }
        uploads.sort_by(|a, b| b.id.cmp(&a.id));
        Ok(uploads)
    }

    /// The JPEG picture of an upload, if it has one.
    pub fn picture(&self, id: &str) -> Option<Vec<u8>> {
        fs::read(self.file(id, "jpg")).ok()
    }

    /// Forgets an upload. The uploaded file stays online.
    pub fn remove(&self, id: &str) -> io::Result<()> {
        for extension in ["json", "jpg"] {
            match fs::remove_file(self.file(id, extension)) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
        Ok(())
    }

    pub fn remove_link(&self, link: &str) -> io::Result<()> {
        let uploads = self.read()?.into_iter();
        let mut uploads = uploads.filter(|sent| sent.link == link);
        uploads.try_for_each(|sent| self.remove(&sent.id))
    }
}

/// The links are only as secret as this folder.
fn create_private(folder: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(folder)
}

fn small_jpeg(picture: RgbaImage) -> Result<Vec<u8>> {
    let mut picture = DynamicImage::ImageRgba8(picture);
    if picture.width().max(picture.height()) > PICTURE_SIZE {
        picture = picture.thumbnail(PICTURE_SIZE, PICTURE_SIZE);
    }
    let mut jpeg = Vec::new();
    picture
        .into_rgb8()
        .write_with_encoder(JpegEncoder::new_with_quality(&mut jpeg, PICTURE_QUALITY))?;
    Ok(jpeg)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn log() -> (tempfile::TempDir, SentLog) {
        let folder = tempfile::tempdir().unwrap();
        let log = SentLog(folder.path().join("uploads"));
        (folder, log)
    }

    fn sent(name: &str) -> Sent {
        Sent {
            id: String::new(),
            name: name.into(),
            service: "Files (files.example)".into(),
            link: format!("https://files.example/{name}"),
            clip: false,
            time: 0,
        }
    }

    fn picture(width: u32, height: u32) -> Option<RgbaImage> {
        Some(RgbaImage::from_pixel(
            width,
            height,
            image::Rgba([200, 30, 60, 255]),
        ))
    }

    fn add(log: &SentLog, name: &str, picture: Option<RgbaImage>) {
        // The time in the name has whole milliseconds.
        std::thread::sleep(Duration::from_millis(2));
        log.add(sent(name), picture).unwrap();
    }

    fn names(log: &SentLog) -> Vec<String> {
        let uploads = log.read().unwrap().into_iter();
        uploads.map(|sent| sent.name).collect()
    }

    #[test]
    fn uploads_are_listed_latest_first_with_small_pictures() {
        let (_folder, log) = log();
        assert!(names(&log).is_empty());
        add(&log, "a", picture(1600, 900));
        add(&log, "b", None);
        add(&log, "c", picture(60, 800));
        assert_eq!(names(&log), ["c", "b", "a"]);

        let uploads = log.read().unwrap();
        let size = |sent: &Sent| {
            let picture = image::load_from_memory(&log.picture(&sent.id)?).unwrap();
            Some((picture.width(), picture.height()))
        };
        assert_eq!(size(&uploads[0]), Some((30, 400)));
        assert_eq!(size(&uploads[1]), None);
        assert_eq!(size(&uploads[2]), Some((400, 225)));
        assert!(uploads[0].time > 1_700_000_000);
    }

    #[test]
    fn damaged_and_unsafe_records_hide_no_other() {
        let (_folder, log) = log();
        add(&log, "a", None);
        fs::write(log.file("1", "json"), "{").unwrap();
        fs::write(log.file("2", "part"), "{}").unwrap();
        let mut unsafe_link = sent("b");
        unsafe_link.link = "file:///etc/passwd".into();
        fs::write(
            log.file("3", "json"),
            serde_json::to_vec(&unsafe_link).unwrap(),
        )
        .unwrap();
        assert_eq!(names(&log), ["a"]);
    }

    #[test]
    fn a_removed_upload_leaves_no_files() {
        let (_folder, log) = log();
        add(&log, "a", picture(10, 10));
        add(&log, "b", picture(10, 10));
        log.remove_link("https://files.example/a").unwrap();
        assert_eq!(names(&log), ["b"]);
        let id = &log.read().unwrap()[0].id;
        log.remove(id).unwrap();
        log.remove(id).unwrap();
        assert_eq!(fs::read_dir(&log.0).unwrap().count(), 0);
    }

    #[test]
    fn an_unreadable_folder_is_an_error() {
        let (folder, _) = log();
        let file = folder.path().join("file");
        fs::write(&file, "").unwrap();
        assert!(SentLog(file).read().is_err());
    }
}
