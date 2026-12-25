//! Bounded, disposable disk storage for static thumbnails.
//!
//! The path hash only picks a slot. Reads still compare the full identity
//! record, so a collision cannot show one file's preview under another name.

use super::Decoded;
use crate::scene::ColorImage;
use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{ImageEncoder, ImageFormat, ImageReader, Limits};
use serde::{Deserialize, Serialize};
use std::{
    borrow::Cow,
    collections::{hash_map::DefaultHasher, HashMap},
    fs::{self, File, Metadata, OpenOptions},
    hash::{Hash, Hasher},
    io::{self, BufReader, Read, Write},
    path::{Path, PathBuf},
    sync::Mutex,
    time::SystemTime,
};

const MAGIC: &[u8; 8] = b"TUCKPV01";
const CAPACITY: u64 = 256 << 20;
const HEADER_LIMIT: usize = 192 << 10;
const ENTRY_LIMIT: u64 = 3 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(super) enum Kind {
    // Reuse the same slot, but reject previews saved before EXIF was applied.
    #[serde(rename = "OrientedPhoto")]
    Photo,
    Web,
}

impl Kind {
    fn bounds(self) -> [u32; 2] {
        match self {
            Self::Photo => [320, 320],
            Self::Web => [960, 600],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Stamp {
    size: u64,
    written: u64,
    created: u64,
    changed: i64,
    file_id: Option<(u64, [u8; 16])>,
}

impl Stamp {
    pub(super) fn size(self) -> u64 {
        self.size
    }

    #[cfg(windows)]
    pub(super) fn read(path: &Path) -> Option<Self> {
        use std::os::windows::{
            fs::{MetadataExt, OpenOptionsExt},
            io::AsRawHandle,
        };
        use windows_sys::Win32::{
            Foundation::HANDLE,
            Storage::FileSystem::{
                FileBasicInfo, GetFileInformationByHandleEx, FILE_BASIC_INFO, FILE_READ_ATTRIBUTES,
            },
        };

        // Open with delete sharing so the probe does not interfere with
        // another program saving through a temporary file and a rename.
        let file = OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .open(path)
            .ok()?;
        let meta = file.metadata().ok()?;
        if !meta.is_file() {
            return None;
        }
        let handle: HANDLE = file.as_raw_handle();
        let mut basic = FILE_BASIC_INFO::default();
        // The output buffer matches FileBasicInfo and remains live for this call.
        let basic_ok = unsafe {
            GetFileInformationByHandleEx(
                handle,
                FileBasicInfo,
                std::ptr::from_mut(&mut basic).cast(),
                std::mem::size_of::<FILE_BASIC_INFO>() as u32,
            ) != 0
        };
        let file_id = crate::platform::file_id(&file);
        Some(Self {
            size: meta.len(),
            written: meta.last_write_time(),
            created: meta.creation_time(),
            changed: if basic_ok { basic.ChangeTime } else { 0 },
            file_id,
        })
    }

    #[cfg(not(windows))]
    pub(super) fn read(path: &Path) -> Option<Self> {
        let meta = fs::metadata(path).ok()?;
        if !meta.is_file() {
            return None;
        }
        let as_nanos = |time: io::Result<SystemTime>| -> Option<u64> {
            time.ok()?
                .duration_since(SystemTime::UNIX_EPOCH)
                .ok()?
                .as_nanos()
                .try_into()
                .ok()
        };
        Some(Self {
            size: meta.len(),
            written: as_nanos(meta.modified())?,
            created: as_nanos(meta.created()).unwrap_or(0),
            changed: 0,
            file_id: None,
        })
    }
}

#[derive(PartialEq, Eq, Serialize, Deserialize)]
struct Header<'a> {
    #[serde(borrow)]
    path: Cow<'a, str>,
    kind: Kind,
    stamp: Stamp,
    blank: bool,
}

#[derive(Default)]
struct Usage {
    entries: HashMap<PathBuf, (u64, SystemTime)>,
    bytes: u64,
    scanned: bool,
}

impl Usage {
    fn record(&mut self, path: PathBuf, len: u64, used: SystemTime) {
        self.remove(&path);
        self.entries.insert(path, (len, used));
        self.bytes = self.bytes.saturating_add(len);
    }

    fn remove(&mut self, path: &Path) {
        if let Some((len, _)) = self.entries.remove(path) {
            self.bytes = self.bytes.saturating_sub(len);
        }
    }
}

pub(super) struct DiskCache {
    root: PathBuf,
    limit: u64,
    // Readers only touch this small per-slot journal. The writer holds usage
    // across scans, eviction and atomic writes, but never hits during I/O.
    hits: Mutex<HashMap<PathBuf, SystemTime>>,
    usage: Mutex<Usage>,
}

impl DiskCache {
    pub(super) fn new(root: PathBuf) -> Self {
        Self {
            root,
            limit: CAPACITY,
            hits: Mutex::default(),
            usage: Mutex::default(),
        }
    }

    fn slot(&self, path: &Path, kind: Kind) -> PathBuf {
        let mut hash = DefaultHasher::new();
        kind.hash(&mut hash);
        path.hash(&mut hash);
        self.root.join(format!("tp-{:016x}.bin", hash.finish()))
    }

    // Check the whole directory chain. Reparse points in an application data
    // path make this optional cache unavailable.
    fn checked_root(&self, create: bool) -> io::Result<()> {
        if !self.root.is_absolute()
            || self.root.parent().is_none()
            || self
                .root
                .components()
                .any(|part| part == std::path::Component::ParentDir)
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        for ancestor in self.root.ancestors().skip(1) {
            if !ancestor.has_root() {
                continue;
            }
            check_directory(ancestor)?;
        }
        match check_directory(&self.root) {
            Err(error) if create && error.kind() == io::ErrorKind::NotFound => {
                match fs::create_dir(&self.root) {
                    Ok(()) => {}
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(error) => return Err(error),
                }
                check_directory(&self.root)
            }
            result => result,
        }
    }

    pub(super) fn load(&self, path: &Path, kind: Kind, stamp: Stamp) -> Option<Decoded> {
        if !persistent_source(path) {
            return None;
        }
        self.checked_root(false).ok()?;
        let slot = self.slot(path, kind);
        let mut input = open_entry(&slot).ok()?;
        let file_len = input.get_ref().metadata().ok()?.len();
        if file_len > ENTRY_LIMIT {
            return None;
        }
        let header = read_header(&mut input)?;
        let actual: Header<'_> = serde_json::from_slice(&header).ok()?;
        if actual
            != (Header {
                path: Cow::Borrowed(path.to_str()?),
                kind,
                stamp,
                // Ignore stale negative results from older releases.
                blank: false,
            })
        {
            return None;
        }

        let decoded = {
            let [max_width, max_height] = kind.bounds();
            let mut reader = ImageReader::with_format(input, ImageFormat::Png);
            let mut limits = Limits::default();
            limits.max_image_width = Some(max_width);
            limits.max_image_height = Some(max_height);
            limits.max_alloc = Some(12 << 20);
            reader.limits(limits);
            let image = reader.decode().ok()?.into_rgba8();
            let size = [image.width() as usize, image.height() as usize];
            // Our payload stores ColorImage's premultiplied bytes exactly.
            Decoded::Pixels(ColorImage::from_rgba_premultiplied(size, image.as_raw()), 1)
        };
        if let Ok(mut hits) = self.hits.lock() {
            hits.insert(slot, SystemTime::now());
        }
        Some(decoded)
    }

    pub(super) fn store(&self, path: &Path, kind: Kind, stamp: Stamp, decoded: &Decoded) {
        let _ = self.write_entry(path, kind, stamp, decoded);
    }

    fn write_entry(
        &self,
        path: &Path,
        kind: Kind,
        stamp: Stamp,
        decoded: &Decoded,
    ) -> io::Result<()> {
        if !persistent_source(path) {
            return Ok(());
        }
        let mut payload = Vec::new();
        match decoded {
            Decoded::Pixels(image, 1) => {
                let [max_width, max_height] = kind.bounds();
                let [width, height] = image.size;
                if width == 0
                    || height == 0
                    || width > max_width as usize
                    || height > max_height as usize
                {
                    return Ok(());
                }
                // Avoid spending time compressing a thumbnail that is cheap to
                // regenerate. Sub filtering also preserves common screen pixels well.
                PngEncoder::new_with_quality(&mut payload, CompressionType::Fast, FilterType::Sub)
                    .write_image(
                        image.as_raw(),
                        width as u32,
                        height as u32,
                        image::ExtendedColorType::Rgba8,
                    )
                    .map_err(io::Error::other)?;
            }
            _ => return Ok(()),
        };
        let header = serde_json::to_vec(&Header {
            path: Cow::Borrowed(path.to_str().ok_or(io::ErrorKind::InvalidInput)?),
            kind,
            stamp,
            blank: false,
        })?;
        let len = (12 + header.len() + payload.len()) as u64;
        if header.len() > HEADER_LIMIT || len > ENTRY_LIMIT || len > self.limit {
            return Ok(());
        }

        let mut usage = self.usage.lock().map_err(|_| io::ErrorKind::Other)?;
        self.checked_root(true)?;
        if !usage.scanned {
            *usage = scan_usage(&self.root)?;
        }
        let slot = self.slot(path, kind);

        // Refuse existing non-owned paths. This matters when the application
        // data directory was restored with a link or a folder in a cache slot.
        match fs::symlink_metadata(&slot) {
            Ok(meta) if !plain_file(&meta) => return Ok(()),
            Ok(meta) => {
                let used = usage
                    .entries
                    .get(&slot)
                    .map(|(_, at)| *at)
                    .unwrap_or_else(|| meta.modified().unwrap_or(SystemTime::UNIX_EPOCH));
                usage.record(slot.clone(), meta.len(), used);
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => usage.remove(&slot),
            Err(error) => return Err(error),
        }

        // Recheck after any encoding and while other cache writers are locked.
        // A superseded job cannot overwrite a cache entry for newer file content.
        if Stamp::read(path) != Some(stamp) {
            return Ok(());
        }

        // Include hits during the initial scan. Swapping the map takes constant
        // time and leaves subsequent hits for the next writer.
        let hits = self
            .hits
            .lock()
            .map(|mut recent| std::mem::take(&mut *recent))
            .unwrap_or_default();
        for (path, at) in hits {
            if let Some((_, used)) = usage.entries.get_mut(&path) {
                *used = (*used).max(at);
            }
        }
        let replaced = usage.entries.get(&slot).map_or(0, |(len, _)| *len);
        if usage.bytes.saturating_sub(replaced).saturating_add(len) > self.limit {
            let mut candidates: Vec<_> = usage
                .entries
                .iter()
                .filter(|(name, _)| **name != slot)
                .map(|(name, (_, used))| (name.clone(), *used))
                .collect();
            candidates.sort_unstable_by_key(|(_, used)| *used);
            for (old, _) in candidates {
                if usage.bytes.saturating_sub(replaced).saturating_add(len) <= self.limit {
                    break;
                }
                if remove_owned(&old).is_ok() {
                    usage.remove(&old);
                }
            }
        }
        if usage.bytes.saturating_sub(replaced).saturating_add(len) > self.limit {
            return Ok(());
        }

        crate::library::atomic_write(&slot, |out| {
            out.write_all(MAGIC)?;
            out.write_all(&(header.len() as u32).to_le_bytes())?;
            out.write_all(&header)?;
            out.write_all(&payload)
        })?;
        usage.record(slot, len, SystemTime::now());
        Ok(())
    }
}

fn check_directory(path: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if meta.is_dir() && !crate::library::is_link(&meta) {
        Ok(())
    } else {
        Err(io::ErrorKind::InvalidInput.into())
    }
}

fn plain_file(meta: &Metadata) -> bool {
    meta.is_file() && !crate::library::is_link(meta)
}

fn persistent_source(path: &Path) -> bool {
    if !path.is_absolute() {
        return false;
    }
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
        let drive = match path.components().next() {
            Some(Component::Prefix(prefix)) => match prefix.kind() {
                Prefix::Disk(drive) | Prefix::VerbatimDisk(drive) => drive,
                _ => return false,
            },
            _ => return false,
        };
        let root = [u16::from(drive), u16::from(b':'), u16::from(b'\\'), 0];
        // The drive root is null-terminated and valid for this synchronous call.
        let fixed = unsafe { GetDriveTypeW(root.as_ptr()) } == 3;
        if !fixed {
            return false;
        }
    }
    fs::symlink_metadata(path).is_ok_and(|meta| plain_file(&meta))
}

fn open_entry(path: &Path) -> io::Result<BufReader<File>> {
    if !plain_file(&fs::symlink_metadata(path)?) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path)?;
    if !plain_file(&file.metadata()?) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(BufReader::new(file))
}

fn read_header(input: &mut impl Read) -> Option<Vec<u8>> {
    let mut tag = [0; 8];
    input.read_exact(&mut tag).ok()?;
    if &tag != MAGIC {
        return None;
    }
    let mut len = [0; 4];
    input.read_exact(&mut len).ok()?;
    let len = u32::from_le_bytes(len) as usize;
    if len == 0 || len > HEADER_LIMIT {
        return None;
    }
    let mut header = vec![0; len];
    input.read_exact(&mut header).ok()?;
    Some(header)
}

fn managed_name(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix("tp-")?.strip_suffix(".bin"))
        .is_some_and(|hex| hex.len() == 16 && hex.bytes().all(|c| c.is_ascii_hexdigit()))
}

