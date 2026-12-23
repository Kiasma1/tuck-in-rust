//! Bounded, asynchronous thumbnails and Quick Look. A busy thumbnail queue must
//! never delay opening a full-size preview.
#[path = "preview_blank.rs"]
mod blank;
#[path = "preview_disk.rs"]
mod disk;
use disk::{DiskCache, Kind, Stamp};

use crate::library::Item;
use egui::{ColorImage, Context, TextureHandle, TextureOptions};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs::File,
    io::{BufReader, Cursor, Read},
    path::{Path, PathBuf},
    sync::{
        mpsc::{self, Receiver, SyncSender},
        Arc, Condvar, Mutex,
    },
};

pub enum Content {
    Picture(TextureHandle, u32),
    Text(String),
    Sheet(Vec<Vec<String>>),
    BlankWeb,
    Other,
}
enum Decoded {
    Pixels(ColorImage, u32),
    Ready(Content),
}
#[derive(Clone, Copy, Hash, Eq, PartialEq)]
enum Render {
    Card,
    Full(u32),
    Web,
}

// A 960 × 600 web texture takes about 2.2 MiB. Grow the web bucket to
// cover visible cards on dense layouts, then shrink it when those cards go away.
const WARM_LIMIT: [usize; 3] = [24, 160, 3];
const MAX_LIMIT: [usize; 3] = [96, 160, 3];

impl Render {
    fn bucket(self) -> usize {
        match self {
            Self::Web => 0,
            Self::Card => 1,
            Self::Full(_) => 2,
        }
    }
}

#[derive(Clone, Hash, Eq, PartialEq)]
struct Key {
    path: PathBuf,
    stamp: u64,
    size: u64,
    render: Render,
    directory: bool,
    revision: u64,
}

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
pub(super) enum Priority {
    QuickLook,
    Hovered,
    Visible,
    Nearby,
}

#[derive(Clone, Copy)]
enum Lane {
    Web,
    QuickLook,
    Text,
    Document,
    Image,
}
impl Lane {
    const WORKERS: [(Self, usize); 5] = [
        (Self::Web, 1),
        (Self::QuickLook, 1),
        (Self::Text, 1),
        (Self::Document, 1),
        (Self::Image, 2),
    ];
}

#[derive(Default)]
struct Dispatch {
    queues: [VecDeque<Key>; 5],
    running: HashSet<Key>,
    wanted: HashSet<Key>,
    ctx: Option<Context>,
    disk: Option<Arc<DiskCache>>,
    stopped: bool,
}

impl Dispatch {
    fn replace(&mut self, requests: Vec<(Key, Demand)>) {
        self.wanted.clear();
        for queue in &mut self.queues {
            queue.clear();
        }
        for (key, demand) in requests {
            let queue = &mut self.queues[demand.lane as usize];
            if self.running.contains(&key) {
                self.wanted.insert(key);
            } else if queue.len() < 96 {
                self.wanted.insert(key.clone());
                queue.push_back(key);
            }
        }
    }
}

#[derive(Clone, Copy)]
struct Demand {
    lane: Lane,
    priority: Priority,
    order: usize,
}

type Scheduler = Arc<(Mutex<Dispatch>, Condvar)>;
type VersionCheck = (Key, Option<Stamp>);
type ResultMsg = (Key, Option<Decoded>, Option<Stamp>);

struct SourceMonitor {
    check: SyncSender<(Context, Vec<VersionCheck>)>,
    changed: Receiver<Vec<VersionCheck>>,
    next: std::time::Instant,
}

impl SourceMonitor {
    fn start() -> Self {
        let (check, work) = mpsc::sync_channel::<(Context, Vec<VersionCheck>)>(1);
        let (out, changed) = mpsc::sync_channel(1);
        std::thread::spawn(move || {
            for (ctx, entries) in work {
                let changed: Vec<_> = entries
                    .into_iter()
                    .filter(|(key, expected)| Stamp::read(&key.path) != *expected)
                    .collect();
                if !changed.is_empty() {
                    if out.send(changed).is_err() {
                        break;
                    }
                    ctx.request_repaint();
                }
            }
        });
        Self {
            check,
            changed,
            next: std::time::Instant::now(),
        }
    }

    fn watch(
        &mut self,
        ctx: &Context,
        visible: &HashSet<Key>,
        stamps: &HashMap<Key, Option<Stamp>>,
    ) {
        let now = std::time::Instant::now();
        if now < self.next || visible.is_empty() {
            return;
        }
        let checks = visible
            .iter()
            .filter_map(|key| stamps.get(key).map(|stamp| (key.clone(), *stamp)))
            .collect::<Vec<_>>();
        if !checks.is_empty() && self.check.try_send((ctx.clone(), checks)).is_ok() {
            self.next = now + std::time::Duration::from_secs(1);
        }
    }
}

fn thumbnail_kind(key: &Key) -> Option<Kind> {
    if key.directory {
        return None;
    }
    let suffix = ext(&key.path);
    if matches!(suffix.as_str(), "html" | "htm") {
        Some(Kind::Web)
    } else if crate::library::IMAGES
        .split_ascii_whitespace()
        .any(|ext| ext == suffix)
    {
        Some(Kind::Photo)
    } else {
        None
    }
}

fn load_preview(
    key: &Key,
    disk: Option<&DiskCache>,
    cancelled: &impl Fn() -> bool,
) -> (Option<Decoded>, Option<Stamp>, Option<Kind>) {
    let kind = thumbnail_kind(key);
    let stamp = kind.and_then(|_| Stamp::read(&key.path));
    let stored_kind = match (key.render, kind) {
        (Render::Card, Some(Kind::Photo)) => Some(Kind::Photo),
        (Render::Web, Some(Kind::Web)) => Some(Kind::Web),
        _ => None,
    };
    let cached = match (disk, stamp, stored_kind) {
        (Some(disk), Some(stamp), Some(kind)) => disk.load(&key.path, kind, stamp),
        _ => None,
    };
    let persist = cached.is_none().then_some(stored_kind).flatten();
    let data = cached.or_else(|| {
        let size = stamp.map_or(key.size, Stamp::size);
        if key.render == Render::Web {
            (size <= 4 * 1024 * 1024)
                .then(|| webpage(&key.path, true, cancelled))
                .flatten()
        } else {
            decode(key, size)
        }
    });
    if kind.is_some() && Stamp::read(&key.path) != stamp || cancelled() {
        return (None, None, None);
    }
    (
        Some(data.unwrap_or(Decoded::Ready(Content::Other))),
        stamp,
        persist,
    )
}

pub struct Cache {
    scheduler: Scheduler,
    results: Receiver<ResultMsg>,
    requests: HashMap<Key, Demand>,
    loaded: HashMap<Key, (u64, Content)>,
    keep: HashSet<Key>,
    stamps: HashMap<Key, Option<Stamp>>,
    monitor: Option<SourceMonitor>,
    limits: [usize; 3],
    revision: u64,
    clock: u64,
}

fn worker(lane: Lane, queue: Scheduler, out: SyncSender<ResultMsg>) {
    std::thread::spawn(move || {
        #[cfg(windows)]
        let initialized = unsafe {
            windows::Win32::System::Com::CoInitializeEx(
                None,
                windows::Win32::System::Com::COINIT_MULTITHREADED,
            )
            .is_ok()
        };
        let (mutex, wake) = &*queue;
        loop {
            let (key, ctx, disk) = {
                let mut state = wake
                    .wait_while(mutex.lock().unwrap(), |state| {
                        !state.stopped && state.queues[lane as usize].is_empty()
                    })
                    .unwrap();
                if state.stopped {
                    break;
                }
                let key = state.queues[lane as usize].pop_front().unwrap();
                state.running.insert(key.clone());
                (key, state.ctx.as_ref().unwrap().clone(), state.disk.clone())
            };
            let abandoned = std::cell::Cell::new(false);
            let cancelled = || {
                if !abandoned.get() && !mutex.lock().unwrap().wanted.contains(&key) {
                    abandoned.set(true);
                }
                abandoned.get()
            };
            let (data, stamp, persist) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    load_preview(&key, disk.as_deref(), &cancelled)
                }))
                .unwrap_or((Some(Decoded::Ready(Content::Other)), None, None));
            let pending_write = match (disk, stamp, persist, &data) {
                (Some(disk), Some(stamp), Some(kind), Some(Decoded::Pixels(image, n))) => {
                    Some((disk, stamp, kind, Decoded::Pixels(image.clone(), *n)))
                }
                (Some(disk), Some(stamp), Some(kind), Some(Decoded::Ready(Content::BlankWeb))) => {
                    Some((disk, stamp, kind, Decoded::Ready(Content::BlankWeb)))
                }
                _ => None,
            };
            if out.send((key.clone(), data, stamp)).is_err() {
                break;
            }
            ctx.request_repaint();
            if let Some((disk, stamp, kind, content)) = pending_write {
                disk.store(&key.path, kind, stamp, &content);
            }
        }
        #[cfg(windows)]
        if initialized {
            unsafe {
                windows::Win32::System::Com::CoUninitialize();
            }
        }
    });
}
impl Default for Cache {
    fn default() -> Self {
        let (cache, tx) = Self::channel();
        for (lane, count) in Lane::WORKERS {
            for _ in 0..count {
                worker(lane, cache.scheduler.clone(), tx.clone());
            }
        }
        cache
    }
}

