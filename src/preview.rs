//! Bounded, asynchronous thumbnails and Quick Look. A busy thumbnail queue must
//! never delay opening a full-size preview.
#[path = "preview_blank.rs"]
mod blank;
#[path = "preview_disk.rs"]
mod disk;
use disk::{DiskCache, Kind, Stamp};

use crate::library::Item;
use crate::scene::{ColorImage, Context, TextureHandle, TextureOptions};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs::File,
    io::{BufReader, Cursor, Read},
    path::{Path, PathBuf},
    sync::{
        mpsc::{self, Receiver, SyncSender},
        Arc, Condvar, Mutex,
    },
    time::{Duration, Instant},
};

pub enum Content {
    Picture(TextureHandle, u32),
    Text(String),
    Directory {
        text: String,
        truncated: bool,
        partial: bool,
    },
    Sheet(Vec<Vec<String>>),
    BlankWeb,
    Retrying,
    Unavailable,
    Other,
}
enum Decoded {
    Pixels(ColorImage, u32),
    Ready(Content),
    WebMiss,
    Retry,
}
const WEB_LIMIT: u64 = 4 << 20;
#[derive(Clone, Copy, Hash, Eq, PartialEq)]
enum Render {
    Card,
    Full(u32),
    Web,
    WebZoom,
}

// These are warm cache sizes. Every visible card is eligible, while the
// per-lane queue bounds pending work and dense grids get smaller textures.
const WARM_LIMIT: [usize; 3] = [24, 160, 3];