fn scan_usage(dir: &Path) -> io::Result<Usage> {
    let mut usage = Usage::default();
    for item in fs::read_dir(dir)? {
        let item = item?;
        let path = item.path();
        if !managed_name(&path) {
            continue;
        }
        let meta = fs::symlink_metadata(&path)?;
        if plain_file(&meta) {
            usage.record(
                path,
                meta.len(),
                meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
            );
        }
    }
    usage.scanned = true;
    Ok(usage)
}

fn remove_owned(path: &Path) -> io::Result<()> {
    if !managed_name(path) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    match fs::symlink_metadata(path) {
        Ok(meta) if plain_file(&meta) => fs::remove_file(path),
        Ok(_) => Err(io::ErrorKind::InvalidInput.into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::Color32;
    use std::{fs::FileTimes, time::Duration};

    #[test]
    fn resumes_images_but_ignores_blank_web_entries_from_older_versions() {
        crate::library::tests::fixture(|dir| {
            let photo = dir.join("缓存图.png");
            let web = dir.join("带空格.html");
            fs::write(&photo, b"photo").unwrap();
            fs::write(&web, b"<body>").unwrap();
            let root = dir.join("cache");
            let photo_stamp = Stamp::read(&photo).unwrap();
            let web_stamp = Stamp::read(&web).unwrap();
            let image = ColorImage::new([4, 3], Color32::from_rgba_unmultiplied(24, 65, 92, 80));
            let expected = image.clone();
            let cache = DiskCache::new(root.clone());
            cache.store(&photo, Kind::Photo, photo_stamp, &Decoded::Pixels(image, 1));
            // A 1.6.13 blank slot was a header with no PNG payload.
            let header = serde_json::to_vec(&Header {
                path: Cow::Borrowed(web.to_str().unwrap()),
                kind: Kind::Web,
                stamp: web_stamp,
                blank: true,
            })
            .unwrap();
            let mut bytes = MAGIC.to_vec();
            bytes.extend_from_slice(&(header.len() as u32).to_le_bytes());
            bytes.extend(header);
            let slot = cache.slot(&web, Kind::Web);
            fs::write(&slot, &bytes).unwrap();
            cache.store(
                &web,
                Kind::Web,
                web_stamp,
                &Decoded::Ready(super::super::Content::BlankWeb),
            );
            assert_eq!(fs::read(&slot).unwrap(), bytes);
            drop(cache);

            let restarted = DiskCache::new(root);
            let Some(Decoded::Pixels(image, 1)) = restarted.load(&photo, Kind::Photo, photo_stamp)
            else {
                panic!("expected a cached photo");
            };
            assert_eq!(image.size, expected.size);
            assert_eq!(image.pixels, expected.pixels);
            assert!(restarted.load(&web, Kind::Web, web_stamp).is_none());
            assert!(restarted.load(&photo, Kind::Web, photo_stamp).is_none());
        });
    }

    #[test]
    fn legacy_photo_cache_misses_even_with_a_valid_png_and_matching_stamp() {
        crate::library::tests::fixture(|dir| {
            let source = dir.join("portrait.jpg");
            fs::write(&source, b"photo").unwrap();
            let stamp = Stamp::read(&source).unwrap();
            let cache = DiskCache::new(dir.join("cache"));
            let photo = Decoded::Pixels(ColorImage::new([2, 3], Color32::WHITE), 1);
            cache.store(&source, Kind::Photo, stamp, &photo);
            let slot = cache.slot(&source, Kind::Photo);
            let bytes = fs::read(&slot).unwrap();
            let mut payload = bytes.as_slice();
            let header = read_header(&mut payload).unwrap();
            let mut old: serde_json::Value = serde_json::from_slice(&header).unwrap();
            old["kind"] = "Photo".into();
            let header = serde_json::to_vec(&old).unwrap();
            let mut legacy = MAGIC.to_vec();
            legacy.extend((header.len() as u32).to_le_bytes());
            legacy.extend(header);
            legacy.extend_from_slice(payload);
            fs::write(&slot, legacy).unwrap();
            assert!(cache.load(&source, Kind::Photo, stamp).is_none());
            cache.store(&source, Kind::Photo, stamp, &photo);
            assert!(cache.load(&source, Kind::Photo, stamp).is_some());
        });
    }

    #[test]
    fn rejects_same_size_rewrites_when_timestamp_is_preserved() {
        crate::library::tests::fixture(|dir| {
            let source = dir.join("page.html");
            fs::write(&source, b"first").unwrap();
            let before = Stamp::read(&source).unwrap();
            let before_time = fs::metadata(&source).unwrap().modified().unwrap();
            let root = dir.join("cache");
            let cache = DiskCache::new(root);
            cache.store(
                &source,
                Kind::Web,
                before,
                &Decoded::Pixels(ColorImage::new([2, 2], Color32::RED), 1),
            );
            std::thread::sleep(Duration::from_millis(25));
            let mut file = OpenOptions::new().write(true).open(&source).unwrap();
            file.write_all(b"later").unwrap();
            file.sync_all().unwrap();
            file.set_times(FileTimes::new().set_modified(before_time))
                .unwrap();
            drop(file);
            let after = Stamp::read(&source).unwrap();
            assert_eq!(before.size(), after.size());
            assert_eq!(before.written, after.written);
            if before.changed != 0 && after.changed != 0 {
                assert_ne!(before, after);
                assert!(cache.load(&source, Kind::Web, after).is_none());
                cache.store(
                    &source,
                    Kind::Web,
                    before,
                    &Decoded::Pixels(ColorImage::new([2, 2], Color32::WHITE), 1),
                );
                let Some(Decoded::Pixels(image, _)) = cache.load(&source, Kind::Web, before) else {
                    panic!("original cache entry should survive a stale write");
                };
                assert_eq!(image[(0, 0)], Color32::RED);
            }
        });
    }

    #[test]
    fn checks_path_identity_and_ignores_corrupt_entries() {
        crate::library::tests::fixture(|dir| {
            let a = dir.join("a.html");
            let b = dir.join("b.html");
            fs::write(&a, b"a").unwrap();
            fs::write(&b, b"b").unwrap();
            let stamp = Stamp::read(&a).unwrap();
            let cache = DiskCache::new(dir.join("cache"));
            cache.store(
                &a,
                Kind::Web,
                stamp,
                &Decoded::Pixels(ColorImage::new([2, 2], Color32::RED), 1),
            );
            let slot_a = cache.slot(&a, Kind::Web);
            let slot_b = cache.slot(&b, Kind::Web);
            fs::copy(&slot_a, slot_b).unwrap();
            assert!(cache.load(&b, Kind::Web, stamp).is_none());
            fs::write(&slot_a, b"not a complete entry").unwrap();
            assert!(cache.load(&a, Kind::Web, stamp).is_none());
            cache.store(
                &a,
                Kind::Web,
                stamp,
                &Decoded::Pixels(ColorImage::new([2, 2], Color32::RED), 1),
            );
            assert!(cache.load(&a, Kind::Web, stamp).is_some());
        });
    }

    #[test]
    fn first_hit_after_restart_survives_the_first_eviction() {
        check_first_eviction(|cache, path, stamp| {
            assert!(cache.load(path, Kind::Photo, stamp).is_some());
        });
    }

    #[test]
    fn hit_while_writer_holds_usage_returns_immediately_and_survives_eviction() {
        check_first_eviction(|cache, path, stamp| {
            std::thread::scope(|scope| {
                let (tx, rx) = std::sync::mpsc::channel();
                let writer = cache.usage.lock().unwrap();
                scope.spawn(move || {
                    let _ = tx.send(cache.load(path, Kind::Photo, stamp).is_some());
                });
                // Always release the simulated writer, even if the reader regresses.
                let result = rx.recv_timeout(Duration::from_secs(3));
                drop(writer);
                assert_eq!(result, Ok(true));
            });
        });
    }

    fn check_first_eviction(hit: impl FnOnce(&DiskCache, &Path, Stamp)) {
        crate::library::tests::fixture(|dir| {
            let root = dir.join("cache");
            let cache = DiskCache::new(root.clone());
            let paths = ["a.png", "b.png", "c.png"].map(|p| dir.join(p));
            let stamps = paths.each_ref().map(|p| {
                fs::write(p, b"source").unwrap();
                Stamp::read(p).unwrap()
            });
            let picture = Decoded::Pixels(ColorImage::new([80, 60], Color32::WHITE), 1);
            let mut total = 0;
            for i in 0..2 {
                cache.store(&paths[i], Kind::Photo, stamps[i], &picture);
                let file = File::options()
                    .write(true)
                    .open(cache.slot(&paths[i], Kind::Photo))
                    .unwrap();
                file.set_modified(
                    SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(100 + i as u64),
                )
                .unwrap();
                total += file.metadata().unwrap().len();
            }
            drop(cache);
            let mut restarted = DiskCache::new(root);
            restarted.limit = total + 64;
            hit(&restarted, &paths[0], stamps[0]);
            assert!(!restarted.usage.lock().unwrap().scanned);
            restarted.store(&paths[2], Kind::Photo, stamps[2], &picture);
            for i in 0..3 {
                assert_eq!(
                    restarted.load(&paths[i], Kind::Photo, stamps[i]).is_some(),
                    i != 1
                );
            }
            assert!(restarted.usage.lock().unwrap().bytes <= restarted.limit);
        });
    }

    #[test]
    fn evicts_owned_slots_without_touching_unrelated_files() {
        crate::library::tests::fixture(|dir| {
            let a = dir.join("a.png");
            let b = dir.join("b.png");
            fs::write(&a, b"a").unwrap();
            fs::write(&b, b"b").unwrap();
            let root = dir.join("cache");
            let mut cache = DiskCache::new(root.clone());
            let stamp_a = Stamp::read(&a).unwrap();
            let stamp_b = Stamp::read(&b).unwrap();
            let picture = Decoded::Pixels(ColorImage::new([80, 60], Color32::WHITE), 1);
            cache.store(&a, Kind::Photo, stamp_a, &picture);
            let slot_a = cache.slot(&a, Kind::Photo);
            cache.limit = fs::metadata(&slot_a).unwrap().len() + 64;
            fs::write(root.join("leave-alone.bin"), b"unrelated").unwrap();
            cache.store(&b, Kind::Photo, stamp_b, &picture);
            assert!(!slot_a.exists());
            assert_eq!(
                fs::read(root.join("leave-alone.bin")).unwrap(),
                b"unrelated"
            );
            assert!(cache.load(&b, Kind::Photo, stamp_b).is_some());
        });
    }
}