impl Drop for Cache {
    fn drop(&mut self) {
        let (mutex, wake) = &*self.scheduler;
        let mut state = mutex.lock().unwrap();
        state.stopped = true;
        state.wanted.clear();
        wake.notify_all();
    }
}

impl Cache {
    fn channel() -> (Self, SyncSender<ResultMsg>) {
        let (tx, results) = mpsc::sync_channel(6);
        let cache = Self {
            scheduler: Arc::new((Mutex::new(Dispatch::default()), Condvar::new())),
            results,
            requests: HashMap::new(),
            loaded: HashMap::new(),
            keep: HashSet::new(),
            stamps: HashMap::new(),
            monitor: None,
            limits: WARM_LIMIT,
            revision: 0,
            clock: 0,
        };
        (cache, tx)
    }

    pub(super) fn use_disk(&mut self, path: PathBuf) {
        self.scheduler.0.lock().unwrap().disk = Some(Arc::new(DiskCache::new(path)));
        self.monitor = Some(SourceMonitor::start());
    }

    fn key(&self, item: &Item, render: Render) -> Key {
        Key {
            path: item.path.clone(),
            stamp: item.modified,
            size: item.size,
            render,
            directory: item.is_dir,
            revision: self.revision,
        }
    }

    pub fn invalidate(&mut self) {
        self.revision += 1;
        self.loaded.clear();
        self.stamps.clear();
        self.requests.clear();
        self.keep.clear();
        self.limits = WARM_LIMIT;
        self.scheduler.0.lock().unwrap().replace(Vec::new());
    }

    // Admit visible cards before nearby prefetch, including hits. A completed
    // prefetch can then use a spare slot without displacing an on-screen card.
    pub fn finish_frame(&mut self, ctx: &Context) {
        let mut requests: Vec<_> = self.requests.drain().collect();
        requests.sort_unstable_by_key(|(_, demand)| (demand.priority, demand.order));
        let mut visible = [0; 3];
        for (key, demand) in &requests {
            if demand.priority < Priority::Nearby {
                visible[key.render.bucket()] += 1;
            }
        }
        self.limits = std::array::from_fn(|i| visible[i].clamp(WARM_LIMIT[i], MAX_LIMIT[i]));

        self.keep.clear();
        let mut current = HashSet::new();
        let mut admitted = [0; 3];
        requests.retain(|(key, demand)| {
            let bucket = key.render.bucket();
            if admitted[bucket] == self.limits[bucket] {
                return false;
            }
            admitted[bucket] += 1;
            self.keep.insert(key.clone());
            if self.monitor.is_some()
                && demand.priority < Priority::Nearby
                && self.stamps.contains_key(key)
            {
                current.insert(key.clone());
            }
            !self.loaded.contains_key(key)
        });
        // The active set may have shrunk after scrolling, zooming or closing
        // the drawer. Trim only unprotected entries down to the smaller limit.
        for bucket in 0..self.limits.len() {
            self.trim(bucket, self.limits[bucket]);
        }
        if let Some(monitor) = &mut self.monitor {
            monitor.watch(ctx, &current, &self.stamps);
        }
        let (mutex, wake) = &*self.scheduler;
        let mut state = mutex.lock().unwrap();
        state.ctx.get_or_insert_with(|| ctx.clone());
        state.replace(requests);
        if state.queues.iter().any(|queue| !queue.is_empty()) {
            wake.notify_all();
        }
    }

    fn trim(&mut self, bucket: usize, limit: usize) {
        let entries = self
            .loaded
            .iter()
            .filter(|(key, _)| key.render.bucket() == bucket);
        let excess = entries.clone().count().saturating_sub(limit);
        if excess == 0 {
            return;
        }
        let mut evictable: Vec<_> = entries
            .filter(|(key, _)| !self.keep.contains(key))
            .collect();
        evictable.sort_unstable_by_key(|(_, (last, _))| *last);
        let victims: Vec<_> = evictable
            .into_iter()
            .take(excess)
            .map(|(key, _)| key.clone())
            .collect();
        for key in victims {
            self.loaded.remove(&key);
            self.stamps.remove(&key);
        }
    }

    pub(super) fn web_blank_ready(&self) -> bool {
        self.loaded
            .values()
            .any(|(_, content)| matches!(content, Content::BlankWeb))
    }

    pub fn web_ready(&self) -> bool {
        self.loaded
            .iter()
            .any(|(k, (_, data))| k.render == Render::Web && matches!(data, Content::Picture(..)))
    }

    pub fn poll(&mut self, ctx: &Context) {
        if let Some(monitor) = &self.monitor {
            while let Ok(changed) = monitor.changed.try_recv() {
                for (key, old) in changed {
                    if self.stamps.get(&key) == Some(&old) {
                        self.loaded.remove(&key);
                        self.stamps.remove(&key);
                    }
                }
            }
        }
        for _ in 0..6 {
            let Ok((key, data, stamp)) = self.results.try_recv() else {
                return;
            };
            let accept = {
                let mut state = self.scheduler.0.lock().unwrap();
                state.running.remove(&key);
                state.wanted.contains(&key)
            };
            let Some(data) = data.filter(|_| accept && key.revision == self.revision) else {
                continue;
            };
            let bucket = key.render.bucket();
            self.trim(bucket, self.limits[bucket] - 1);
            let content = match data {
                Decoded::Pixels(p, n) => Content::Picture(
                    ctx.load_texture("file-preview", p, TextureOptions::LINEAR),
                    n,
                ),
                Decoded::Ready(c) => c,
            };
            self.clock += 1;
            if self.monitor.is_some() && thumbnail_kind(&key).is_some() {
                self.stamps.insert(key.clone(), stamp);
            }
            self.loaded.insert(key, (self.clock, content));
        }
        ctx.request_repaint();
    }

    pub fn get(&mut self, item: &Item, page: Option<u32>) -> Option<&Content> {
        self.request(
            item,
            page,
            if page.is_some() {
                Priority::QuickLook
            } else {
                Priority::Visible
            },
        )
    }

    pub fn request(
        &mut self,
        item: &Item,
        page: Option<u32>,
        priority: Priority,
    ) -> Option<&Content> {
        let web_key = (!item.is_dir && html(&item.path)).then(|| self.key(item, Render::Web));
        if let Some(key) = web_key {
            // A failed render falls back to text, using the limit for the view.
            if !matches!(self.loaded.get(&key), Some((_, Content::Other))) {
                return self.ensure(key, Lane::Web, priority);
            }
            self.ensure(key, Lane::Web, priority);
        }
        let render = page.map_or(Render::Card, Render::Full);
        let lane = if page.is_some() {
            Lane::QuickLook
        } else if item.is_dir {
            Lane::Document
        } else {
            let suffix = ext(&item.path);
            if is_text(&suffix) {
                Lane::Text
            } else if matches!(
                suffix.as_str(),
                "pdf" | "docx" | "xlsx" | "pptx" | "doc" | "ppt" | "xls" | "zip"
            ) {
                Lane::Document
            } else {
                Lane::Image
            }
        };
        self.ensure(self.key(item, render), lane, priority)
    }

    fn ensure(&mut self, key: Key, lane: Lane, priority: Priority) -> Option<&Content> {
        let order = self.requests.len();
        self.requests
            .entry(key.clone())
            .and_modify(|request| request.priority = request.priority.min(priority))
            .or_insert(Demand {
                lane,
                priority,
                order,
            });
        let (last, content) = self.loaded.get_mut(&key)?;
        self.clock += 1;
        *last = self.clock;
        Some(content)
    }

    pub fn first_page_thumbnail(&mut self, item: &Item, page: u32) -> Option<&TextureHandle> {
        if page != 0 {
            return None;
        }
        let key = self.key(item, Render::Card);
        if !self.loaded.contains_key(&key) {
            return None;
        }
        let Content::Picture(texture, _) = self.ensure(key, Lane::Image, Priority::QuickLook)?
        else {
            return None;
        };
        Some(texture)
    }
}
pub fn ext(path: &Path) -> String {
    path.extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase()
}
pub fn html(path: &Path) -> bool {
    matches!(ext(path).as_str(), "html" | "htm")
}