impl Render {
    fn bucket(self) -> usize {
        match self {
            Self::Web => 0,
            Self::Card => 1,
            Self::Full(_) | Self::WebZoom => 2,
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
    visible: [usize; 3],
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

// Text, Office and PDF previews share the precise source monitor but
// never participate in disk caching.
fn track_version(key: &Key) -> bool {
    if key.directory {
        return false;
    }
    let suffix = ext(&key.path);
    is_text(&suffix)
        || matches!(
            suffix.as_str(),
            "pdf" | "docx" | "xlsx" | "pptx" | "doc" | "xls" | "ppt" | "zip"
        )
        || thumbnail_kind(key).is_some()
}

fn load_preview(
    key: &Key,
    disk: Option<&DiskCache>,
    lane: Lane,
    cancelled: &impl Fn() -> bool,
) -> (Option<Decoded>, Option<Stamp>, Option<Kind>) {
    let kind = thumbnail_kind(key);
    let tracked = track_version(key);
    let stamp = tracked.then(|| Stamp::read(&key.path)).flatten();
    let stored_kind = match (key.render, kind) {
        (Render::Card, Some(Kind::Photo)) => Some(Kind::Photo),
        (Render::Web | Render::WebZoom, Some(Kind::Web)) => Some(Kind::Web),
        _ => None,
    };
    let cached = match (disk, stamp, stored_kind) {
        (Some(disk), Some(stamp), Some(kind)) => disk.load(&key.path, kind, stamp),
        _ => None,
    };
    let persist = cached.is_none().then_some(stored_kind).flatten();
    let data = cached.or_else(|| {
        let size = stamp.map_or(key.size, Stamp::size);
        if matches!(key.render, Render::Web | Render::WebZoom) {
            if size > WEB_LIMIT {
                None
            } else if matches!(lane, Lane::Web) {
                webpage(&key.path, true, cancelled).or(Some(Decoded::Retry))
            } else {
                Some(Decoded::WebMiss)
            }
        } else {
            decode(key, size)
        }
    });
    if tracked && Stamp::read(&key.path) != stamp || cancelled() {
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
    web_misses: HashSet<Key>,
    // Keep small failure records separate from evictable image textures.
    paused_web: HashSet<Key>,
    retry: HashMap<Key, (Instant, Duration)>,
    keep: HashSet<Key>,
    stamps: HashMap<Key, Option<Stamp>>,
    monitor: Option<SourceMonitor>,
    limits: [usize; 3],
    revision: u64,
    clock: u64,
}

// Bound the pixels uploaded per card instead of capping the number of
// visible cards. Work on the decoder thread after reserving the original
// image for disk/Quick Look. Never shrink full-size previews or small icons.
fn fit_grid(image: &mut ColorImage, render: Render, count: usize) {
    let pixels = match render {
        Render::Web => 960 * 600 * WARM_LIMIT[0],
        Render::Card => 320 * 320 * WARM_LIMIT[1],
        _ => return,
    };
    let allowance = pixels / count.max(1);
    if image.pixels.len() <= allowance {
        return;
    }
    let [w, h] = image.size;
    let scale = (allowance as f64 / image.pixels.len() as f64).sqrt();
    let width = ((w as f64 * scale) as u32).max(1);
    let height = ((h as f64 * scale) as u32).max(1);
    let rgba =
        image::ImageBuffer::<image::Rgba<u8>, _>::from_raw(w as u32, h as u32, image.as_raw())
            .unwrap();
    let small = image::imageops::thumbnail(&rgba, width, height);
    *image = ColorImage::from_rgba_premultiplied([width as usize, height as usize], small.as_raw());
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
            let (mut data, stamp, persist) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    load_preview(&key, disk.as_deref(), lane, &cancelled)
                }))
                .unwrap_or((Some(Decoded::Ready(Content::Other)), None, None));
            let pending_write = match (disk, stamp, persist, &data) {
                (Some(disk), Some(stamp), Some(kind), Some(Decoded::Pixels(image, n))) => {
                    Some((disk, stamp, kind, Decoded::Pixels(image.clone(), *n)))
                }
                _ => None,
            };
            if let Some(Decoded::Pixels(ref mut image, _)) = data {
                let count = mutex.lock().unwrap().visible[key.render.bucket()];
                fit_grid(image, key.render, count);
            }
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
            web_misses: HashSet::new(),
            paused_web: HashSet::new(),
            retry: HashMap::new(),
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
        self.web_misses.clear();
        self.paused_web.clear();
        self.retry.clear();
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
        self.limits = [
            visible[0].max(WARM_LIMIT[0]),
            visible[1].max(WARM_LIMIT[1]),
            WARM_LIMIT[2],
        ];

        self.keep.clear();
        let mut current = HashSet::new();
        let mut admitted = [0; 3];
        let now = Instant::now();
        requests.retain_mut(|(key, demand)| {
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
            // Keep the fallback visible until the replacement is ready.
            if self.paused_web.contains(key) {
                return false;
            }
            if self.loaded.contains_key(key) {
                let Some(&(deadline, _)) = self.retry.get(key) else {
                    return false;
                };
                if demand.priority == Priority::Nearby {
                    return false;
                }
                if deadline > now {
                    ctx.request_repaint_after(deadline - now);
                    return false;
                }
            }
            // A disk hit must not wait behind an unrelated browser startup.
            if matches!(demand.lane, Lane::Web)
                && self.monitor.is_some()
                && !self.web_misses.contains(key)
            {
                demand.lane = if demand.priority == Priority::QuickLook {
                    Lane::QuickLook
                } else {
                    Lane::Image
                };
            }
            true
        });
        self.web_misses.retain(|key| self.keep.contains(key));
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
        state.visible = visible;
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
            if !self.paused_web.contains(&key) {
                self.stamps.remove(&key);
            }
            self.retry.remove(&key);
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
                        // A single check invalidates all old pages, even those
                        // currently hidden. Do not discard a freshly decoded page.
                        self.stamps.retain(|candidate, version| {
                            if candidate.path == key.path && *version == old {
                                self.loaded.remove(candidate);
                                self.retry.remove(candidate);
                                self.paused_web.remove(candidate);
                                return false;
                            }
                            true
                        });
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
            let web = matches!(key.render, Render::Web | Render::WebZoom);
            let retry = matches!(
                data,
                Decoded::Retry
                    | Decoded::Ready(
                        Content::Unavailable | Content::Directory { partial: true, .. }
                    )
            );
            let content = match data {
                Decoded::WebMiss => {
                    self.web_misses.insert(key);
                    ctx.request_repaint();
                    continue;
                }
                Decoded::Retry if web => Content::Other,
                Decoded::Retry => Content::Retrying,
                Decoded::Pixels(p, n) => Content::Picture(
                    ctx.load_texture("file-preview", p, TextureOptions::LINEAR),
                    n,
                ),
                Decoded::Ready(c) => c,
            };
            self.web_misses.remove(&key);
            let previous = self.retry.remove(&key).filter(|(_, delay)| {
                !delay.is_zero() && self.stamps.get(&key).is_none_or(|old| *old == stamp)
            });
            if retry && web && previous.is_some() {
                // One initial job and one delayed retry per source version.
                // A script-only page can hide the marker in every capture.
                if self.paused_web.len() >= 512 {
                    if let Some(old) = self
                        .paused_web
                        .iter()
                        .find(|k| !self.keep.contains(*k))
                        .cloned()
                    {
                        self.paused_web.remove(&old);
                        self.loaded.remove(&old);
                        self.stamps.remove(&old);
                    }
                }
                self.paused_web.insert(key.clone());
            } else if retry {
                let delay = previous
                    .map_or(Duration::from_secs(3), |(_, delay)| delay * 4)
                    .min(Duration::from_secs(60));
                self.retry
                    .insert(key.clone(), (Instant::now() + delay, delay));
            }
            if !self.loaded.contains_key(&key) {
                let bucket = key.render.bucket();
                self.trim(bucket, self.limits[bucket] - 1);
            }
            self.clock += 1;
            if self.monitor.is_some() && track_version(&key) {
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
            // In dense grids keep the card visible while fetching its full
            // resolution screenshot, normally from the existing disk entry.
            if page.is_some()
                && matches!(self.loaded.get(&key),
                Some((_, Content::Picture(t, _))) if t.size() != [960, 600])
            {
                let zoom = self.key(item, Render::WebZoom);
                self.ensure(zoom.clone(), Lane::Web, priority);
                self.ensure(key.clone(), Lane::Web, priority);
                return match self.loaded.get(&zoom) {
                    Some((_, picture @ Content::Picture(..))) => Some(picture),
                    _ => self.loaded.get(&key).map(|(_, card)| card),
                };
            }
            // A failed render falls back to text, using the limit for the view.
            if !self.paused_web.contains(&key)
                && !matches!(self.loaded.get(&key), Some((_, Content::Other)))
            {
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

    pub(super) fn web_paused(&self, item: &Item) -> bool {
        !self.paused_web.is_empty()
            && !item.is_dir
            && html(&item.path)
            && [Render::Web, Render::WebZoom]
                .into_iter()
                .any(|render| self.paused_web.contains(&self.key(item, render)))
    }

    pub(super) fn retry_now(&mut self, item: &Item, page: u32) {
        for render in [
            Render::Web,
            Render::WebZoom,
            Render::Card,
            Render::Full(page),
        ] {
            let key = self.key(item, render);
            let immediate = (Instant::now(), Duration::ZERO);
            if self.paused_web.remove(&key) {
                // Keep the text fallback during an explicit retry, including
                // after the original web texture slot was evicted.
                self.loaded
                    .entry(key.clone())
                    .or_insert((self.clock, Content::Other));
                self.retry.insert(key, immediate);
            } else if let Some(deadline) = self.retry.get_mut(&key) {
                *deadline = immediate;
            }
        }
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MediaKind {
    Video,
    Audio,
}

pub(crate) fn media_kind(suffix: &str) -> Option<MediaKind> {
    use crate::library::{AUDIO, VIDEOS};
    [(VIDEOS, MediaKind::Video), (AUDIO, MediaKind::Audio)]
        .into_iter()
        .find_map(|(list, kind)| {
            list.split_ascii_whitespace()
                .any(|ext| ext.eq_ignore_ascii_case(suffix))
                .then_some(kind)
        })
}

#[cfg(windows)]
fn shell_thumbnail(suffix: &str) -> bool {
    matches!(
        suffix,
        "jpg" | "jpeg" | "png" | "heic" | "avif" | "doc" | "xls" | "ppt" | "svg"
    ) || media_kind(suffix) == Some(MediaKind::Video)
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
    if cancelled() {
        return None;
    }
    let exe = browser()?;
    let mut buf = Vec::new();
    File::open(path)
        .ok()?
        .take(WEB_LIMIT + 1)
        .read_to_end(&mut buf)
        .ok()?;
    if buf.len() as u64 > WEB_LIMIT {
        return None;
    }
    // A single pixel inside the sandbox distinguishes an empty document from
    // Chromium's initial white compositor surface. Only modify the temporary copy.
    let mut source = plain(&buf);
    source.push_str(r#"<tuck-paint aria-hidden="true" style="all:initial!important;display:block!important;position:fixed!important;left:0!important;top:0!important;width:1px!important;height:1px!important;background:#0f97ad!important;z-index:2147483647!important"></tuck-paint>"#);
    let source = source.replace('&', "&amp;").replace('"', "&quot;");
    let wrapper = format!(
        r#"<!doctype html><meta charset=utf-8><meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; img-src data:; font-src data:; frame-src 'self' about:; base-uri 'none'; form-action 'none'"><style>iframe{{border:none;position:fixed;inset:0;width:100%;height:100%;background:white}}</style><iframe sandbox="" srcdoc="{source}"></iframe>"#
    );
    let start = Instant::now();
    let mut attempts = 0;
    confirm_web_capture(cancelled, |retry| {
        // Unpainted frames do not count towards blank confirmation. All shots
        // share the same time budget, including the fresh profiles.
        while attempts < 5 && !cancelled() {
            attempts += 1;
            let mut frame = capture_web(&exe, &wrapper, start, retry || attempts > 1, cancelled)?;
            if painted_frame(&mut frame) {
                return Some(raster_pixels(frame, big, 1));
            }
        }
        None
    })
}

fn painted_frame(frame: &mut image::DynamicImage) -> bool {
    use image::{GenericImage, GenericImageView};
    if frame.width() < 2 || frame.height() == 0 {
        return false;
    }
    if frame.get_pixel(0, 0).0 == [15, 151, 173, 255] {
        // Remove the marker before scaling, blank detection, and disk caching.
        frame.put_pixel(0, 0, frame.get_pixel(1, 0));
        true
    } else {
        // CSS or malformed markup can hide the marker. Visible content is
        // sufficient proof of paint, but a plain white surface never is.
        frame.as_bytes().iter().any(|&byte| byte != 255)
    }
}

// A blank first frame can precede the sandboxed iframe's first paint.
// Recheck once in a fresh browser profile. A failed or cancelled retry
// is not evidence that the underlying document is empty.
fn confirm_web_capture(
    cancelled: &impl Fn() -> bool,
    mut capture: impl FnMut(bool) -> Option<Decoded>,
) -> Option<Decoded> {
    let mut blank_frames = 0;
    for retry in [false, true] {
        if cancelled() {
            return None;
        }
        match capture(retry) {
            Some(Decoded::Pixels(p, _)) if blank::is_blank_web(&p) => blank_frames += 1,
            Some(image) => return Some(image),
            None => {}
        }
    }
    (blank_frames == 2 && !cancelled()).then_some(Decoded::Ready(Content::BlankWeb))
}

fn capture_web(
    exe: &Path,
    wrapper: &str,
    start: Instant,
    retry: bool,
    cancelled: &impl Fn() -> bool,
) -> Option<image::DynamicImage> {
    use std::{
        fs,
        os::windows::process::CommandExt,
        process::{Command, Stdio},
        time::{Duration, SystemTime},
    };
    let deadline = Duration::from_secs(if retry { 10 } else { 5 });
    if start.elapsed() >= deadline {
        return None;
    }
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
                "--force-device-scale-factor=1",
                "--force-color-profile=srgb",
                "--disable-features=PaintHolding",
                "--run-all-compositor-stages-before-draw",
                if retry {
                    "--virtual-time-budget=1500"
                } else {
                    "--virtual-time-budget=350"
                },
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
        loop {
            if let Ok(Some(status)) = child.try_wait() {
                if !status.success() {
                    #[cfg(test)]
                    eprintln!("HTML browser exited {status}, retry={retry}");
                    return None;
                }
                break;
            }
            if cancelled() || start.elapsed() >= deadline {
                #[cfg(test)]
                eprintln!(
                    "HTML browser stopped at {:?}, retry={retry}, cancelled={}",
                    start.elapsed(),
                    cancelled()
                );
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            std::thread::sleep(Duration::from_millis(40));
        }
        #[cfg(test)]
        eprintln!(
            "HTML capture at {:?}, retry={retry}, bytes={:?}",
            start.elapsed(),
            fs::metadata(&out).map(|f| f.len())
        );
        read_raster(BufReader::new(File::open(out).ok()?), true).ok()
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

// Truncated streams and invalid data cannot improve without a source change.
// Access and sharing errors, however, can resolve with the exact same stamp.
fn read_failure(e: std::io::Error) -> Option<Decoded> {
    use std::io::ErrorKind::*;
    match e.kind() {
        PermissionDenied | NotFound => Some(Decoded::Ready(Content::Unavailable)),
        InvalidInput | InvalidData | UnexpectedEof | Unsupported | IsADirectory | NotADirectory => {
            None
        }
        _ => Some(Decoded::Retry),
    }
}

// A native renderer or package reader can fail without an I/O error code.
// Only retry if the source itself is inaccessible, never for a missing codec.
fn probe_failure(path: &Path) -> Option<Decoded> {
    File::open(path)
        .and_then(|mut file| file.read(&mut [0]))
        .err()
        .and_then(read_failure)
}

fn directory_preview(
    entries: impl Iterator<Item = std::io::Result<String>>,
    limit: usize,
) -> Content {
    let mut names = Vec::new();
    let mut partial = false;
    let mut truncated = false;
    for (index, entry) in entries.take(limit + 1).enumerate() {
        if index == limit {
            truncated = true;
            partial |= entry.is_err();
            break;
        }
        match entry {
            Ok(name) => names.push(name),
            Err(_) => partial = true,
        }
    }
    if names.is_empty() && partial {
        return Content::Unavailable;
    }
    names.sort();
    Content::Directory {
        text: names.join("\n"),
        partial,
        truncated,
    }
}

fn decode(key: &Key, size: u64) -> Option<Decoded> {
    let path = &key.path;
    let big = matches!(key.render, Render::Full(_));
    if key.directory {
        return Some(Decoded::Ready(match std::fs::read_dir(path) {
            Ok(entries) => directory_preview(
                entries.map(|entry| entry.map(|f| f.file_name().to_string_lossy().into_owned())),
                if big { 500 } else { 4 },
            ),
            Err(_) => Content::Unavailable,
        }));
    }
    let suffix = ext(path);
    let content = match suffix.as_str() {
        "png" | "jpg" | "jpeg" | "bmp" | "webp" | "gif" | "tif" | "tiff" | "ico"
            if size <= 64 * 1024 * 1024 =>
        {
            return match File::open(path) {
                Ok(file) => raster(BufReader::new(file), big, 1),
                Err(e) => read_failure(e),
            };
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
            .or_else(|| probe_failure(path));
        }
        "docx" | "xlsx" | "pptx" | "zip" if size <= 48 * 1024 * 1024 => {
            return office(path, &suffix, big)
                .map(Decoded::Ready)
                .or_else(|| probe_failure(path));
        }
        _ if is_text(&suffix) => {
            let mut buf = Vec::new();
            let cap = if big { 256 * 1024 } else { 2048 };
            if let Err(e) = File::open(path).and_then(|f| f.take(cap).read_to_end(&mut buf)) {
                return read_failure(e);
            }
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
        _ if shell_thumbnail(&suffix) || app(path) => {
            return native::shell(path, app(path), big)
                .map(|p| Decoded::Pixels(p, 1))
                .or_else(|| {
                    if matches!(
                        suffix.as_str(),
                        "heic" | "avif" | "svg" | "doc" | "xls" | "ppt"
                    ) {
                        probe_failure(path)
                    } else {
                        None
                    }
                });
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
    match read_raster(stream, big) {
        Ok(image) => Some(raster_pixels(image, big, pages)),
        Err(image::ImageError::IoError(e)) => read_failure(e),
        Err(_) => None, // Invalid, unsupported or beyond the pixel budget.
    }
}

fn read_raster<R: std::io::BufRead + std::io::Seek>(
    stream: R,
    big: bool,
) -> image::ImageResult<image::DynamicImage> {
    use image::{metadata::Orientation, ImageDecoder};

    let mut reader = image::ImageReader::new(stream).with_guessed_format()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(12288);
    limits.max_image_height = Some(12288);
    limits.max_alloc = Some(128 << 20);
    reader.limits(limits.clone());
    let mut decoder = reader.into_decoder()?;
    // Match ImageReader::decode's output allocation check when using the decoder directly.
    limits.reserve(decoder.total_bytes())?;
    decoder.set_limits(limits)?;
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let mut img = image::DynamicImage::from_decoder(decoder)?;
    if orientation != Orientation::NoTransforms {
        // Quarter turns allocate a second buffer. Rotate only at preview size.
        img = fit_raster(img, big);
        img.apply_orientation(orientation);
    }
    Ok(img)
}

fn fit_raster(img: image::DynamicImage, big: bool) -> image::DynamicImage {
    let edge = if big { 1800 } else { 320 };
    if img.width().max(img.height()) > edge {
        img.thumbnail(edge, edge)
    } else {
        img
    }
}

fn raster_pixels(img: image::DynamicImage, big: bool, pages: u32) -> Decoded {
    let buf = fit_raster(img, big).into_rgba8();
    Decoded::Pixels(
        ColorImage::from_rgba_unmultiplied(
            [buf.width() as usize, buf.height() as usize],
            buf.as_raw(),
        ),
        pages,
    )
}

#[path = "preview_office.rs"]
mod package;
use package::office;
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
            Event::Start(ref t) | Event::Empty(ref t)
                if !names && t.local_name().as_ref() == b"row" =>
            {
                // The sheet omits blank rows. Never allocate up to an untrusted row number.
                let index = t
                    .attributes()
                    .flatten()
                    .find(|a| a.key.as_ref() == b"r")
                    .and_then(|a| std::str::from_utf8(&a.value).ok()?.parse::<usize>().ok())
                    .and_then(|n| n.checked_sub(1))
                    .unwrap_or(rows.len())
                    .min(max_rows);
                if index > rows.len() {
                    rows.resize_with(index, Vec::new);
                }
                if matches!(e, Event::Empty(_)) && rows.len() < max_rows {
                    rows.push(Vec::new());
                }
                column = 0;
                read = false;
            }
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
            // Phonetic guides have their own <t> runs, separate from the cell's value.
            Event::Start(t) if t.local_name().as_ref() == b"rPh" => {
                if reader.read_to_end(t.name()).is_err() {
                    break;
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

pub(super) fn preview_page(requested: u32, count: u32) -> u32 {
    requested.min(count.saturating_sub(1))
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
        let page = doc.GetPage(preview_page(n, count)).ok()?;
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
            Some(ColorImage::from_device_rgba([w as usize, h as usize], &buf))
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

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum VideoIssue {
        TooLarge,
        Decode,
    }

    impl VideoIssue {
        pub fn notice(self) -> &'static str {
            match self {
                Self::TooLarge => "视频尺寸超出预览上限 · 仅音频模式",
                Self::Decode => "无法解码画面 · 仅音频模式",
            }
        }
    }

    impl From<windows::core::Error> for VideoIssue {
        fn from(_: windows::core::Error) -> Self {
            Self::Decode
        }
    }

    fn frame_size(w: usize, h: usize) -> Result<(), VideoIssue> {
        if w == 0 || h == 0 {
            Err(VideoIssue::Decode)
        } else if w > 4096 || h > 4096 || w * h > 9_000_000 {
            Err(VideoIssue::TooLarge)
        } else {
            Ok(())
        }
    }

    #[derive(Default)]
    pub struct FrameData {
        pub playing: bool,
        pub position: i64,
        pub duration: i64,
        pub failed: bool,
        pub video_issue: Option<VideoIssue>,
        reset_picture: bool,
        pub image: Option<ColorImage>,
    }
    #[derive(Clone, Copy)]
    pub(crate) enum VideoView {
        Card,
        QuickLook,
    }

    impl VideoView {
        fn convert(
            self,
            pixels: &[u8],
            w: usize,
            h: usize,
            pitch: usize,
            bottom_up: bool,
        ) -> ColorImage {
            let step = self.step(w, h);
            let (a, b) = (w.div_ceil(step), h.div_ceil(step));
            let mut out = Vec::with_capacity(a * b);
            for y in (0..h).step_by(step) {
                let row = (if bottom_up { h - 1 - y } else { y }) * pitch;
                for x in (0..w).step_by(step) {
                    let i = row + x * 4;
                    out.push(crate::scene::Color32::from_rgb(
                        pixels[i + 2],
                        pixels[i + 1],
                        pixels[i],
                    ));
                }
            }
            ColorImage {
                size: [a, b],
                pixels: out,
            }
        }

        fn step(self, w: usize, h: usize) -> usize {
            let edge = w.max(h);
            match self {
                // Round up for small surfaces. Keep the original full-preview
                // sampling policy so 1080p Quick Look still displays every pixel.
                Self::Card => edge.div_ceil(1000).max(1),
                Self::QuickLook => (edge / 1000).max(1),
            }
        }
    }

    #[test]
    fn card_sampling_caps_both_orientations_and_keeps_full_preview_detail() {
        for edge in 1_usize..=4096 {
            for (w, h) in [(edge, 1), (1, edge), (edge, edge)] {
                let step = VideoView::Card.step(w, h);
                assert!(w.div_ceil(step) <= 1000 && h.div_ceil(step) <= 1000);
                assert_eq!(step == 1, edge <= 1000);
                assert_eq!(VideoView::QuickLook.step(w, h), (edge / 1000).max(1));
            }
        }
        assert_eq!(VideoView::Card.step(1920, 1080), 2);
        assert_eq!(VideoView::QuickLook.step(1920, 1080), 1);
    }

    #[test]
    fn sampled_video_handles_padded_bottom_up_frames_with_odd_edges() {
        let (w, h, pitch) = (1001, 3, 4016);
        let mut source = vec![0; pitch * h];
        source[..4].copy_from_slice(&[11, 22, 33, 0]);
        let last = (h - 1) * pitch + (w - 1) * 4;
        source[last..last + 4].copy_from_slice(&[44, 55, 66, 0]);
        let frame = VideoView::Card.convert(&source, w, h, pitch, true);
        assert_eq!(frame.size, [501, 2]);
        assert_eq!(frame[(0, 1)].to_array(), [33, 22, 11, 255]);
        assert_eq!(frame[(500, 0)].to_array(), [66, 55, 44, 255]);
    }

    #[test]
    #[ignore = "synthetic 1080p RGB32 frame conversion benchmark"]
    fn bench_video_frame() {
        use std::hint::black_box;
        let (w, h) = (1920, 1080);
        let bytes: Vec<_> = (0..w * h * 4).map(|i| i as u8).collect();
        let mut full = Vec::new();
        let mut card = Vec::new();
        for i in 0..32 {
            for view in [VideoView::QuickLook, VideoView::Card] {
                let start = std::time::Instant::now();
                let frame = black_box(view.convert(black_box(&bytes), w, h, w * 4, false));
                let time = start.elapsed().as_nanos();
                let (size, values) = match view {
                    VideoView::Card => ([960, 540], &mut card),
                    VideoView::QuickLook => ([1920, 1080], &mut full),
                };
                assert_eq!(frame.size, size);
                if i > 0 {
                    values.push(time);
                }
            }
        }
        full.sort_unstable();
        card.sort_unstable();
        println!("video 1080p: full_ns={} card_ns={}", full[15], card[15]);
    }

    pub struct Playback {
        cmd: Arc<Commands>,
        frames: Receiver<FrameData>,
        pub data: FrameData,
        pub picture: Option<TextureHandle>,
    }
    impl Playback {
        pub fn start(ctx: &Context, path: PathBuf, kind: MediaKind, view: VideoView) -> Self {
            let video = kind == MediaKind::Video;
            let cmd = Arc::new(Commands::default());
            let rx = Arc::downgrade(&cmd);
            let (tx, frames) = mpsc::sync_channel(1);
            let ctx = ctx.clone();
            std::thread::spawn(move || unsafe {
                if CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() {
                    if MFStartup(MF_VERSION, MFSTARTUP_FULL).is_ok() {
                        let _ = play(&ctx, &path, video, view, rx, &tx);
                        let _ = MFShutdown();
                    }
                    CoUninitialize();
                }
                // The UI must already see the disconnect when the final repaint runs.
                drop(tx);
                ctx.request_repaint();
            });
            Self {
                cmd,
                frames,
                data: FrameData::default(),
                picture: None,
            }
        }
        pub fn poll(&mut self, ctx: &Context) {
            if self.data.failed {
                return;
            }
            // One buffered frame can precede a disconnect. Check behind it
            // without letting a fast producer monopolize the UI.
            for _ in 0..2 {
                let mut data = match self.frames.try_recv() {
                    Ok(data) => data,
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        self.cmd.0.lock().unwrap().clear();
                        self.picture = None;
                        self.data = FrameData {
                            failed: true,
                            ..FrameData::default()
                        };
                        break;
                    }
                };
                if data.video_issue.is_some() || data.reset_picture && data.image.is_none() {
                    self.picture = None;
                } else if let Some(i) = data.image.take() {
                    if let Some(texture) = &mut self.picture {
                        texture.set(i, TextureOptions::LINEAR)
                    } else {
                        self.picture = Some(ctx.load_texture("video", i, TextureOptions::LINEAR))
                    }
                }
                self.data = data;
            }
        }
        pub fn toggle(&mut self, restart: impl FnOnce() -> Self) {
            if self.data.failed {
                *self = restart();
            }
            self.send(Cmd::Toggle);
        }
        pub fn send(&self, c: Cmd) {
            if !self.data.failed {
                self.cmd.push(c);
            }
        }
    }
    struct Guard(MediaPlayer);
    impl Drop for Guard {
        fn drop(&mut self) {
            let _ = self.0.Pause();
            let _ = self.0.Close();
        }
    }

    // Audio may have moved even when the video reader rejected the seek.
    // Never pair that new position with a stale frame from the old stream.
    fn video_frame<T>(
        stream: &mut Option<T>,
        issue: &mut Option<VideoIssue>,
        seek: Result<(), VideoIssue>,
        decode: impl FnOnce(&mut T) -> Result<Option<ColorImage>, VideoIssue>,
    ) -> Option<ColorImage> {
        let video = stream.as_mut()?;
        match seek.and_then(|()| decode(video)) {
            Ok(frame) => frame,
            Err(reason) => {
                *stream = None;
                *issue = Some(reason);
                None
            }
        }
    }

    fn play(
        ctx: &Context,
        path: &Path,
        video: bool,
        view: VideoView,
        rx: std::sync::Weak<Commands>,
        out: &SyncSender<FrameData>,
    ) -> windows::core::Result<()> {
        let wide = HSTRING::from(path.as_os_str());
        let file = StorageFile::GetFileFromPathAsync(&wide)?.join()?;
        let source = MediaSource::CreateFromStorageFile(&file)?;
        let guard = Guard(MediaPlayer::new()?);
        let player = &guard.0;
        player.SetSource(&source)?;
        let session = player.PlaybackSession()?;
        let mut stream = if video { Video::open(&wide).ok() } else { None };
        let mut video_issue = (video && stream.is_none()).then_some(VideoIssue::Decode);
        let mut pos = -1;
        let mut idle = 0;
        // Dropping the playback panel releases the only strong owner.
        while let Some(commands) = rx.upgrade() {
            let cmd = commands.pop();
            drop(commands);
            let duration = session.NaturalDuration()?.Duration;
            let mut seek = Ok(());
            let mut reset_picture = false;
            match cmd {
                None => (),
                Some(Cmd::Toggle) => {
                    if session.PlaybackState()? == MediaPlaybackState::Playing {
                        player.Pause()?
                    } else {
                        if duration > 0 && session.Position()?.Duration >= duration - 100000 {
                            session.SetPosition(TimeSpan { Duration: 0 })?;
                            reset_picture = true;
                            if let Some(v) = &mut stream {
                                seek = v.seek(0);
                            }
                        }
                        player.Play()?;
                    }
                }
                Some(Cmd::Seek(f)) => {
                    let target = (duration as f64 * f as f64) as i64;
                    session.SetPosition(TimeSpan { Duration: target })?;
                    reset_picture = true;
                    if let Some(v) = &mut stream {
                        seek = v.seek(target);
                    }
                }
            }
            let playing = session.PlaybackState()? == MediaPlaybackState::Playing;
            let position = session.Position()?.Duration;
            let previous_issue = video_issue;
            let image = video_frame(&mut stream, &mut video_issue, seek, |v| {
                v.frame(position, view)
            });
            let next = (position / 300_000) * 2 + playing as i64;
            if duration == 0 {
                idle += 1;
                if idle > 150 {
                    break;
                }
            } else {
                idle = 0;
            }
            if cmd.is_some() || next != pos || image.is_some() || video_issue != previous_issue {
                if out
                    .send(FrameData {
                        playing,
                        position,
                        duration,
                        failed: false,
                        video_issue,
                        reset_picture,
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
        // Decoder capability over the stream's lifetime. A successful seek
        // has its own picture boundary, even when it immediately reaches EOF.
        decoded_any: bool,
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
                    decoded_any: false,
                })
            }
        }
        fn seek(&mut self, t: i64) -> Result<(), VideoIssue> {
            unsafe {
                let mut v = PROPVARIANT::default();
                let val = &mut *v.Anonymous.Anonymous;
                val.vt = VT_I8;
                val.Anonymous.hVal = t;
                self.reader.SetCurrentPosition(&GUID::zeroed(), &v)?;
                self.last = -1;
                self.done = false;
                Ok(())
            }
        }
        fn frame(&mut self, t: i64, view: VideoView) -> Result<Option<ColorImage>, VideoIssue> {
            if self.done || t <= self.last {
                return Ok(None);
            }
            unsafe {
                for _ in 0..8 {
                    let mut sample = None;
                    let mut flags = 0;
                    self.reader.ReadSample(
                        STREAM,
                        0,
                        None,
                        Some(&mut flags),
                        Some(&mut self.last),
                        Some(&mut sample),
                    )?;
                    if flags & MF_SOURCE_READERF_ERROR.0 as u32 != 0 {
                        return Err(VideoIssue::Decode);
                    }
                    if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                        self.done = true;
                        if sample.is_none() {
                            return if self.decoded_any {
                                Ok(None)
                            } else {
                                Err(VideoIssue::Decode)
                            };
                        }
                    }
                    let Some(sample) = sample else { continue };
                    if !self.done && self.last.saturating_add(400_000) < t {
                        continue;
                    }
                    let fmt = self.reader.GetCurrentMediaType(STREAM)?;
                    let dim = fmt.GetUINT64(&MF_MT_FRAME_SIZE)?;
                    let (w, h) = ((dim >> 32) as usize, dim as u32 as usize);
                    frame_size(w, h)?;
                    let stride = fmt
                        .GetUINT32(&MF_MT_DEFAULT_STRIDE)
                        .unwrap_or((w * 4) as u32) as i32;
                    let pitch = stride.unsigned_abs() as usize;
                    if pitch < 4 * w || pitch > 1 << 18 {
                        return Err(VideoIssue::Decode);
                    }
                    let buf = sample.ConvertToContiguousBuffer()?;
                    let mut src = std::ptr::null_mut();
                    let mut len = 0;
                    buf.Lock(&mut src, None, Some(&mut len))?;
                    // The decoder owns this allocation only until Unlock. Validate
                    // the full row stride and copy into a capped display buffer.
                    if src.is_null() || (len as usize) < pitch * h {
                        let _ = buf.Unlock();
                        return Err(VideoIssue::Decode);
                    }
                    let pixels = std::slice::from_raw_parts(src, len as usize);
                    let frame = view.convert(pixels, w, h, pitch, stride < 0);
                    let _ = buf.Unlock();
                    self.decoded_any = true;
                    return Ok(Some(frame));
                }
            }
            Ok(None)
        }
    }

    #[test]
    fn seek_to_eof_discards_the_previous_picture_and_backward_seek_still_works() {
        let ctx = Context::default();
        let (tx, frames) = mpsc::sync_channel(1);
        let mut player = Playback {
            cmd: Arc::default(),
            frames,
            data: FrameData::default(),
            picture: None,
        };
        for (seek, picture, position, visible) in [
            (false, true, 300, true),
            (false, false, 310, true),
            (true, false, 1000, false),
            (false, false, 1000, false),
            (true, true, 100, true),
        ] {
            tx.send(FrameData {
                reset_picture: seek,
                image: picture.then(|| ColorImage::new([1, 1], crate::scene::Color32::WHITE)),
                position,
                duration: 1000,
                ..FrameData::default()
            })
            .unwrap();
            player.poll(&ctx);
            assert_eq!(player.picture.is_some(), visible);
            assert!(player.data.video_issue.is_none() && !player.data.failed);
        }
    }

    #[test]
    fn failed_video_seek_disables_stale_frames_without_stopping_audio() {
        let mut stream = Some(30);
        let mut issue = None;
        let frame = video_frame(&mut stream, &mut issue, Ok(()), |position| {
            *position = 5;
            Ok(None)
        });
        assert!(frame.is_none());
        assert_eq!(stream, Some(5));
        assert_eq!(issue, None);
        let frame = video_frame(&mut stream, &mut issue, Err(VideoIssue::Decode), |_| {
            panic!("a failed seek must discard the old video reader")
        });
        assert!(frame.is_none() && stream.is_none());
        assert_eq!(issue, Some(VideoIssue::Decode));
        assert!(video_frame(&mut stream, &mut issue, Ok(()), |_| panic!()).is_none());
        assert_eq!(issue, Some(VideoIssue::Decode));
    }

    #[test]
    fn playback_disconnect_clears_buffered_video_and_restarts_only_on_click() {
        let ctx = Context::default();
        let player = |frames| Playback {
            cmd: Arc::default(),
            frames,
            data: FrameData::default(),
            picture: None,
        };
        let (tx, frames) = mpsc::sync_channel(1);
        let mut media = player(frames);
        media.toggle(|| panic!("live player must be reused"));
        media.send(Cmd::Seek(0.75));
        tx.send(FrameData {
            image: Some(ColorImage::new([1, 1], crate::scene::Color32::WHITE)),
            playing: true,
            position: 750,
            duration: 1000,
            ..FrameData::default()
        })
        .unwrap();
        drop(tx);
        media.poll(&ctx);
        assert!(media.data.failed && !media.data.playing);
        assert!(media.picture.is_none() && media.data.image.is_none());
        assert_eq!((media.data.position, media.data.duration), (0, 0));
        media.send(Cmd::Seek(0.5));
        assert_eq!(media.cmd.pop(), None);

        let (next, frames) = mpsc::sync_channel(1);
        media.toggle(|| player(frames));
        assert_eq!(media.cmd.pop(), Some(Cmd::Toggle));
        assert_eq!(media.cmd.pop(), None);
        next.send(FrameData {
            playing: true,
            ..FrameData::default()
        })
        .unwrap();
        media.poll(&ctx);
        assert!(media.data.playing && !media.data.failed);
    }

    #[test]
    fn oversized_frames_offer_audio_instead_of_a_frozen_picture() {
        assert_eq!(frame_size(3840, 2160), Ok(()));
        assert_eq!(frame_size(4096, 2160), Ok(()));
        assert_eq!(frame_size(3000, 3000), Ok(()));
        assert_eq!(frame_size(0, 1080), Err(VideoIssue::Decode));
        for (w, h) in [(5120, 2880), (2160, 4097), (3001, 3000)] {
            assert_eq!(frame_size(w, h), Err(VideoIssue::TooLarge));
        }
        let ctx = Context::default();
        let (tx, frames) = mpsc::sync_channel(1);
        let frame = |issue| FrameData {
            playing: true,
            position: 123,
            duration: 999,
            failed: false,
            image: None,
            video_issue: issue,
            reset_picture: false,
        };
        let mut player = Playback {
            cmd: Arc::default(),
            frames,
            data: frame(None),
            picture: Some(ctx.load_texture(
                "last-frame",
                ColorImage::new([1, 1], crate::scene::Color32::WHITE),
                TextureOptions::LINEAR,
            )),
        };
        tx.send(frame(None)).unwrap();
        player.poll(&ctx);
        assert!(
            player.picture.is_some(),
            "a temporary gap preserves the last frame"
        );
        for issue in [VideoIssue::TooLarge, VideoIssue::Decode] {
            tx.send(frame(Some(issue))).unwrap();
            player.poll(&ctx);
            assert!(player.picture.is_none());
            assert!(player.data.playing && !player.data.failed);
            assert!(player.data.video_issue.unwrap().notice().contains("仅音频"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(windows)]
    #[test]
    fn video_thumbnails_and_players_follow_the_same_media_lists() {
        for suffix in crate::library::VIDEOS
            .split_ascii_whitespace()
            .chain(["M4V", "fLv", "WmV"])
        {
            assert_eq!(media_kind(suffix), Some(MediaKind::Video), "{suffix}");
            assert!(shell_thumbnail(suffix), "{suffix}");
        }
        for suffix in crate::library::AUDIO
            .split_ascii_whitespace()
            .chain(["Mp3"])
        {
            assert_eq!(media_kind(suffix), Some(MediaKind::Audio), "{suffix}");
            assert!(!shell_thumbnail(suffix), "{suffix}");
        }
        for suffix in ["", "mp", "txt", "wmv.bak", "mp4x", "html"] {
            assert_eq!(media_kind(suffix), None, "{suffix}");
            assert!(!shell_thumbnail(suffix), "{suffix}");
        }
        for suffix in ["jpg", "doc", "heic", "svg"] {
            assert_eq!(media_kind(suffix), None);
            assert!(shell_thumbnail(suffix));
        }
    }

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
            ColorImage::new([2, 2], crate::scene::Color32::RED),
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
    fn every_visible_card_advances_past_the_queue_limit_without_scrolling() {
        let ctx = Context::default();
        for (suffix, count, lane, render) in [
            ("lnk", 201usize, Lane::Image, Render::Card),
            ("html", 121, Lane::Web, Render::Web),
        ] {
            let items: Vec<_> = (0..count)
                .map(|i| Item {
                    path: format!("sample-{i}.{suffix}").into(),
                    ..Default::default()
                })
                .collect();
            let (mut cache, tx) = Cache::channel();
            // Simulate a fixed viewport, with no hover changes or scrolling.
            for _ in 0..count.div_ceil(96usize) {
                for item in &items {
                    cache.get(item, None);
                }
                cache.finish_frame(&ctx);
                let work =
                    std::mem::take(&mut cache.scheduler.0.lock().unwrap().queues[lane as usize]);
                assert!(!work.is_empty() && work.len() <= 96);
                for key in work {
                    assert!(!cache.loaded.contains_key(&key));
                    tx.send((
                        key,
                        Some(Decoded::Ready(Content::Text("loaded".into()))),
                        None,
                    ))
                    .unwrap();
                    cache.poll(&ctx);
                }
            }
            for item in &items {
                assert!(matches!(cache.get(item, None), Some(Content::Text(_))));
            }
            cache.finish_frame(&ctx);
            assert!(cache.scheduler.0.lock().unwrap().wanted.is_empty());
            cache.finish_frame(&ctx);
            assert_eq!(cache.loaded.len(), WARM_LIMIT[render.bucket()]);
        }
    }

    #[test]
    fn dense_grid_caps_pixels_and_keeps_card_visible_until_web_zoom_is_ready() {
        let web = || ColorImage::new([960, 600], crate::scene::Color32::GREEN);
        let mut frame = web();
        fit_grid(&mut frame, Render::Web, 120);
        assert!(frame.pixels.len() * 120 <= 960 * 600 * WARM_LIMIT[0]);
        let mut icon = ColorImage::new([96, 96], crate::scene::Color32::BLUE);
        fit_grid(&mut icon, Render::Card, 200);
        assert_eq!(icon.size, [96, 96]);
        let mut picture = ColorImage::new([320, 320], crate::scene::Color32::BLUE);
        fit_grid(&mut picture, Render::Card, 256);
        assert!(picture.pixels.len() * 256 <= 320 * 320 * WARM_LIMIT[1]);

        let ctx = Context::default();
        let (mut cache, tx) = Cache::channel();
        let item = Item {
            path: "dense.html".into(),
            ..Item::default()
        };
        let thumb = ctx.load_texture("small", frame, TextureOptions::LINEAR);
        cache.loaded.insert(
            cache.key(&item, Render::Web),
            (1, Content::Picture(thumb.clone(), 1)),
        );
        assert!(
            matches!(cache.get(&item, Some(0)), Some(Content::Picture(t, _)) if t.id() == thumb.id())
        );
        cache.finish_frame(&ctx);
        tx.send((
            cache.key(&item, Render::WebZoom),
            Some(Decoded::Pixels(web(), 1)),
            None,
        ))
        .unwrap();
        cache.poll(&ctx);
        assert!(
            matches!(cache.get(&item, Some(0)), Some(Content::Picture(t, _)) if t.size() == [960,600])
        );
        assert!(
            matches!(cache.get(&item, None), Some(Content::Picture(t, _)) if t.id() == thumb.id())
        );
    }

    #[test]
    fn two_unpainted_frames_cannot_confirm_a_blank_document() {
        use image::{DynamicImage, GenericImage, Rgba, RgbaImage};
        let mut frame = DynamicImage::ImageRgba8(RgbaImage::from_pixel(4, 4, Rgba([255; 4])));
        for _ in 0..2 {
            assert!(!painted_frame(&mut frame));
        }
        frame.put_pixel(0, 0, Rgba([15, 151, 173, 255]));
        assert!(painted_frame(&mut frame));
        assert!(frame.as_bytes().iter().all(|v| *v == 255));
        frame.put_pixel(1, 1, Rgba([40, 160, 90, 255]));
        assert!(painted_frame(&mut frame));
    }

    #[test]
    fn blank_first_frame_retries_once_and_cancellation_never_confirms_blank() {
        use crate::scene::Color32;
        let screen = |color| Some(Decoded::Pixels(ColorImage::new([4, 4], color), 1));
        let mut attempts = Vec::new();
        let image = confirm_web_capture(&|| false, |retry| {
            attempts.push(retry);
            screen(if retry {
                Color32::GREEN
            } else {
                Color32::WHITE
            })
        });
        assert!(matches!(image, Some(Decoded::Pixels(..))));
        assert_eq!(attempts, [false, true]);
        let mut calls = 0;
        let both_blank = confirm_web_capture(&|| false, |_| {
            calls += 1;
            screen(Color32::WHITE)
        });
        assert_eq!(calls, 2);
        assert!(matches!(
            both_blank,
            Some(Decoded::Ready(Content::BlankWeb))
        ));
        let missing_first =
            confirm_web_capture(
                &|| false,
                |retry| {
                    if retry {
                        screen(Color32::GREEN)
                    } else {
                        None
                    }
                },
            );
        assert!(matches!(missing_first, Some(Decoded::Pixels(..))));
        assert!(confirm_web_capture(&|| false, |retry| {
            if retry {
                screen(Color32::WHITE)
            } else {
                None
            }
        })
        .is_none());
        let stopped = std::cell::Cell::new(false);
        assert!(confirm_web_capture(&|| stopped.get(), |retry| {
            assert!(!retry);
            stopped.set(true);
            screen(Color32::WHITE)
        })
        .is_none());
        assert!(confirm_web_capture(&|| false, |retry| {
            if retry {
                None
            } else {
                screen(Color32::WHITE)
            }
        })
        .is_none());
        assert!(confirm_web_capture(&|| false, |retry| {
            assert!(!retry);
            screen(Color32::BLUE)
        })
        .is_some());
    }

    #[test]
    #[ignore = "requires a local browser and independent cold captures"]
    fn repeated_travel_journal_captures_show_real_content() {
        crate::library::tests::fixture(|dir| {
            let mut lib = crate::Library::load(&dir.join("cfg"), &dir.join("vault"));
            crate::samples(&mut lib);
            let path = lib.root.join("山谷旅行.html");
            assert!(std::fs::read_to_string(&path)
                .unwrap()
                .contains("TRAVEL JOURNAL"));
            for attempt in 1..=5 {
                let capture = webpage(&path, true, &|| false)
                    .unwrap_or_else(|| panic!("no screenshot on cold capture {attempt}"));
                let Decoded::Pixels(image, _) = capture else {
                    panic!("two blank frames on cold capture {attempt}")
                };
                assert_eq!(image.size, [960, 600]);
                assert!(image
                    .pixels
                    .iter()
                    .any(|pixel| pixel.r() < 80 && pixel.g() > pixel.r()));
                assert!(image
                    .pixels
                    .iter()
                    .any(|pixel| pixel.g() > 165 && pixel.g() > pixel.r().saturating_add(15)));
            }
        });
    }

    #[test]
    fn a_same_second_csv_edit_refreshes_card_and_invalidates_hidden_pages() {
        use std::time::{Duration, Instant, UNIX_EPOCH};
        crate::library::tests::fixture(|dir| {
            let file = dir.join("report.csv");
            let write = |text, millis| {
                std::fs::write(&file, text).unwrap();
                let t =
                    UNIX_EPOCH + Duration::from_secs(1_760_000_000) + Duration::from_millis(millis);
                File::options()
                    .write(true)
                    .open(&file)
                    .unwrap()
                    .set_modified(t)
                    .unwrap();
            };
            write("100", 100);
            let item = Item::from_path(&file);
            let ctx = Context::default();
            let mut cache = Cache::default();
            let disk = dir.join("preview-cache-v1");
            cache.use_disk(disk.clone());
            let wait = |cache: &mut Cache, page: Option<u32>, value: &str| {
                let start = Instant::now();
                loop {
                    cache.poll(&ctx);
                    let ready = matches!(cache.get(&item, page),
                        Some(Content::Sheet(rows)) if rows[0][0] == value);
                    cache.finish_frame(&ctx);
                    if ready {
                        break;
                    }
                    assert!(start.elapsed() < Duration::from_secs(8));
                    std::thread::sleep(Duration::from_millis(5));
                }
            };
            wait(&mut cache, Some(0), "100");
            wait(&mut cache, Some(1), "100");
            wait(&mut cache, None, "100");
            write("900", 700);
            let after = Item::from_path(&file);
            assert_eq!((item.size, item.modified), (after.size, after.modified));
            wait(&mut cache, None, "900");
            for page in [0, 1] {
                assert!(!cache
                    .loaded
                    .contains_key(&cache.key(&item, Render::Full(page))));
            }
            wait(&mut cache, Some(0), "900");
            write("500", 800);
            wait(&mut cache, Some(0), "500");
            assert!(!cache.loaded.contains_key(&cache.key(&item, Render::Card)));
            assert!(
                !disk.exists(),
                "document contents must stay out of the disk cache"
            );
        });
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
            let wait = |cache: &mut Cache, old: Option<crate::scene::TextureId>| {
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
            let after = wait(&mut cache, Some(before.clone()));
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
            let (warm, _, write_to) = load_preview(&key, Some(&disk), Lane::Web, &|| false);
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
            let (cold, stamp, write_to) = load_preview(&key, Some(&disk), Lane::Web, &|| false);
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
                load_preview(&key, Some(&restarted), Lane::Web, &|| false);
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
    fn pdf_replacement_limits_requested_page_to_new_document() {
        assert_eq!(preview_page(2, 1), 0);
        assert_eq!(preview_page(4, 3), 2);
        assert_eq!(preview_page(1, 4), 1);
        assert_eq!(preview_page(u32::MAX, 0), 0);
    }

    #[test]
    fn omitted_excel_rows_preserve_positions_within_preview_limit() {
        let sheet = r#"<row r="1"><c><v>a</v></c></row><row r="3"><c><v>b</v></c></row>
            <row r="4"/><row><c><v>c</v></c></row><row r="1048576"><c><v>d</v></c></row>"#;
        let rows = xml_rows(sheet, &[], false, 6);
        assert_eq!(rows.len(), 6);
        assert_eq!(rows[0], ["a"]);
        assert!(rows[1].is_empty() && rows[3].is_empty() && rows[5].is_empty());
        assert_eq!(rows[2], ["b"]);
        assert_eq!(rows[4], ["c"]);
        assert_eq!(xml_rows(sheet, &[], false, 2).len(), 2);
    }

    #[test]
    fn jpeg_orientation_rotates_and_mirrors_both_preview_sizes() {
        use image::{codecs::jpeg::JpegEncoder, ImageEncoder};

        let source = image::RgbImage::from_fn(640, 320, |x, y| {
            let shade = match (x < 320, y < 160) {
                (true, true) => 20,
                (false, true) => 80,
                (true, false) => 160,
                (false, false) => 230,
            };
            image::Rgb([shade; 3])
        });
        // Little-endian TIFF with a single orientation entry (0x0112).
        let mut exif = *b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\0\0\0\0\0\0\0\0";
        for (n, corner) in [20, 80, 230, 160, 20, 160, 230, 80, 20]
            .into_iter()
            .enumerate()
        {
            let tag = (n + 1) as u8; // 9 is invalid and should leave the image upright.
            exif[18] = tag;
            let mut bytes = Vec::new();
            let mut encoder = JpegEncoder::new(&mut bytes);
            encoder.set_exif_metadata(exif.to_vec()).unwrap();
            encoder.encode_image(&source).unwrap();
            for big in [true, false] {
                let img = read_raster(Cursor::new(&bytes), big).unwrap();
                let Decoded::Pixels(pixels, 1) = raster_pixels(img, big, 1) else {
                    panic!("missing JPEG preview");
                };
                let mut size = if big { [640, 320] } else { [320, 160] };
                if (5..=8).contains(&tag) {
                    size.swap(0, 1);
                }
                assert_eq!(pixels.size, size, "orientation {tag}");
                assert!(
                    pixels.pixels[0].r().abs_diff(corner) <= 5,
                    "orientation {tag}"
                );
            }
        }
    }

    #[test]
    fn orientation_reader_still_rejects_excessive_dimensions() {
        let mut data = Cursor::new(Vec::new());
        image::RgbImage::new(12289, 1)
            .write_to(&mut data, image::ImageFormat::Png)
            .unwrap();
        data.set_position(0);
        assert!(matches!(
            read_raster(data, false),
            Err(image::ImageError::Limits(_))
        ));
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

    #[test]
    #[ignore = "release scrolling benchmark, needs Chrome or Edge on a local drive"]
    fn bench_preview_scroll() {
        fn scroll(root: &Path, items: &[Item], page: usize, kind: Kind, expected: usize) {
            let disk = DiskCache::new(root.into());
            let hits = items
                .iter()
                .filter(|item| {
                    disk.load(&item.path, kind, Stamp::read(&item.path).unwrap())
                        .is_some()
                })
                .count();
            assert_eq!(hits, expected, "wrong starting cache population");
            let ctx = Context::default();
            let mut cache = Cache::default();
            cache.use_disk(root.into());
            let weak = Arc::downgrade(cache.scheduler.0.lock().unwrap().disk.as_ref().unwrap());
            let mut hot = Duration::ZERO;
            let start = Instant::now();
            for screen in items.chunks(page) {
                // Every web screen starts with one cold file, followed by hits.
                let since = Instant::now();
                let mut hits_done = false;
                loop {
                    cache.poll(&ctx);
                    let mut cold_ready = true;
                    let mut hot_ready = true;
                    for (i, item) in screen.iter().enumerate() {
                        match cache.get(item, None) {
                            Some(Content::Picture(..)) => {}
                            Some(_) => panic!("no thumbnail for {}", item.path.display()),
                            None if hits == 0 || kind == Kind::Web && i == 0 => cold_ready = false,
                            None => hot_ready = false,
                        }
                    }
                    cache.finish_frame(&ctx);
                    if hot_ready && !hits_done && hits != 0 {
                        hot += since.elapsed();
                        hits_done = true;
                    }
                    if cold_ready && hot_ready {
                        break;
                    }
                    assert!(since.elapsed() < Duration::from_secs(25), "screen timeout");
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
            println!("{kind:?} files={} page={page} initial_hits={hits} cached_per_screen_sum_us={} all_us={}", items.len(), hot.as_micros(), start.elapsed().as_micros());
            // Disk writes finish after the UI receives its last result.
            drop(cache);
            let deadline = Instant::now() + Duration::from_secs(10);
            while weak.strong_count() != 0 {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        crate::library::tests::fixture(|dir| {
            let mut jpeg = Vec::new();
            let photo = image::RgbImage::from_fn(640, 360, |x, y| {
                image::Rgb([x as u8, y as u8, (x + y) as u8])
            });
            image::codecs::jpeg::JpegEncoder::new(&mut jpeg)
                .encode_image(&photo)
                .unwrap();
            let files = |count, ext, bytes: &[u8]| -> Vec<_> {
                (0..count)
                    .map(|i| {
                        let path = dir.join(format!("{i}.{ext}"));
                        std::fs::write(&path, bytes).unwrap();
                        Item::from_path(&path)
                    })
                    .collect()
            };
            let photos = files(500, "jpg", &jpeg);
            for n in [100, 500] {
                let root = dir.join(format!("photos-{n}"));
                scroll(&root, &photos[..n], 25, Kind::Photo, 0);
                scroll(&root, &photos[..n], 25, Kind::Photo, n);
            }
            let html = files(30, "html", b"<body style='background:#187450'>Example");
            let root = dir.join("web");
            let disk = DiskCache::new(root.clone());
            // All pages have the same bytes. Seed each hit with one real render.
            let frame = webpage(&html[0].path, true, &|| false).unwrap();
            for (i, item) in html.iter().enumerate() {
                if i % 10 != 0 {
                    disk.store(
                        &item.path,
                        Kind::Web,
                        Stamp::read(&item.path).unwrap(),
                        &frame,
                    );
                }
            }
            scroll(&root, &html, 10, Kind::Web, 27);
        });
    }

    #[cfg(windows)]
    #[test]
    fn locked_sources_retry_only_when_visible_and_recover_without_a_file_change() {
        use std::os::windows::fs::OpenOptionsExt;
        crate::library::tests::fixture(|dir| {
            let ctx = Context::default();
            let (mut cache, tx) = Cache::channel();
            for (suffix, page) in [
                ("csv", None),
                ("txt", Some(0)),
                ("png", None),
                ("png", Some(0)),
                ("pdf", None),
            ] {
                let file = dir.join(format!("locked-{page:?}.{suffix}"));
                if suffix == "png" {
                    image::RgbImage::new(4, 3).save(&file).unwrap();
                } else {
                    std::fs::write(&file, b"one,two").unwrap();
                }
                let item = Item::from_path(&file);
                let key = cache.key(&item, page.map_or(Render::Card, Render::Full));
                let lock = File::options()
                    .read(true)
                    .share_mode(0)
                    .open(&file)
                    .unwrap();
                cache.get(&item, page);
                cache.finish_frame(&ctx);
                let load = || {
                    let (data, stamp, _) = load_preview(&key, None, Lane::QuickLook, &|| false);
                    tx.send((key.clone(), data, stamp)).unwrap();
                };
                load();
                cache.poll(&ctx);
                assert_eq!(cache.retry[&key].1.as_secs(), 3, "{suffix}");
                assert!(matches!(
                    &cache.loaded[&key].1,
                    Content::Retrying | Content::Unavailable
                ));
                cache.get(&item, page);
                cache.finish_frame(&ctx);
                assert!(!cache.scheduler.0.lock().unwrap().wanted.contains(&key));

                drop(lock);
                assert_eq!(item.modified, Item::from_path(&file).modified);
                cache.retry.get_mut(&key).unwrap().0 = Instant::now();
                cache.request(&item, page, Priority::Nearby);
                cache.finish_frame(&ctx);
                assert!(!cache.scheduler.0.lock().unwrap().wanted.contains(&key));
                cache.get(&item, page);
                cache.finish_frame(&ctx);
                assert!(cache.scheduler.0.lock().unwrap().wanted.contains(&key));
                load();
                cache.poll(&ctx);
                assert!(!cache.retry.contains_key(&key));
                assert!(match (suffix, &cache.loaded[&key].1) {
                    ("csv", Content::Sheet(rows)) => rows[0][1] == "two",
                    ("txt", Content::Text(text)) => text == "one,two",
                    ("png", Content::Picture(tex, _)) => tex.size() == [4, 3],
                    // Once unlocked, this deliberately malformed PDF stops retrying.
                    ("pdf", Content::Other) => true,
                    _ => false,
                });
            }
        });
    }

    #[test]
    fn directory_preview_marks_partial_and_truncated_results_and_stops_at_the_limit() {
        for n in [0, 1, 500, 501, 5000] {
            let reads = std::cell::Cell::new(0);
            let entries = (0..n).map(|i| {
                reads.set(reads.get() + 1);
                Ok(format!("entry-{i}"))
            });
            let Content::Directory {
                text,
                partial,
                truncated,
            } = directory_preview(entries, 500)
            else {
                panic!("expected a directory preview");
            };
            assert_eq!(reads.get(), n.min(501));
            assert_eq!(text.lines().count(), n.min(500));
            assert_eq!(truncated, n > 500);
            assert!(!partial);
        }
        let missing = || Err(std::io::ErrorKind::PermissionDenied.into());
        assert!(matches!(
            directory_preview([missing()].into_iter(), 4),
            Content::Unavailable
        ));
        let entries = [Ok("A".to_owned()), missing(), Ok("B".to_owned())];
        assert!(matches!(directory_preview(entries.into_iter(), 4),
            Content::Directory { text, partial: true, truncated: false } if text == "A\nB"));
    }

    #[test]
    fn inaccessible_folder_can_retry_without_a_changed_stamp() {
        crate::library::tests::fixture(|dir| {
            let path = dir.join("folder");
            let item = Item {
                is_dir: true,
                path: path.clone(),
                ..Item::default()
            };
            let ctx = Context::default();
            let (mut cache, tx) = Cache::channel();
            let key = cache.key(&item, Render::Full(0));
            for available in [false, true] {
                if available {
                    std::fs::create_dir(&path).unwrap();
                    cache.retry_now(&item, 0);
                }
                cache.get(&item, Some(0));
                cache.finish_frame(&ctx);
                assert!(cache.scheduler.0.lock().unwrap().wanted.contains(&key));
                let (result, stamp, _) = load_preview(&key, None, Lane::QuickLook, &|| false);
                tx.send((key.clone(), result, stamp)).unwrap();
                cache.poll(&ctx);
                assert_eq!(cache.retry.contains_key(&key), !available);
                if available {
                    assert!(
                        matches!(&cache.loaded[&key].1, Content::Directory { text, .. } if text.is_empty())
                    );
                } else {
                    assert!(matches!(&cache.loaded[&key].1, Content::Unavailable));
                }
            }
        });
    }

    #[test]
    fn unsupported_truncated_and_oversize_sources_do_not_retry() {
        let (cache, _) = Cache::channel();
        for (name, size, render) in [
            ("file.unknown", 1, Render::Card),
            ("file.pdf", (128 << 20) + 1, Render::Full(0)),
            ("file.gif", (64 << 20) + 1, Render::Card),
            ("file.xlsx", (48 << 20) + 1, Render::Card),
            ("file.html", WEB_LIMIT + 1, Render::Web),
        ] {
            let item = Item {
                path: PathBuf::from(name),
                size,
                ..Item::default()
            };
            let key = cache.key(&item, render);
            assert!(matches!(
                load_preview(&key, None, Lane::Web, &|| false).0,
                Some(Decoded::Ready(Content::Other))
            ));
        }
        assert!(raster(Cursor::new(b"invalid"), false, 1).is_none());
        assert!(read_failure(std::io::ErrorKind::UnexpectedEof.into()).is_none());
    }

    #[test]
    #[ignore = "uses a local browser to reproduce a hidden paint marker"]
    fn html_css_thumbnail_stops_after_hidden_body_retry() {
        crate::library::tests::fixture(|dir| {
            let path = dir.join("hidden.html");
            std::fs::write(
                &path,
                "<!doctype html><style>body{display:none}</style><body>waiting</body>",
            )
            .unwrap();
            let item = Item::from_path(&path);
            let ctx = Context::default();
            let (mut cache, tx) = Cache::channel();
            let key = cache.key(&item, Render::Web);
            for pass in 0..2 {
                cache.get(&item, None);
                cache.finish_frame(&ctx);
                assert!(cache.scheduler.0.lock().unwrap().wanted.contains(&key));
                let (decoded, stamp, _) = load_preview(&key, None, Lane::Web, &|| false);
                assert!(matches!(decoded, Some(Decoded::Retry)));
                tx.send((key.clone(), decoded, stamp)).unwrap();
                cache.poll(&ctx);
                if pass == 0 {
                    cache.retry.get_mut(&key).unwrap().0 = Instant::now();
                }
            }
            assert!(cache.web_paused(&item));
            cache.get(&item, Some(0));
            cache.finish_frame(&ctx);
            assert!(!cache.scheduler.0.lock().unwrap().wanted.contains(&key));
            std::fs::write(
                &path,
                "<!doctype html><body style='background:blue'>loaded</body>",
            )
            .unwrap();
            cache.retry_now(&item, 0);
            cache.get(&item, Some(0));
            cache.finish_frame(&ctx);
            assert!(cache.scheduler.0.lock().unwrap().wanted.contains(&key));
            assert!(matches!(
                load_preview(&key, None, Lane::Web, &|| false).0,
                Some(Decoded::Pixels(..))
            ));
        });
    }

    #[test]
    fn web_retries_transient_errors_only_while_visible_and_preserves_fallback() {
        let ctx = Context::default();
        let (mut cache, tx) = Cache::channel();
        let mut items = synthetic_web_items();
        items[0].size = WEB_LIMIT + 1;
        for (item, result) in items.iter().zip([Content::Other, Content::BlankWeb]) {
            cache.get(item, None);
            cache.finish_frame(&ctx);
            tx.send((
                cache.key(item, Render::Web),
                Some(Decoded::Ready(result)),
                None,
            ))
            .unwrap();
            cache.poll(&ctx);
        }
        assert!(cache.retry.is_empty(), "oversize or confirmed blank");
        let item = &items[2];
        let key = cache.key(item, Render::Web);
        cache.get(item, None);
        cache.finish_frame(&ctx);
        for attempt in 1..=2 {
            tx.send((key.clone(), Some(Decoded::Retry), None)).unwrap();
            cache.poll(&ctx);
            cache.get(item, None);
            cache.finish_frame(&ctx);
            assert!(!cache.scheduler.0.lock().unwrap().wanted.contains(&key));
            if attempt == 1 {
                assert_eq!(cache.retry[&key].1.as_secs(), 3);
                cache.retry.get_mut(&key).unwrap().0 = Instant::now();
            } else {
                assert!(cache.web_paused(item) && !cache.retry.contains_key(&key));
                let text = cache.key(item, Render::Full(0));
                cache
                    .loaded
                    .insert(text, (0, Content::Text("fallback".into())));
                for _ in 0..3 {
                    assert!(
                        matches!(cache.get(item, Some(0)), Some(Content::Text(s)) if s == "fallback")
                    );
                    cache.finish_frame(&ctx);
                    assert!(!cache.scheduler.0.lock().unwrap().wanted.contains(&key));
                }
                cache.loaded.remove(&key);
                cache.retry_now(item, 0);
                assert!(!cache.web_paused(item));
            }
            cache.request(item, None, Priority::Nearby);
            cache.finish_frame(&ctx);
            assert!(!cache.scheduler.0.lock().unwrap().wanted.contains(&key));
            let content = cache.get(item, Some(0));
            if attempt == 2 {
                assert!(matches!(content, Some(Content::Text(s)) if s == "fallback"));
            }
            cache.finish_frame(&ctx);
            assert!(cache.scheduler.0.lock().unwrap().wanted.contains(&key));
            assert!(matches!(cache.loaded[&key].1, Content::Other));
        }
        let image = ColorImage::new([16, 16], crate::scene::Color32::BLUE);
        tx.send((key, Some(Decoded::Pixels(image, 1)), None))
            .unwrap();
        cache.poll(&ctx);
        assert!(cache.retry.is_empty());
        assert!(matches!(cache.get(item, None), Some(Content::Picture(..))));
    }

    #[test]
    fn paused_web_capture_resumes_on_source_change_even_after_texture_eviction() {
        crate::library::tests::fixture(|dir| {
            let path = dir.join("hidden.html");
            std::fs::write(&path, "<body style='display:none'>test").unwrap();
            let item = Item::from_path(&path);
            let ctx = Context::default();
            let (mut cache, _) = Cache::channel();
            let key = cache.key(&item, Render::Web);
            cache.use_disk(dir.join("preview-cache-v1"));
            cache.paused_web.insert(key.clone());
            cache.stamps.insert(key.clone(), Stamp::read(&path));
            cache.loaded.insert(key.clone(), (0, Content::Other));
            cache.trim(key.render.bucket(), 0);
            assert!(!cache.loaded.contains_key(&key));
            cache.get(&item, None);
            cache.finish_frame(&ctx);
            assert!(!cache.scheduler.0.lock().unwrap().wanted.contains(&key));
            std::fs::write(path, "<body>new visible source").unwrap();
            let start = Instant::now();
            while cache.web_paused(&item) {
                cache.get(&item, None);
                cache.finish_frame(&ctx);
                cache.poll(&ctx);
                assert!(start.elapsed() < Duration::from_secs(6));
                std::thread::sleep(Duration::from_millis(10));
            }
            cache.get(&item, None);
            cache.finish_frame(&ctx);
            assert!(cache.scheduler.0.lock().unwrap().wanted.contains(&key));
        });
    }

    #[test]
    fn web_disk_hits_bypass_a_stalled_browser_and_misses_can_be_cancelled() {
        crate::library::tests::fixture(|dir| {
            let ctx = Context::default();
            let (mut cache, tx) = Cache::channel();
            let root = dir.join("cache");
            cache.use_disk(root.clone());
            let disk = DiskCache::new(root);
            let [cold, card, zoom] = ["a", "b", "c"].map(|name| {
                let path = dir.join(format!("{name}.html"));
                std::fs::write(&path, "<p>Example</p>").unwrap();
                Item::from_path(&path)
            });
            let pixels =
                Decoded::Pixels(ColorImage::new([960, 600], crate::scene::Color32::GREEN), 1);
            for item in [&card, &zoom] {
                disk.store(
                    &item.path,
                    Kind::Web,
                    Stamp::read(&item.path).unwrap(),
                    &pixels,
                );
            }
            // Deliberately leave the browser queue without a worker.
            for lane in [Lane::Image, Lane::QuickLook] {
                worker(lane, cache.scheduler.clone(), tx.clone());
            }
            let deadline = Instant::now() + Duration::from_secs(8);
            loop {
                cache.poll(&ctx);
                cache.get(&cold, None);
                let ready = matches!(cache.get(&card, None), Some(Content::Picture(..)));
                let full = matches!(cache.get(&zoom, Some(0)), Some(Content::Picture(t, _)) if t.size() == [960,600]);
                cache.finish_frame(&ctx);
                if ready && full && !cache.web_misses.is_empty() {
                    break;
                }
                assert!(Instant::now() < deadline, "cached web previews blocked");
                std::thread::sleep(Duration::from_millis(1));
            }
            let key = cache.key(&cold, Render::Web);
            {
                let state = cache.scheduler.0.lock().unwrap();
                let queue = &state.queues[Lane::Web as usize];
                assert!(queue.len() == 1 && queue.front() == Some(&key));
            }
            cache.finish_frame(&ctx);
            assert!(cache.web_misses.is_empty());
            assert!(cache.scheduler.0.lock().unwrap().wanted.is_empty());
        });
    }
}