fn browser() -> Option<PathBuf> {
    ["ProgramFiles", "ProgramFiles(x86)"]
        .into_iter()
        .filter_map(std::env::var_os)
        .flat_map(|root| {
            [
                r"Google\Chrome\Application\chrome.exe",
                r"Microsoft\Edge\Application\msedge.exe",
            ]
            .map(|p| Path::new(&root).join(p))
        })
        .find(|p| p.is_file())
}

pub fn browser_preview(path: &Path) -> Result<(), String> {
    if !html(path) || !path.is_absolute() || !path.is_file() {
        return Err("找不到 HTML 文件".into());
    }
    if let Some(exe) = browser() {
        std::process::Command::new(exe)
            .arg(path)
            .spawn()
            .map(|_| ())
            .map_err(|e| e.to_string())
    } else {
        open::that(path).map_err(|e| e.to_string())
    }
}

// Render static markup in a sandboxed child document using a disposable browser
// profile. Only an explicit browser preview opens the original document.
fn webpage(path: &Path, big: bool, cancelled: &impl Fn() -> bool) -> Option<Decoded> {
    use std::{
        fs,
        os::windows::process::CommandExt,
        process::{Command, Stdio},
        time::{Duration, Instant, SystemTime},
    };
    if cancelled() {
        return None;
    }
    let exe = browser()?;
    let mut buf = Vec::new();
    File::open(path)
        .ok()?
        .take(4194305)
        .read_to_end(&mut buf)
        .ok()?;
    if buf.len() > 4194304 {
        return None;
    }
    let source = plain(&buf).replace('&', "&amp;").replace('"', "&quot;");
    let wrapper = format!(
        r#"<!doctype html><meta charset=utf-8><meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; img-src data:; font-src data:; frame-src 'self' about:; base-uri 'none'; form-action 'none'"><style>iframe{{border:none;position:fixed;inset:0;width:100%;height:100%;background:white}}</style><iframe sandbox="" srcdoc="{source}"></iframe>"#
    );
    let nonce = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .ok()?
        .as_nanos();
    let base = std::env::temp_dir();
    let root = base.join(format!("TuckIn-page-{}-{nonce}", std::process::id()));
    fs::create_dir(&root).ok()?;
    let real = fs::canonicalize(&root).ok()?;
    let result = (|| {
        let page = root.join("preview.html");
        let out = root.join("page.png");
        fs::write(&page, wrapper).ok()?;
        let mut child = Command::new(exe)
            .creation_flags(0x08000000)
            .args([
                "--headless=new",
                "--disable-background-networking",
                "--no-first-run",
                "--disable-extensions",
                "--disable-sync",
                "--disable-component-update",
                "--disable-default-apps",
                "--no-default-browser-check",
                "--hide-scrollbars",
                "--window-size=960,600",
                "--disable-gpu",
                "--host-resolver-rules=MAP * ~NOTFOUND",
                "--proxy-server=127.0.0.1:1",
            ])
            .arg(format!(
                "--user-data-dir={}",
                root.join("profile").display()
            ))
            .arg(format!("--screenshot={}", out.display()))
            .arg(page)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let start = Instant::now();
        loop {
            if let Ok(Some(status)) = child.try_wait() {
                if !status.success() {
                    return None;
                }
                break;
            }
            if cancelled() || start.elapsed() > Duration::from_secs(9) {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            std::thread::sleep(Duration::from_millis(40));
        }
        let rendered = raster(BufReader::new(File::open(out).ok()?), big, 1)?;
        match &rendered {
            Decoded::Pixels(image, _) if blank::is_blank_web(image) => {
                Some(Decoded::Ready(Content::BlankWeb))
            }
            _ => Some(rendered),
        }
    })();
    if fs::canonicalize(&root).ok().as_ref() == Some(&real)
        && real.parent() == fs::canonicalize(&base).ok().as_deref()
    {
        let _ = fs::remove_dir_all(&root);
    }
    result
}

pub fn app(path: &Path) -> bool {
    matches!(
        ext(path).as_str(),
        "exe" | "lnk" | "url" | "app" | "appref-ms"
    )
}
fn is_text(suffix: &str) -> bool {
    matches!(
        suffix,
        "txt"
            | "md"
            | "markdown"
            | "csv"
            | "tsv"
            | "log"
            | "rs"
            | "py"
            | "js"
            | "jsx"
            | "ts"
            | "tsx"
            | "json"
            | "jsonl"
            | "yaml"
            | "yml"
            | "toml"
            | "html"
            | "htm"
            | "xml"
            | "ini"
            | "css"
            | "sql"
            | "sh"
            | "bat"
            | "ps1"
            | "go"
            | "c"
            | "cpp"
            | "h"
            | "java"
            | "srt"
            | "rt"
    )
}
fn decode(key: &Key, size: u64) -> Option<Decoded> {
    let path = &key.path;
    let big = matches!(key.render, Render::Full(_));
    if key.directory {
        let mut entries = std::fs::read_dir(path)
            .ok()?
            .take(if big { 500 } else { 4 })
            .flatten()
            .map(|f| f.file_name().to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        entries.sort();
        return Some(Decoded::Ready(Content::Text(entries.join("\n"))));
    }
    let suffix = ext(path);
    let content = match suffix.as_str() {
        "png" | "jpg" | "jpeg" | "bmp" | "webp" | "gif" | "tif" | "tiff" | "ico"
            if size <= 64 * 1024 * 1024 =>
        {
            let file = BufReader::new(File::open(path).ok()?);
            return raster(file, big, 1);
        }
        #[cfg(windows)]
        "pdf" if size <= 128 * 1024 * 1024 => {
            return native::pdf(
                path,
                if let Render::Full(page) = key.render {
                    page
                } else {
                    0
                },
                big,
            )
        }
        "docx" | "xlsx" | "pptx" | "zip" if size <= 48 * 1024 * 1024 => office(path, &suffix, big)?,
        _ if is_text(&suffix) => {
            let mut buf = Vec::new();
            let cap = if big { 256 * 1024 } else { 2048 };
            File::open(path)
                .ok()?
                .take(cap)
                .read_to_end(&mut buf)
                .ok()?;
            let mut s = plain(&buf);
            if suffix == "csv" || suffix == "tsv" {
                let sep = if suffix == "tsv" { '\t' } else { ',' };
                Content::Sheet(csv_rows(&s, sep, if big { 800 } else { 6 }, size > cap))
            } else {
                if size > cap {
                    s.push_str("\n…");
                }
                Content::Text(s)
            }
        }
        #[cfg(windows)]
        _ if app(path)
            || matches!(
                suffix.as_str(),
                "mov"
                    | "mkv"
                    | "mp4"
                    | "webm"
                    | "avi"
                    | "jpg"
                    | "jpeg"
                    | "png"
                    | "heic"
                    | "avif"
                    | "doc"
                    | "xls"
                    | "ppt"
                    | "svg"
            ) =>
        {
            return native::shell(path, app(path), big).map(|p| Decoded::Pixels(p, 1));
        }
        _ => return None,
    };
    Some(Decoded::Ready(content))
}
fn plain(buf: &[u8]) -> String {
    if buf.starts_with(&[255, 254]) || buf.starts_with(&[254, 255]) {
        let units = buf[2..].as_chunks::<2>().0.iter().map(|b| {
            if buf[0] == 255 {
                u16::from_le_bytes([b[0], b[1]])
            } else {
                u16::from_be_bytes([b[0], b[1]])
            }
        });
        String::from_utf16_lossy(&units.collect::<Vec<_>>())
    } else {
        String::from_utf8_lossy(buf.strip_prefix(&[239, 187, 191]).unwrap_or(buf)).into_owned()
    }
}
const MAX_COLUMNS: usize = 64;

fn csv_rows(text: &str, sep: char, limit: usize, truncated: bool) -> Vec<Vec<String>> {
    let mut chars = text.chars().peekable();
    let mut rows = Vec::new();
    while chars.peek().is_some() && rows.len() < limit {
        let mut row = Vec::new();
        loop {
            let mut field = String::new();
            let mut quoted = chars.next_if_eq(&'"').is_some();
            let end = loop {
                match chars.next() {
                    Some('"') if quoted => {
                        if chars.next_if_eq(&'"').is_some() {
                            field.push('"');
                        } else {
                            quoted = false;
                        }
                    }
                    Some(c) if !quoted && c == sep => break false,
                    Some('\r') if !quoted => {
                        chars.next_if_eq(&'\n');
                        break true;
                    }
                    Some('\n') if !quoted => break true,
                    Some(c) => field.push(c),
                    // The byte limit may cut through a quoted field, even
                    // when the input happens to end in a newline.
                    None if truncated => {
                        rows.push(vec!["…".into()]);
                        return rows;
                    }
                    None => break true,
                }
            };
            // Read past omitted fields to find the true record boundary.
            if row.len() < MAX_COLUMNS {
                row.push(field);
            }
            if end {
                rows.push(row);
                break;
            }
        }
    }
    rows
}
fn raster<R: std::io::BufRead + std::io::Seek>(
    stream: R,
    big: bool,
    pages: u32,
) -> Option<Decoded> {
    let mut reader = image::ImageReader::new(stream).with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(12288);
    limits.max_image_height = Some(12288);
    limits.max_alloc = Some(128 << 20);
    reader.limits(limits);
    let img = reader.decode().ok()?;
    let edge = if big { 1800 } else { 320 };
    let buf = if img.width().max(img.height()) > edge {
        img.thumbnail(edge, edge).to_rgba8()
    } else {
        img.into_rgba8()
    };
    Some(Decoded::Pixels(
        ColorImage::from_rgba_unmultiplied(
            [buf.width() as usize, buf.height() as usize],
            buf.as_raw(),
        ),
        pages,
    ))
}

// Read only the necessary XML parts. Never unpack or execute embedded objects.
fn part(zip: &mut zip::ZipArchive<File>, name: &str, limit: u64) -> Option<String> {
    let mut text = String::new();
    zip.by_name(name)
        .ok()?
        .take(limit)
        .read_to_string(&mut text)
        .ok()?;
    Some(text)
}
fn office(path: &Path, suffix: &str, big: bool) -> Option<Content> {
    if suffix == "zip" && !big {
        return None;
    }
    let mut zip = zip::ZipArchive::new(File::open(path).ok()?).ok()?;
    let limit = if big { 2 << 20 } else { 128 << 10 };
    match suffix {
        "zip" => Some(Content::Text(
            zip.file_names()
                .take(500)
                .map(|s| s.chars().take(256).collect::<String>())
                .collect::<Vec<_>>()
                .join("\n"),
        )),
        "xlsx" => {
            let names = part(&mut zip, "xl/sharedStrings.xml", limit).unwrap_or_default();
            let table = xml_rows(&names, &[], true, 8192)
                .into_iter()
                .flatten()
                .collect::<Vec<_>>();
            let sheet = part(&mut zip, "xl/worksheets/sheet1.xml", limit)?;
            Some(Content::Sheet(xml_rows(
                &sheet,
                &table,
                false,
                if big { 800 } else { 6 },
            )))
        }
        "docx" => Some(Content::Text(xml_text(
            &part(&mut zip, "word/document.xml", limit)?,
            if big { 131072 } else { 1024 },
        ))),
        _ => {
            let mut text = String::new();
            for n in 1..=if big { 40 } else { 1 } {
                let Some(xml) = part(&mut zip, &format!("ppt/slides/slide{n}.xml"), 256 << 10)
                else {
                    break;
                };
                text.push_str(&format!("—  {n}  —\n{}\n", xml_text(&xml, 8192)));
            }
            (!text.is_empty()).then_some(Content::Text(text))
        }
    }
}
use quick_xml::{events::Event, Reader};
fn collect_text(e: Event<'_>, out: &mut String) {
    match e {
        Event::Text(t) => {
            if let Ok(s) = t.decode() {
                out.push_str(&s)
            }
        }
        Event::CData(t) => {
            if let Ok(s) = t.decode() {
                out.push_str(&s)
            }
        }
        Event::GeneralRef(r) => {
            if let Ok(Some(c)) = r.resolve_char_ref() {
                out.push(c)
            } else if let Ok(s) = r.decode() {
                if let Some(t) = quick_xml::escape::resolve_predefined_entity(&s) {
                    out.push_str(t);
                }
            }
        }
        _ => (),
    }
}
fn xml_text(xml: &str, limit: usize) -> String {
    let mut reader = Reader::from_str(xml);
    let (mut out, mut read) = (String::new(), false);
    while let Ok(e) = reader.read_event() {
        match e {
            Event::Start(t) => read = t.local_name().as_ref() == b"t",
            Event::End(t) => {
                read = false;
                if t.local_name().as_ref() == b"p" {
                    out.push('\n');
                }
            }
            Event::Empty(t) => match t.local_name().as_ref() {
                b"tab" => out.push('\t'),
                b"br" => out.push('\n'),
                _ => (),
            },
            Event::Eof => break,
            _ if read => collect_text(e, &mut out),
            _ => (),
        }
        if out.len() >= limit {
            break;
        }
    }
    out
}
fn xml_rows(xml: &str, table: &[String], names: bool, max_rows: usize) -> Vec<Vec<String>> {
    let mut reader = Reader::from_str(xml);
    let (mut rows, mut row, mut val) = (Vec::new(), Vec::new(), String::new());
    let (mut read, mut shared, mut budget) = (false, false, 512usize << 10);
    // A cell can omit its coordinate and follow the previous one, including
    // when that previous cell was outside our preview.
    let mut column = 0;
    while let Ok(e) = reader.read_event() {
        match e {
            Event::Start(ref t) | Event::Empty(ref t) if t.local_name().as_ref() == b"c" => {
                shared = false;
                val.clear();
                for a in t.attributes().flatten() {
                    if a.key.as_ref() == b"t" {
                        shared = a.value.as_ref() == b"s"
                    }
                    if a.key.as_ref() == b"r" {
                        let col = a
                            .value
                            .iter()
                            .map(u8::to_ascii_uppercase)
                            .take_while(u8::is_ascii_uppercase)
                            .take(3)
                            .fold(0usize, |x, b| x * 26 + (b - b'A' + 1) as usize);
                        column = col.checked_sub(1).unwrap_or(MAX_COLUMNS);
                    }
                }
                if matches!(e, Event::Empty(_)) {
                    column += 1;
                }
            }
            Event::Start(t) => read = matches!(t.local_name().as_ref(), b"v" | b"t"),
            Event::Empty(t) if names && t.local_name().as_ref() == b"si" => {
                rows.push(vec![String::new()]);
            }
            Event::End(t) => {
                read = false;
                let tag = t.local_name();
                if tag.as_ref() == b"c" || names && tag.as_ref() == b"si" {
                    if column < MAX_COLUMNS {
                        if shared {
                            val = val
                                .parse::<usize>()
                                .ok()
                                .and_then(|v| table.get(v))
                                .cloned()
                                .unwrap_or_else(|| "（文本不可用）".into());
                        }
                        budget = budget.saturating_sub(val.len() + 16);
                        if row.len() <= column {
                            row.resize_with(column + 1, String::new);
                        }
                        row[column] = std::mem::take(&mut val);
                    }
                    val.clear();
                    column += 1;
                }
                if tag.as_ref() == b"row" || names && tag.as_ref() == b"si" {
                    rows.push(std::mem::take(&mut row));
                    column = 0;
                }
            }
            Event::Eof => break,
            _ if read => collect_text(e, &mut val),
            _ => (),
        }
        if rows.len() >= max_rows || budget == 0 {
            break;
        }
    }
    rows
}

#[cfg(windows)]
mod native {
    use super::*;
    use windows::{
        core::{HSTRING, PCWSTR},
        Data::Pdf::{PdfDocument, PdfPageRenderOptions},
        Storage::{
            StorageFile,
            Streams::{DataReader, InMemoryRandomAccessStream},
        },
        Win32::{
            Foundation::SIZE,
            Graphics::Gdi::*,
            UI::Shell::{
                IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_ICONONLY,
                SIIGBF_THUMBNAILONLY,
            },
        },
    };
    pub fn pdf(path: &Path, n: u32, big: bool) -> Option<Decoded> {
        let file = StorageFile::GetFileFromPathAsync(&HSTRING::from(path.as_os_str()))
            .ok()?
            .join()
            .ok()?;
        let doc = PdfDocument::LoadFromFileAsync(&file).ok()?.join().ok()?;
        let count = doc.PageCount().ok()?;
        let page = doc.GetPage(n).ok()?;
        let size = page.Size().ok()?;
        let scale = if big { 1600.0 } else { 320.0 } / size.Width.max(size.Height).max(1.0);
        let opts = PdfPageRenderOptions::new().ok()?;
        opts.SetDestinationWidth((size.Width * scale).clamp(1., 1600.) as u32)
            .ok()?;
        opts.SetDestinationHeight((size.Height * scale).clamp(1., 1600.) as u32)
            .ok()?;
        let out = InMemoryRandomAccessStream::new().ok()?;
        page.RenderWithOptionsToStreamAsync(&out, &opts)
            .ok()?
            .join()
            .ok()?;
        let len = out.Size().ok()?;
        if len > 24 << 20 {
            return None;
        }
        let stream = out.GetInputStreamAt(0).ok()?;
        let reader = DataReader::CreateDataReader(&stream).ok()?;
        let mut pixels = vec![0; reader.LoadAsync(len as u32).ok()?.join().ok()? as usize];
        reader.ReadBytes(&mut pixels).ok()?;
        raster(Cursor::new(pixels), big, count)
    }
    pub fn shell(path: &Path, icon: bool, big: bool) -> Option<ColorImage> {
        let wide = HSTRING::from(path.as_os_str());
        let dim = if icon {
            96
        } else if big {
            1024
        } else {
            320
        };
        // SHCreateItemFromParsingName and GetImage return a caller-owned
        // HBITMAP. Release both handles even if the pixel format is rejected.
        unsafe {
            let factory: IShellItemImageFactory =
                SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None).ok()?;
            let bmp = factory
                .GetImage(
                    SIZE { cx: dim, cy: dim },
                    if icon {
                        SIIGBF_ICONONLY
                    } else {
                        SIIGBF_THUMBNAILONLY
                    },
                )
                .ok()?;
            let handle = HGDIOBJ(bmp.0);
            let mut desc = BITMAP::default();
            let got = GetObjectW(
                handle,
                std::mem::size_of::<BITMAP>() as i32,
                Some((&mut desc as *mut BITMAP).cast()),
            );
            let (w, h) = (desc.bmWidth, desc.bmHeight);
            if got == 0 || !(1..=2048).contains(&w) || !(1..=2048).contains(&h) {
                let _ = DeleteObject(handle);
                return None;
            }
            let mut info = BITMAPINFO::default();
            info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
            info.bmiHeader.biWidth = w;
            info.bmiHeader.biHeight = -h;
            info.bmiHeader.biPlanes = 1;
            info.bmiHeader.biBitCount = 32;
            let mut buf = vec![0u8; (w * h * 4) as usize];
            let dc = GetDC(None);
            let rows = GetDIBits(
                dc,
                bmp,
                0,
                h as u32,
                Some(buf.as_mut_ptr().cast()),
                &mut info,
                DIB_RGB_COLORS,
            );
            ReleaseDC(None, dc);
            let _ = DeleteObject(handle);
            if rows != h {
                return None;
            }
            let opaque = buf.as_chunks::<4>().0.iter().all(|b| b[3] == 0);
            for b in buf.as_chunks_mut::<4>().0 {
                b.swap(0, 2);
                if opaque {
                    b[3] = 255;
                }
            }
            Some(ColorImage::from_rgba_premultiplied(
                [w as usize, h as usize],
                &buf,
            ))
        }
    }
}

#[cfg(windows)]
pub mod media {
    use super::*;
    use std::{sync::mpsc::TryRecvError, time::Duration};
    use windows::{
        core::{GUID, HSTRING, PCWSTR},
        Foundation::TimeSpan,
        Media::{
            Core::MediaSource,
            Playback::{MediaPlaybackState, MediaPlayer},
        },
        Storage::StorageFile,
        Win32::{
            Media::MediaFoundation::*,
            System::{
                Com::{
                    CoInitializeEx, CoUninitialize, StructuredStorage::PROPVARIANT,
                    COINIT_MULTITHREADED,
                },
                Variant::VT_I8,
            },
        },
    };
    #[derive(Debug, PartialEq)]
    pub enum Cmd {
        Toggle,
        Seek(f32),
    }

    // Keep the most recent seek in each drag, preserving the order of
    // play/pause clicks relative to the seeks on either side.
    #[derive(Default)]
    struct Commands(Mutex<VecDeque<Cmd>>);

    impl Commands {
        fn push(&self, cmd: Cmd) {
            let mut pending = self.0.lock().unwrap();
            if matches!(cmd, Cmd::Seek(_)) && matches!(pending.back(), Some(Cmd::Seek(_))) {
                pending.pop_back();
            }
            pending.push_back(cmd);
        }
        fn pop(&self) -> Option<Cmd> {
            self.0.lock().unwrap().pop_front()
        }
    }

    #[test]
    fn rapid_seeks_keep_the_last_position_and_each_play_pause_click() {
        let commands = Commands::default();
        for i in 0..=1000 {
            commands.push(Cmd::Seek(i as f32 / 1000.));
        }
        commands.push(Cmd::Toggle);
        for i in (0..=500).rev() {
            commands.push(Cmd::Seek(i as f32 / 1000.));
        }
        commands.push(Cmd::Toggle);
        commands.push(Cmd::Seek(0.42));
        assert_eq!(commands.pop(), Some(Cmd::Seek(1.)));
        assert_eq!(commands.pop(), Some(Cmd::Toggle));
        assert_eq!(commands.pop(), Some(Cmd::Seek(0.)));
        assert_eq!(commands.pop(), Some(Cmd::Toggle));
        assert_eq!(commands.pop(), Some(Cmd::Seek(0.42)));
        assert_eq!(commands.pop(), None);
    }

    pub struct FrameData {
        pub playing: bool,
        pub position: i64,
        pub duration: i64,
        pub failed: bool,
        pub image: Option<ColorImage>,
    }
    pub struct Playback {
        cmd: Arc<Commands>,
        frames: Receiver<FrameData>,
        pub data: FrameData,
        pub picture: Option<TextureHandle>,
    }
    impl Playback {
        pub fn start(ctx: &Context, path: PathBuf, video: bool) -> Self {
            let cmd = Arc::new(Commands::default());
            let rx = Arc::downgrade(&cmd);
            let (tx, frames) = mpsc::sync_channel(1);
            let ctx = ctx.clone();
            std::thread::spawn(move || unsafe {
                if CoInitializeEx(None, COINIT_MULTITHREADED).is_err() {
                    ctx.request_repaint();
                    return;
                }
                if MFStartup(MF_VERSION, MFSTARTUP_FULL).is_ok() {
                    let _ = play(&ctx, &path, video, rx, tx);
                    let _ = MFShutdown();
                }
                CoUninitialize();
                ctx.request_repaint();
            });
            Self {
                cmd,
                frames,
                data: FrameData {
                    playing: false,
                    position: 0,
                    duration: 0,
                    failed: false,
                    image: None,
                },
                picture: None,
            }
        }
        pub fn poll(&mut self, ctx: &Context) {
            match self.frames.try_recv() {
                Ok(mut data) => {
                    if let Some(i) = data.image.take() {
                        if let Some(texture) = &mut self.picture {
                            texture.set(i, TextureOptions::LINEAR)
                        } else {
                            self.picture =
                                Some(ctx.load_texture("video", i, TextureOptions::LINEAR))
                        }
                    }
                    self.data = data;
                }
                Err(TryRecvError::Disconnected) => self.data.failed = true,
                _ => (),
            }
        }
        pub fn send(&self, c: Cmd) {
            self.cmd.push(c);
        }
    }
    struct Guard(MediaPlayer);
    impl Drop for Guard {
        fn drop(&mut self) {
            let _ = self.0.Pause();
            let _ = self.0.Close();
        }
    }
    fn play(
        ctx: &Context,
        path: &Path,
        video: bool,
        rx: std::sync::Weak<Commands>,
        out: SyncSender<FrameData>,
    ) -> windows::core::Result<()> {
        let wide = HSTRING::from(path.as_os_str());
        let file = StorageFile::GetFileFromPathAsync(&wide)?.join()?;
        let source = MediaSource::CreateFromStorageFile(&file)?;
        let guard = Guard(MediaPlayer::new()?);
        let player = &guard.0;
        player.SetSource(&source)?;
        let session = player.PlaybackSession()?;
        let mut stream = if video { Video::open(&wide).ok() } else { None };
        let mut pos = -1;
        let mut idle = 0;
        // Dropping the playback panel releases the only strong owner.
        while let Some(commands) = rx.upgrade() {
            let cmd = commands.pop();
            drop(commands);
            let duration = session.NaturalDuration()?.Duration;
            match cmd {
                None => (),
                Some(Cmd::Toggle) => {
                    if session.PlaybackState()? == MediaPlaybackState::Playing {
                        player.Pause()?
                    } else {
                        if duration > 0 && session.Position()?.Duration >= duration - 100000 {
                            session.SetPosition(TimeSpan { Duration: 0 })?;
                            if let Some(v) = &mut stream {
                                v.seek(0);
                            }
                        }
                        player.Play()?;
                    }
                }
                Some(Cmd::Seek(f)) => {
                    let target = (duration as f64 * f as f64) as i64;
                    session.SetPosition(TimeSpan { Duration: target })?;
                    if let Some(v) = &mut stream {
                        v.seek(target);
                    }
                }
            }
            let playing = session.PlaybackState()? == MediaPlaybackState::Playing;
            let position = session.Position()?.Duration;
            let image = stream.as_mut().and_then(|v| v.frame(position));
            let next = (position / 300_000) * 2 + playing as i64;
            if duration == 0 {
                idle += 1;
                if idle > 150 {
                    break;
                }
            } else {
                idle = 0;
            }
            if cmd.is_some() || next != pos || image.is_some() {
                if out
                    .send(FrameData {
                        playing,
                        position,
                        duration,
                        failed: false,
                        image,
                    })
                    .is_err()
                {
                    break;
                }
                pos = if duration > 0 { next } else { -1 };
                ctx.request_repaint();
            }
            std::thread::sleep(Duration::from_millis(if playing { 20 } else { 65 }));
        }
        Ok(())
    }
    // IMFSample never leaves its MTA worker. Drop stale samples instead of
    // accumulating decoded frames when the UI's render loop slows down.
    struct Video {
        reader: IMFSourceReader,
        last: i64,
        done: bool,
    }
    const STREAM: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
    impl Video {
        fn open(path: &HSTRING) -> windows::core::Result<Self> {
            unsafe {
                let mut attrs = None;
                MFCreateAttributes(&mut attrs, 1)?;
                let attrs = attrs.unwrap();
                attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)?;
                let reader = MFCreateSourceReaderFromURL(PCWSTR(path.as_ptr()), &attrs)?;
                let fmt = MFCreateMediaType()?;
                fmt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
                fmt.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
                reader.SetCurrentMediaType(STREAM, None, &fmt)?;
                Ok(Self {
                    reader,
                    last: -1,
                    done: false,
                })
            }
        }
        fn seek(&mut self, t: i64) {
            unsafe {
                let mut v = PROPVARIANT::default();
                let val = &mut *v.Anonymous.Anonymous;
                val.vt = VT_I8;
                val.Anonymous.hVal = t;
                if self.reader.SetCurrentPosition(&GUID::zeroed(), &v).is_ok() {
                    self.last = -1;
                    self.done = false;
                }
            }
        }
        fn frame(&mut self, t: i64) -> Option<ColorImage> {
            if self.done || t <= self.last {
                return None;
            }
            unsafe {
                for _ in 0..8 {
                    let mut sample = None;
                    let mut flags = 0;
                    if self
                        .reader
                        .ReadSample(
                            STREAM,
                            0,
                            None,
                            Some(&mut flags),
                            Some(&mut self.last),
                            Some(&mut sample),
                        )
                        .is_err()
                        || flags & 3 != 0
                    {
                        self.done = true;
                        return None;
                    }
                    let Some(sample) = sample else { continue };
                    if self.last + 400_000 < t {
                        continue;
                    }
                    let fmt = self.reader.GetCurrentMediaType(STREAM).ok()?;
                    let dim = fmt.GetUINT64(&MF_MT_FRAME_SIZE).ok()?;
                    let (w, h) = ((dim >> 32) as usize, dim as u32 as usize);
                    if w == 0 || h == 0 || w > 4096 || h > 4096 || w * h > 9_000_000 {
                        self.done = true;
                        return None;
                    }
                    let stride = fmt
                        .GetUINT32(&MF_MT_DEFAULT_STRIDE)
                        .unwrap_or((w * 4) as u32) as i32;
                    let pitch = stride.unsigned_abs() as usize;
                    if pitch < 4 * w || pitch > 1 << 18 {
                        return None;
                    }
                    let buf = sample.ConvertToContiguousBuffer().ok()?;
                    let mut src = std::ptr::null_mut();
                    let mut len = 0;
                    buf.Lock(&mut src, None, Some(&mut len)).ok()?;
                    // The decoder owns this allocation only until Unlock. Validate
                    // the full row stride and copy into a capped display buffer.
                    if src.is_null() || (len as usize) < pitch * h {
                        let _ = buf.Unlock();
                        return None;
                    }
                    let pixels = std::slice::from_raw_parts(src, len as usize);
                    let step = (w.max(h) / 1000).max(1);
                    let (a, b) = (w.div_ceil(step), h.div_ceil(step));
                    let mut out = Vec::with_capacity(a * b);
                    for y in (0..h).step_by(step) {
                        let row = (if stride < 0 { h - 1 - y } else { y }) * pitch;
                        for x in (0..w).step_by(step) {
                            let i = row + x * 4;
                            out.push(egui::Color32::from_rgb(
                                pixels[i + 2],
                                pixels[i + 1],
                                pixels[i],
                            ));
                        }
                    }
                    let _ = buf.Unlock();
                    return Some(ColorImage {
                        size: [a, b],
                        pixels: out,
                    });
                }
            }
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // Time requests through the actual cache with isolated, generated files.
    #[test]
    #[ignore = "release timing including local browser startup"]
    fn bench_preview() {
        use std::time::{Duration, Instant};
        fn wait(cache: &mut Cache, ctx: &Context, items: &[Item], page: Option<u32>) -> u128 {
            let start = Instant::now();
            loop {
                cache.poll(ctx);
                let mut done = true;
                for item in items {
                    match cache.get(item, page) {
                        Some(Content::Picture(t, _)) => {
                            if html(&item.path) && page.is_some() {
                                assert_eq!(t.size(), [960, 600]);
                            }
                        }
                        Some(Content::Text(s)) if !html(&item.path) && !s.is_empty() => {}
                        Some(_) => panic!("no image for {}", item.path.display()),
                        None => done = false,
                    }
                }
                if done {
                    return start.elapsed().as_micros();
                }
                assert!(start.elapsed() < Duration::from_secs(30));
                cache.finish_frame(ctx);
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        crate::library::tests::fixture(|dir| {
            let ctx = Context::default();
            let mut cache = Cache::default();
            let html_file = dir.join("example.html");
            std::fs::write(&html_file, "<body style='background:#187450'>Example").unwrap();
            let web = [Item::from_path(&html_file)];
            let cold = wait(&mut cache, &ctx, &web, None);
            let full = wait(&mut cache, &ctx, &web, Some(0));
            let warm = wait(&mut cache, &ctx, &web, Some(0));
            println!("web_card_us={cold} web_open_us={full} web_again_us={warm}");
            let mut pics = Vec::new();
            let img = image::RgbImage::from_fn(1920, 1080, |x, y| {
                image::Rgb([(x / 8) as u8, (y / 5) as u8, (x + y) as u8])
            });
            for i in 0..16 {
                let p = dir.join(format!("photo{i}.jpg"));
                if i == 0 {
                    img.save(&p).unwrap();
                } else {
                    std::fs::copy(dir.join("photo0.jpg"), &p).unwrap();
                }
                pics.push(Item::from_path(&p));
            }
            let cold = wait(&mut cache, &ctx, &pics, None);
            let warm = wait(&mut cache, &ctx, &pics, None);
            let big = wait(&mut cache, &ctx, &pics[0..1], Some(0));
            println!("photos16_us={cold} photos_again_us={warm} photo_open_us={big}");
            cache.poll(&ctx);
            for i in 0..12 {
                let f = dir.join(format!("old{i}.jpg"));
                std::fs::copy(&pics[0].path, &f).unwrap();
                cache.get(&Item::from_path(&f), None);
            }
            cache.finish_frame(&ctx);
            let txt = dir.join("now.txt");
            std::fs::write(&txt, "hello").unwrap();
            let switched = wait(&mut cache, &ctx, &[Item::from_path(&txt)], None);
            println!("switch_us={switched}");
        })
    }

    #[test]
    fn viewport_replacement_drops_queued_work_and_keeps_the_same_running_request() {
        let key = |n| Key {
            path: PathBuf::from(format!("{n}.png")),
            stamp: 1,
            size: 1,
            render: Render::Card,
            directory: false,
            revision: 0,
        };
        let demand = Demand {
            lane: Lane::Image,
            priority: Priority::Visible,
            order: 0,
        };
        let mut dispatch = Dispatch::default();
        dispatch.replace(vec![(key(1), demand), (key(2), demand)]);
        dispatch
            .running
            .insert(dispatch.queues[Lane::Image as usize].pop_front().unwrap());
        dispatch.replace(vec![(key(1), demand), (key(3), demand)]);
        assert!(dispatch.wanted.contains(&key(1)));
        assert!(!dispatch.wanted.contains(&key(2)));
        let mut queued = dispatch.queues[Lane::Image as usize].iter();
        assert!(queued.next() == Some(&key(3)));
        assert!(queued.next().is_none());
        dispatch.replace(vec![]);
        assert!(dispatch.wanted.is_empty());
        assert!(dispatch.running.contains(&key(1)));
    }

    #[test]
    fn web_requests_coalesce_and_first_page_fallback_respects_invalidation() {
        let ctx = Context::default();
        let mut cache = Cache::default();
        let html = Item {
            path: PathBuf::from("document.html"),
            ..Item::default()
        };
        assert!(cache.request(&html, None, Priority::Nearby).is_none());
        assert!(cache.get(&html, Some(0)).is_none());
        assert_eq!(cache.requests.len(), 1);
        let web = cache.key(&html, Render::Web);
        assert!(cache.requests[&web].priority == Priority::QuickLook);
        let file = Item {
            path: PathBuf::from("sample.png"),
            ..Item::default()
        };
        let texture = ctx.load_texture(
            "test",
            ColorImage::new([2, 2], egui::Color32::RED),
            TextureOptions::LINEAR,
        );
        cache.loaded.insert(
            cache.key(&file, Render::Card),
            (0, Content::Picture(texture.clone(), 1)),
        );
        assert_eq!(
            cache.first_page_thumbnail(&file, 0).unwrap().id(),
            texture.id()
        );
        assert!(cache.first_page_thumbnail(&file, 1).is_none());
        cache.invalidate();
        assert!(cache.first_page_thumbnail(&file, 0).is_none());
        assert!(cache.requests.is_empty());
        assert!(cache.key(&html, Render::Web) != web);
    }

    fn synthetic_web_items() -> Vec<Item> {
        (0..32)
            .map(|i| Item {
                path: PathBuf::from(format!("page-{i}.html")),
                ..Item::default()
            })
            .collect()
    }

    #[test]
    fn visible_web_previews_outlive_prefetch_and_remain_stable_above_twenty_four() {
        let ctx = Context::default();
        let (mut cache, tx) = Cache::channel();
        let items = synthetic_web_items();
        let visible = 24;
        for (i, item) in items.iter().enumerate() {
            let priority = if i < visible {
                Priority::Visible
            } else {
                Priority::Nearby
            };
            assert!(cache.request(item, None, priority).is_none());
        }
        cache.finish_frame(&ctx);
        assert_eq!(
            cache.scheduler.0.lock().unwrap().queues[Lane::Web as usize].len(),
            visible
        );
        for item in &items[..visible] {
            tx.send((
                cache.key(item, Render::Web),
                Some(Decoded::Ready(Content::BlankWeb)),
                None,
            ))
            .unwrap();
            cache.poll(&ctx);
        }
        // A nearby result may already be buffered when priorities change.
        let prefetched = cache.key(&items[24], Render::Web);
        tx.send((
            prefetched.clone(),
            Some(Decoded::Ready(Content::BlankWeb)),
            None,
        ))
        .unwrap();
        cache.poll(&ctx);
        assert!(!cache.loaded.contains_key(&prefetched));
        for item in &items {
            cache.get(item, None);
        }
        cache.finish_frame(&ctx);
        assert_eq!(cache.limits[Render::Web.bucket()], 32);
        for item in &items[visible..] {
            tx.send((
                cache.key(item, Render::Web),
                Some(Decoded::Ready(Content::BlankWeb)),
                None,
            ))
            .unwrap();
            cache.poll(&ctx);
        }
        for _ in 0..4 {
            for item in &items {
                assert!(matches!(cache.get(item, None), Some(Content::BlankWeb)));
            }
            cache.finish_frame(&ctx);
            assert!(cache.scheduler.0.lock().unwrap().queues[Lane::Web as usize].is_empty());
        }
        cache.finish_frame(&ctx);
        assert_eq!(cache.loaded.len(), WARM_LIMIT[Render::Web.bucket()]);
    }

    #[test]
    fn full_web_cache_reuses_offscreen_slots_after_scrolling() {
        let ctx = Context::default();
        let (mut cache, tx) = Cache::channel();
        let items = synthetic_web_items();
        for item in &items[..24] {
            cache.get(item, None);
        }
        cache.finish_frame(&ctx);
        for item in &items[..24] {
            tx.send((
                cache.key(item, Render::Web),
                Some(Decoded::Ready(Content::BlankWeb)),
                None,
            ))
            .unwrap();
            cache.poll(&ctx);
        }
        let shown = &items[8..32];
        for item in shown {
            cache.get(item, None);
        }
        cache.finish_frame(&ctx);
        for item in &items[24..] {
            tx.send((
                cache.key(item, Render::Web),
                Some(Decoded::Ready(Content::BlankWeb)),
                None,
            ))
            .unwrap();
            cache.poll(&ctx);
        }
        for item in shown {
            assert!(matches!(cache.get(item, None), Some(Content::BlankWeb)));
        }
        assert_eq!(cache.loaded.len(), 24);
        assert!(!cache
            .loaded
            .contains_key(&cache.key(&items[0], Render::Web)));
    }

    #[test]
    #[ignore = "requires local Chromium"]
    fn html_blank_render_reports_status_without_running_scripts() {
        crate::library::tests::fixture(|dir| {
            let path = dir.join("blank.html");
            std::fs::write(
                &path,
                "<!doctype html><body><script>document.body.textContent='requires JS'</script>",
            )
            .unwrap();
            assert!(matches!(
                webpage(&path, true, &|| false),
                Some(Decoded::Ready(Content::BlankWeb))
            ));
            std::fs::write(&path, "<!doctype html><p>Static text</p>").unwrap();
            assert!(matches!(
                webpage(&path, true, &|| false),
                Some(Decoded::Pixels(..))
            ));
        });
    }

    #[test]
    fn visible_photo_refreshes_while_item_metadata_stays_unchanged() {
        use std::time::{Duration, Instant};
        crate::library::tests::fixture(|dir| {
            let ctx = Context::default();
            let path = dir.join("same-length.bmp");
            let save = |color| {
                image::RgbImage::from_pixel(24, 16, image::Rgb(color))
                    .save(&path)
                    .unwrap()
            };
            save([225, 30, 20]);
            let item = Item::from_path(&path);
            let mut cache = Cache::default();
            cache.use_disk(dir.join("preview-cache-v1"));
            let wait = |cache: &mut Cache, old: Option<egui::TextureId>| {
                let start = Instant::now();
                loop {
                    cache.poll(&ctx);
                    if let Some(Content::Picture(tex, _)) = cache.get(&item, None) {
                        if Some(tex.id()) != old {
                            return tex.id();
                        }
                    }
                    cache.finish_frame(&ctx);
                    assert!(
                        start.elapsed() < Duration::from_secs(10),
                        "preview did not update"
                    );
                    std::thread::sleep(Duration::from_millis(5));
                }
            };
            let before = wait(&mut cache, None);
            save([20, 150, 180]);
            assert_eq!(std::fs::metadata(&path).unwrap().len(), item.size);
            let after = wait(&mut cache, Some(before));
            assert_ne!(before, after);
            // A thumbnail reaches the UI before its disk write completes.
            // Keep the fixture alive until every worker has released the cache.
            let disk = Arc::downgrade(cache.scheduler.0.lock().unwrap().disk.as_ref().unwrap());
            drop(cache);
            let deadline = Instant::now() + Duration::from_secs(10);
            while disk.strong_count() != 0 {
                assert!(
                    Instant::now() < deadline,
                    "preview workers did not shut down"
                );
                std::thread::yield_now();
            }
        });
    }

    #[test]
    #[ignore = "Chrome or Edge renders the cold HTML fixture"]
    fn reused_web_thumbnail_survives_restart_and_refreshes_after_edit() {
        const CHILD_FIXTURE: &str = "TUCK_IN_TEST_REOPEN_PREVIEW";
        if let Some(dir) = std::env::var_os(CHILD_FIXTURE) {
            let dir = PathBuf::from(dir);
            let path = dir.join("restart.html");
            let disk = DiskCache::new(dir.join("preview-cache-v1"));
            let key = Cache::channel().0.key(&Item::from_path(&path), Render::Web);
            let started = std::time::Instant::now();
            let (warm, _, write_to) = load_preview(&key, Some(&disk), &|| false);
            println!(
                "web disk hit in {:.2} ms",
                started.elapsed().as_secs_f64() * 1000.
            );
            assert_eq!(write_to, None, "fresh process must hit the disk cache");
            let Some(Decoded::Pixels(image, _)) = warm else {
                panic!("missing cached web preview");
            };
            assert_eq!(image[(480, 300)].to_array(), [18, 103, 53, 255]);
            return;
        }
        crate::library::tests::fixture(|dir| {
            let path = dir.join("restart.html");
            let write = |color| {
                std::fs::write(
                    &path,
                    format!("<!doctype html><body style='background:#{color}'>hello"),
                )
                .unwrap();
            };
            write("126735");
            let item = Item::from_path(&path);
            let key = Cache::channel().0.key(&item, Render::Web);
            let cache_path = dir.join("preview-cache-v1");
            let disk = DiskCache::new(cache_path.clone());
            let started = std::time::Instant::now();
            let (cold, stamp, write_to) = load_preview(&key, Some(&disk), &|| false);
            println!(
                "web cold render in {:.2} ms",
                started.elapsed().as_secs_f64() * 1000.
            );
            let cold = cold.expect("cold browser screenshot");
            assert!(matches!(&cold, Decoded::Pixels(..)));
            assert_eq!(write_to, Some(Kind::Web));
            disk.store(&path, write_to.unwrap(), stamp.unwrap(), &cold);
            drop(disk);
            let execution = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "preview::tests::reused_web_thumbnail_survives_restart_and_refreshes_after_edit", "--ignored", "--nocapture"])
                .env(CHILD_FIXTURE, dir)
                .output().unwrap();
            assert!(
                execution.status.success(),
                "fresh process: {}{}",
                String::from_utf8_lossy(&execution.stdout),
                String::from_utf8_lossy(&execution.stderr)
            );
            print!("{}", String::from_utf8_lossy(&execution.stdout));
            let restarted = DiskCache::new(cache_path);
            write("640d11");
            let (updated, changed_stamp, write_to) =
                load_preview(&key, Some(&restarted), &|| false);
            assert_ne!(changed_stamp, stamp);
            assert_eq!(write_to, Some(Kind::Web));
            let Some(Decoded::Pixels(image, _)) = updated else {
                panic!("missing updated web preview");
            };
            assert_eq!(image[(480, 300)].to_array(), [100, 13, 17, 255]);
        });
    }

    #[test]
    fn html_extensions() {
        for ext in ["htm", "html"] {
            for mask in 0..1 << ext.len() {
                let suffix: String = ext
                    .chars()
                    .enumerate()
                    .map(|(i, c)| {
                        if mask & (1 << i) != 0 {
                            c.to_ascii_uppercase()
                        } else {
                            c
                        }
                    })
                    .collect();
                assert!(html(Path::new(&format!("网页.{suffix}"))));
                assert!(!html(Path::new(&format!("网页.{suffix}.exe"))));
            }
        }
    }
    #[test]
    #[ignore = "requires a local Chromium browser"]
    fn html_css_thumbnail_blocks_scripts() {
        crate::library::tests::fixture(|root| {
            let p = root.join("预览.html");
            std::fs::write(&p,r#"<style>body {background:#187450}</style><body><script>document.body.style.background='red';document.write('<style>body{background:red}</style>')</script>"#).unwrap();
            let Decoded::Pixels(img, _) = webpage(&p, false, &|| false).expect("HTML screenshot")
            else {
                panic!("No thumbnail")
            };
            assert_eq!(img.size, [320, 200]);
            assert_eq!(img[(160, 100)].to_array(), [24, 116, 80, 255]);
        });
    }
    #[test]
    fn unicode_and_quoting() {
        assert_eq!(plain(&[0xff, 0xfe, 0x2d, 0x4e]), "中");
        assert_eq!(
            csv_rows("a,\"b,c\",\"d\"\"e\"", ',', 6, false)[0],
            ["a", "b,c", "d\"e"]
        );
        assert_eq!(
            xml_text("<w:p><w:t>甲 &amp; 乙</w:t><w:br/><w:t>二</w:t></w:p>", 120),
            "甲 & 乙\n二\n"
        );
    }
    #[test]
    fn image_thumbnail_extensions_follow_the_library() {
        let mut key = Key {
            path: PathBuf::new(),
            stamp: 1,
            size: 1,
            render: Render::Card,
            directory: false,
            revision: 0,
        };
        for ext in crate::library::IMAGES.split_ascii_whitespace() {
            key.path = format!("sample.{}", ext.to_uppercase()).into();
            assert_eq!(thumbnail_kind(&key), Some(Kind::Photo));
        }
        key.directory = true;
        assert_eq!(thumbnail_kind(&key), None);
        key.directory = false;
        key.path = "sample.jp".into();
        assert_eq!(thumbnail_kind(&key), None);
    }

    #[test]
    fn csv_and_tsv_keep_multiline_fields_and_count_records() {
        let text = "first,\"甲\r\n乙,\"\"quoted\"\"\n丙\",last\r\nnext,,end\r\nomit,3,4";
        let rows = csv_rows(text, ',', 2, false);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0], ["first", "甲\r\n乙,\"quoted\"\n丙", "last"]);
        assert_eq!(rows[1], ["next", "", "end"]);
        let rows = csv_rows("a\t\"b\nc\"\t\r\n", '\t', 6, false);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0], ["a", "b\nc", ""]);
    }

    #[test]
    fn csv_limits_do_not_shift_omitted_fields_or_invent_partial_records() {
        let text = format!(
            "{}\"extra\nline\",over\nnext,end\n\"cut\n",
            "x,".repeat(MAX_COLUMNS)
        );
        let rows = csv_rows(&text, ',', 6, true);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].len(), MAX_COLUMNS);
        assert_eq!(rows[1], ["next", "end"]);
        assert_eq!(rows[2], ["…"]);
    }

    #[test]
    fn spreadsheet_skips_out_of_range_columns_without_shifting_them_left() {
        let rows = xml_rows(
            r#"<row><c r="A1"><v>a</v></c><c r="BM1"><v>hidden</v></c><c><v>later</v></c></row>
            <row><c r="BL2"><v>last</v></c><c r="XFD2"><v>far</v></c></row>
            <row><c/><c><v>second</v></c></row>"#,
            &[],
            false,
            6,
        );
        assert_eq!(rows[0], ["a"]);
        assert_eq!(rows[1].len(), MAX_COLUMNS);
        assert_eq!(rows[1][63], "last");
        assert_eq!(rows[2], ["", "second"]);
    }

    #[test]
    fn spreadsheet_never_displays_unloaded_shared_string_ids_as_data() {
        let table = xml_rows(
            "<si/><si><t>loaded</t></si><si><t>omitted</t></si>",
            &[],
            true,
            2,
        )
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
        let rows = xml_rows(
            r#"<row><c t="s"><v>1</v></c><c t="s"><v>2</v></c><c><v>2</v></c></row>"#,
            &table,
            false,
            6,
        );
        assert_eq!(rows[0], ["loaded", "（文本不可用）", "2"]);
    }

    #[test]
    fn spreadsheet_gaps() {
        let rows = xml_rows(
            r#"<row><c r="A1" t="s"><v>0</v></c><c r="C1"><v>5</v></c></row>"#,
            &["标题".to_owned()],
            false,
            12,
        );
        assert_eq!(rows[0], ["标题", "", "5"]);
    }
    #[test]
    fn local_package_content() {
        use std::io::Write;
        let p = std::env::temp_dir().join(format!(
            "tuck-in-preview-{}-{}.zip",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let file = File::create_new(&p).unwrap();
        let mut z = zip::ZipWriter::new(file);
        for (name, value) in [
            ("word/document.xml", "<w:p><w:t>自带文字</w:t></w:p>"),
            ("ppt/slides/slide1.xml", "<a:p><a:t>第一页</a:t></a:p>"),
            ("xl/sharedStrings.xml", "<si><t>表格</t></si>"),
            (
                "xl/worksheets/sheet1.xml",
                r#"<row><c t="s"><v>0</v></c><c><v>3</v></c></row>"#,
            ),
        ] {
            z.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            z.write_all(value.as_bytes()).unwrap();
        }
        drop(z.finish().unwrap());
        let doc = office(&p, "docx", true);
        let ppt = office(&p, "pptx", false);
        let sheet = office(&p, "xlsx", true);
        let listing = office(&p, "zip", true);
        std::fs::remove_file(p).unwrap();
        assert!(matches!(doc,Some(Content::Text(s)) if s.contains("自带文字")));
        assert!(matches!(ppt,Some(Content::Text(s)) if s.contains("第一页")));
        assert!(matches!(sheet,Some(Content::Sheet(v)) if v[0]==["表格","3"]));
        assert!(matches!(listing,Some(Content::Text(s)) if s.lines().count()==4));
    }
}
