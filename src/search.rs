//! Explicitly started local search. Indexing and cache I/O never run on the UI thread.
use crate::library::{
    atomic_write, ignored, is_link, path_key, Item, APPS, ARCHIVES, AUDIO, DOCS, IMAGES, VIDEOS,
};
use serde::{Deserialize, Serialize};
use std::{
    cell::RefCell,
    collections::{BinaryHeap, HashMap, HashSet, VecDeque},
    ffi::{OsStr, OsString},
    fs::{self, File},
    io::{self, BufReader},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender, TryRecvError},
        Arc,
    },
    thread,
};

const MAX_FILES: usize = 420_000;
const MAX_DEPTH: u8 = 12;
const LIMIT: usize = 300;
const CODE: &str =
    "js ts cjs mjs json html css py jsx tsx vue go rs java c cpp h sh bat ps1 yml yaml xml sql";

fn kind(name: &str, directory: bool) -> &'static str {
    if directory {
        return "文件夹";
    }
    let Some((_, ext)) = name.rsplit_once('.') else {
        return "其他";
    };
    // Both scan and cache loading pass normalized names.
    static TYPES: std::sync::OnceLock<std::collections::HashMap<&str, &str>> =
        std::sync::OnceLock::new();
    TYPES
        .get_or_init(|| {
            let mut table = std::collections::HashMap::new();
            for (exts, label) in [
                (DOCS, "文档"),
                (IMAGES, "图片"),
                (VIDEOS, "视频"),
                (AUDIO, "音频"),
                (APPS, "应用"),
                (ARCHIVES, "压缩包"),
                (CODE, "文档"),
            ] {
                for e in exts.split_ascii_whitespace() {
                    table.entry(e).or_insert(label);
                }
            }
            table
        })
        .get(ext)
        .copied()
        .unwrap_or("其他")
}

fn normalize(s: &str) -> String {
    s.replace('/', "\\").to_lowercase()
}

struct Terms<'a> {
    names: Vec<String>,
    paths: Vec<String>,
    filter: &'a str,
}

impl<'a> Terms<'a> {
    fn new(q: &str, filter: &'a str) -> Self {
        let (paths, names) = q
            .split_whitespace()
            .map(normalize)
            .partition(|s| s.contains('\\') || (s.len() == 2 && s.ends_with(':')));
        Self {
            names,
            paths,
            filter,
        }
    }

    fn accepts(&self, name: &str, dir: &str, category: &str) -> bool {
        if !matches!(self.filter, "" | "全部" | "all") && self.filter != category {
            return false;
        }
        if !self.names.iter().all(|w| name.contains(w)) {
            return false;
        }
        self.paths.iter().all(|w| {
            if w.len() == 2 && w.ends_with(':') {
                return dir.starts_with(w);
            }
            if dir.contains(w) {
                return true;
            }
            // Check tokens that straddle the last directory separator without
            // allocating the full path for every entry.
            if let Some((before, after)) = w.rsplit_once('\\') {
                return dir.trim_end_matches('\\').ends_with(before) && name.starts_with(after);
            }
            false
        })
    }

    fn score(&self, name: &str, penalty: i32, folder: bool) -> i32 {
        let stem = if folder {
            name
        } else {
            name.rsplit_once('.').map_or(name, |x| x.0)
        };
        let rank = match self.names.first() {
            Some(s) if s == name || s == stem => 120,
            Some(s) if name.starts_with(s) => 65,
            _ => 25,
        };
        rank - penalty - if name.starts_with('.') { 12 } else { 0 }
    }
}

pub fn matcher<'a>(q: &str, filter: &'a str) -> impl Fn(&Item) -> bool + 'a {
    let terms = Terms::new(q, filter);
    move |item| {
        let path = normalize(&item.path.to_string_lossy());
        let (dir, name) = path.rsplit_once('\\').unwrap_or(("", &path));
        terms.accepts(name, dir, kind(name, item.is_dir))
    }
}

// Store a parent once per directory in memory and on disk. Lowercase keys
// are transient and are reconstructed on the worker when loading the cache.
#[derive(Serialize, Deserialize)]
struct Entry {
    name: String,
    size: u64,
    modified: u64,
    folder: bool,
    #[serde(skip)]
    key: String,
    #[serde(skip)]
    kind: &'static str,
}

impl Entry {
    fn prepare(&mut self) {
        self.key = self.name.to_lowercase();
        self.kind = kind(&self.key, self.folder);
    }
}

#[derive(Serialize, Deserialize)]
struct Directory {
    path: PathBuf,
    entries: Vec<Entry>,
    #[serde(skip)]
    key: String,
}

impl Directory {
    fn prepare(&mut self) {
        self.key = normalize(&self.path.to_string_lossy());
        for entry in &mut self.entries {
            entry.prepare();
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Cache {
    roots: Vec<PathBuf>,
    dirs: Vec<Directory>,
    truncated: bool,
}

impl Cache {
    fn load(path: &Path, roots: &[PathBuf]) -> Option<Self> {
        let mut cache: Self =
            serde_json::from_reader(BufReader::new(File::open(path).ok()?)).ok()?;
        if cache.roots != roots {
            return None;
        }
        for dir in &mut cache.dirs {
            if !roots.iter().any(|r| dir.path.starts_with(r))
                || dir
                    .path
                    .components()
                    .any(|c| c == std::path::Component::ParentDir)
                || dir.entries.iter().any(|e| {
                    e.name.is_empty()
                        || e.name == "."
                        || e.name == ".."
                        || e.name.contains(['\\', '/', ':', '\0'])
                })
            {
                return None;
            }
            dir.prepare();
        }
        Some(cache)
    }
}

#[cfg(windows)]
fn fixed_roots() -> Vec<PathBuf> {
    use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives};
    let mut roots = Vec::new();
    for dir in [
        dirs::desktop_dir(),
        dirs::document_dir(),
        dirs::download_dir(),
        dirs::picture_dir(),
        dirs::audio_dir(),
        dirs::video_dir(),
    ]
    .into_iter()
    .flatten()
    {
        roots.push(dir);
    }
    for var in ["APPDATA", "ProgramData"] {
        if let Some(dir) = std::env::var_os(var) {
            roots.push(PathBuf::from(dir).join(r"Microsoft\Windows\Start Menu\Programs"));
        }
    }
    // Fixed volumes only. Do not ask the shell to connect mapped network drives.
    let mask = unsafe { GetLogicalDrives() };
    for n in 0..26 {
        if mask & (1 << n) == 0 {
            continue;
        }
        let path = format!("{}:\\", char::from(b'A' + n));
        let wide: Vec<_> = path.encode_utf16().chain([0]).collect();
        const DRIVE_FIXED: u32 = 3;
        if unsafe { GetDriveTypeW(wide.as_ptr()) } == DRIVE_FIXED {
            roots.push(path.into());
        }
    }
    roots
}

#[cfg(not(windows))]
fn fixed_roots() -> Vec<PathBuf> {
    dirs::home_dir().into_iter().collect()
}

fn skip_dir(name: &str, system_root: bool) -> bool {
    matches!(
        name,
        "$recycle.bin"
            | "system volume information"
            | "node_modules"
            | ".git"
            | ".svn"
            | ".hg"
            | "__pycache__"
            | ".venv"
            | "venv"
            | "site-packages"
            | ".cache"
            | ".npm"
            | ".yarn"
            | ".pnpm-store"
            | ".gradle"
            | ".cargo"
            | ".rustup"
            | "msocache"
            | "recovery"
            | "perflogs"
            | "config.msi"
            | "found.000"
            | "$windows.~bt"
            | "$windows.~ws"
            | "windowsapps"
            | "wpsystem"
            | "wudownloadcache"
            | "shadercache"
            | "dxcache"
            | "gpucache"
            | "code cache"
            | "service worker"
            | "indexeddb"
            | "crashdumps"
            | "temp"
            | "tmp"
            | "bower_components"
            | ".mypy_cache"
            | ".pytest_cache"
            | "cache2"
            | "code_cache"
            | "dawncache"
            | "grshadercache"
            | "appdata"
    ) || (system_root
        && matches!(
            name,
            "windows"
                | "programdata"
                | "program files"
                | "program files (x86)"
                | "intel"
                | "amd"
                | "nvidia"
                | "drivers"
                | "boot"
                | "inetpub"
                | "swsetup"
                | "esupport"
        ))
}

// Each byte and each three-byte window is necessary for a substring match.
// Crowded buckets are discarded permanently for this snapshot, never truncated.
// Hash collisions only add candidates. Exact matching and ranking remain authoritative.
type Location = (u32, u32);
#[derive(Default)]
struct Postings(Vec<Option<Vec<Location>>>);
fn grams(s: &str) -> impl Iterator<Item = usize> + '_ {
    s.bytes()
        .map(usize::from)
        .chain(s.as_bytes().windows(3).map(|b| {
            let v = u32::from_le_bytes([b[0], b[1], b[2], 0]);
            256 + (v.wrapping_mul(2654435761) >> 19) as usize
        }))
}
impl Postings {
    fn build(dirs: &[Arc<Directory>]) -> Self {
        let mut slots = vec![Some(Vec::new()); 256 + 8192];
        for (di, dir) in dirs.iter().enumerate() {
            for (ei, e) in dir.entries.iter().enumerate() {
                let id = (di as u32, ei as u32);
                for g in grams(&e.key) {
                    if let Some(bucket) = &mut slots[g] {
                        if bucket.last() == Some(&id) {
                            continue;
                        }
                        if bucket.len() == 256 {
                            slots[g] = None;
                        } else {
                            bucket.push(id);
                        }
                    }
                }
            }
        }
        Self(slots)
    }
    fn candidates(&self, terms: &Terms<'_>) -> Option<&[Location]> {
        terms
            .names
            .iter()
            .flat_map(|s| grams(s))
            .filter_map(|g| self.0.get(g)?.as_deref())
            .min_by_key(|b| b.len())
    }
}

enum Update {
    Batch(Vec<Arc<Directory>>),
    Snapshot(Vec<Arc<Directory>>, Postings, bool, bool),
}
fn search_update(dirs: Vec<Arc<Directory>>, truncated: bool, done: bool) -> Update {
    let index = Postings::build(&dirs);
    Update::Snapshot(dirs, index, truncated, done)
}

fn scan(
    path: PathBuf,
    mut roots: Vec<PathBuf>,
    mapped: Vec<PathBuf>,
    read_cache: bool,
    tx: Sender<Update>,
    cancel: Arc<AtomicBool>,
) {
    if roots.is_empty() {
        roots = fixed_roots();
        // Prioritize mapped folders already inside our local search scope.
        // Never add a network drive just because it was mapped in the drawer.
        let mut priority: Vec<_> = mapped
            .into_iter()
            .filter(|dir| roots.iter().any(|r| dir.starts_with(r)))
            .collect();
        priority.append(&mut roots);
        roots = priority;
    }
    let cancelled = || cancel.load(Ordering::Relaxed);
    let cached = read_cache
        && Cache::load(&path, &roots).is_some_and(|cache| {
            tx.send(search_update(
                cache.dirs.into_iter().map(Arc::new).collect(),
                cache.truncated,
                false,
            ))
            .is_ok()
        });
    let mut queue: VecDeque<_> = roots.iter().cloned().map(|r| (r, 0u8)).collect();
    let mut seen = HashSet::new();
    let mut dirs = Vec::new();
    let mut count = 0;
    let mut emitted = 0;
    let mut batch = 0;
    while let Some((dir, depth)) = queue.pop_front() {
        if cancelled() {
            return;
        }
        if count >= MAX_FILES {
            break;
        }
        if !seen.insert(normalize(&dir.to_string_lossy())) {
            continue;
        }
        if depth == 0 && fs::symlink_metadata(&dir).map_or(true, |m| is_link(&m)) {
            continue;
        }
        let Ok(reader) = fs::read_dir(&dir) else {
            continue;
        };
        let key = normalize(&dir.to_string_lossy());
        let mut block = Directory {
            path: dir,
            key,
            entries: vec![],
        };
        for entry in reader.flatten() {
            if cancelled() {
                return;
            }
            if count >= MAX_FILES {
                break;
            }
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            let lower = name.to_lowercase();
            if ignored(&lower) || entry.path() == path {
                continue;
            }
            let Ok(m) = entry.metadata() else {
                continue;
            };
            if is_link(&m) {
                continue;
            }
            if m.is_dir() {
                if skip_dir(&lower, block.key == "c:\\") {
                    continue;
                }
                if depth < MAX_DEPTH {
                    queue.push_back((entry.path(), depth + 1));
                }
            }
            let mut item = Item::default();
            item.update(&m);
            block.entries.push(Entry {
                name,
                kind: kind(&lower, item.is_dir),
                key: lower,
                size: item.size,
                modified: item.modified,
                folder: item.is_dir,
            });
            count += 1;
        }
        if !block.entries.is_empty() {
            dirs.push(Arc::new(block));
        }
        if !cached && count - emitted >= 2048 {
            if tx.send(Update::Batch(dirs[batch..].to_vec())).is_err() {
                return;
            }
            emitted = count;
            batch = dirs.len();
        }
    }
    if cancelled() {
        return;
    }
    let truncated = count >= MAX_FILES;
    // Cache errors must not prevent searching this session's in-memory index.
    #[derive(Serialize)]
    struct Snapshot<'a> {
        roots: &'a [PathBuf],
        dirs: Vec<&'a Directory>,
        truncated: bool,
    }
    let snapshot = Snapshot {
        roots: &roots,
        dirs: dirs.iter().map(Arc::as_ref).collect(),
        truncated,
    };
    let _ = atomic_write(&path, |out| {
        serde_json::to_writer(out, &snapshot)?;
        if cancelled() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        Ok(())
    });
    if !cancelled() {
        let _ = tx.send(search_update(dirs, truncated, true));
    }
}

#[derive(Default)]
struct LastQuery {
    q: String,
    filter: String,
    items: Vec<Item>,
    // Only name/path matches that could qualify by switching between a
    // document and a directory. Store offsets, not 420k allocated paths.
    excluded: VecDeque<Location>,
    probing: HashSet<PathBuf>,
}

impl LastQuery {
    fn changed_type(&self, path: &Path, is_directory: bool) -> bool {
        self.probing.contains(path) && is_directory == (self.filter == "文件夹")
    }

    fn probe_next(&mut self, dirs: &[Arc<Directory>]) -> &HashSet<PathBuf> {
        let n = self.excluded.len().min(64);
        self.probing.clear();
        for &(di, ei) in self.excluded.iter().take(n) {
            let dir = &dirs[di as usize];
            self.probing
                .insert(dir.path.join(&dir.entries[ei as usize].name));
        }
        self.excluded.rotate_left(n);
        &self.probing
    }
}

#[derive(PartialEq)]
enum ScanState {
    New,
    Current,
    Dirty,
}

// The scan and its cache remain intact. Only observations that differ from
// them are kept here. Group by parent to avoid joining 420k paths per query.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Observation {
    Missing,
    Present {
        folder: bool,
        size: u64,
        modified: u64,
    },
}

impl Observation {
    fn from_meta(meta: &fs::Metadata) -> Self {
        let mut item = Item::default();
        item.update(meta);
        Self::from_item(&item)
    }

    fn from_item(item: &Item) -> Self {
        Self::Present {
            folder: item.is_dir,
            size: item.size,
            modified: item.modified,
        }
    }
}

type Changes = HashMap<OsString, Observation>;

pub struct Search {
    state: ScanState,
    cache: PathBuf,
    rx: Option<Receiver<Update>>,
    cancel: Arc<AtomicBool>,
    dirs: Vec<Arc<Directory>>,
    count: usize,
    pub truncated: bool,
    index: Postings,
    previous: RefCell<LastQuery>,
    changes: HashMap<PathBuf, Changes>,
    retry: VecDeque<PathBuf>,
    checked: HashSet<PathBuf>,
    pending: Vec<PathBuf>,
}

impl Search {
    pub fn new(dir: &Path) -> Self {
        Self {
            state: ScanState::New,
            cache: dir.join("search-v1.json"),
            rx: None,
            cancel: Arc::default(),
            dirs: vec![],
            count: 0,
            truncated: false,
            index: Postings::default(),
            previous: RefCell::default(),
            changes: HashMap::new(),
            retry: VecDeque::new(),
            checked: HashSet::new(),
            pending: Vec::new(),
        }
    }

    pub fn ensure_current(&mut self, sandbox: Option<&Path>, mappings: &[PathBuf]) {
        if self.state != ScanState::Current {
            let roots = sandbox.map(|dir| vec![dir.to_owned()]).unwrap_or_default();
            self.start(roots, mappings.to_vec());
        }
    }

    fn start(&mut self, roots: Vec<PathBuf>, mapped: Vec<PathBuf>) {
        let read_cache = self.state == ScanState::New;
        self.state = ScanState::Current;
        self.cancel.store(true, Ordering::Relaxed);
        self.cancel = Arc::default();
        let cancel = self.cancel.clone();
        let path = self.cache.clone();
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        self.count = 0;
        self.truncated = false;
        self.dirs.clear();
        self.index = Postings::default();
        self.previous.take();
        self.changes.clear();
        self.retry.clear();
        self.leave_results();
        thread::spawn(move || scan(path, roots, mapped, read_cache, tx, cancel));
    }

    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        while let Some(rx) = &self.rx {
            match rx.try_recv() {
                Ok(Update::Batch(dirs)) => {
                    self.count += dirs.iter().map(|d| d.entries.len()).sum::<usize>();
                    self.dirs.extend(dirs);
                }
                Ok(Update::Snapshot(dirs, index, truncated, done)) => {
                    self.truncated = truncated;
                    self.count = dirs.iter().map(|d| d.entries.len()).sum();
                    self.dirs = dirs;
                    self.index = index;
                    if done {
                        self.rx = None;
                    }
                }
                Err(TryRecvError::Disconnected) => self.rx = None,
                Err(TryRecvError::Empty) => break,
            }
            changed = true;
        }
        if changed {
            self.previous.take();
        }
        changed
    }

    pub fn busy(&self) -> bool {
        self.rx.is_some()
    }
    pub fn len(&self) -> usize {
        self.count
    }

    pub fn after_operation(&mut self, files_may_have_changed: bool) {
        if files_may_have_changed {
            self.invalidate();
        } else {
            // Re-evaluate results against the current files while preserving
            // the scan and the index built so far.
            self.previous.take();
        }
    }

    // Discard the receiver too: a snapshot from before the file operation
    // must never become the final answer after a move or mkdir.
    pub fn invalidate(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        self.rx = None;
        self.state = ScanState::Dirty;
        self.previous.take();
    }

    fn observed(&self, path: &Path) -> Option<Observation> {
        self.changes
            .get(path.parent()?)?
            .get(path.file_name()?)
            .copied()
    }

    fn observe(&mut self, path: &Path, next: Observation) -> bool {
        let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
            return false;
        };
        if self.observed(path) == Some(next) {
            return false;
        }
        let entries = self.changes.entry(parent.to_owned()).or_default();
        if entries.insert(name.to_owned(), next).is_none() {
            // Keep probing even after the last row disappeared or changed
            // category. A new scan drops all overrides and restarts the queue.
            self.retry.push_back(path.to_owned());
        }
        true
    }

    pub(super) fn leave_results(&mut self) {
        self.checked.clear();
        self.pending.clear();
        self.previous.get_mut().probing.clear();
    }

    pub(super) fn pending(&self) -> &[PathBuf] {
        &self.pending
    }

    pub(super) fn retry_paths(&mut self) -> Vec<PathBuf> {
        let n = self.retry.len().min(64);
        let mut paths: Vec<_> = self.retry.iter().take(n).cloned().collect();
        self.retry.rotate_left(n);
        if self.pending.is_empty() {
            paths.extend(
                self.previous
                    .get_mut()
                    .probe_next(&self.dirs)
                    .iter()
                    .cloned(),
            );
        }
        paths
    }

    pub(super) fn refresh_cached(&mut self, stats: &crate::runtime::FileStats) -> bool {
        let mut rerank = false;
        for (path, result) in stats {
            match result {
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    self.checked.remove(path);
                    rerank |= self.observe(path, Observation::Missing);
                }
                Ok(meta)
                    if self.observed(path).is_some()
                        || self.previous.get_mut().changed_type(path, meta.is_dir()) =>
                {
                    rerank |= self.observe(path, Observation::from_meta(meta));
                }
                _ => {}
            }
        }
        let mut changed = Vec::new();
        for item in &self.previous.get_mut().items {
            if let Some(Ok(meta)) = stats.get(&item.path) {
                let next = Observation::from_meta(meta);
                if next != Observation::from_item(item) {
                    changed.push((item.path.clone(), next));
                }
            }
        }
        for (path, observation) in changed {
            rerank |= self.observe(&path, observation);
        }
        if rerank {
            self.previous.take();
        }
        let mut checked = false;
        for path in &self.pending {
            if stats.contains_key(path) && self.observed(path) != Some(Observation::Missing) {
                checked |= self.checked.insert(path.clone());
            }
        }
        rerank || checked
    }

    // The UI only receives checked rows. New candidates are validated by
    // MetadataRefresh; holes get filled immediately on its next reply.
    pub(super) fn results(&mut self, library: &[Item], q: &str, filter: &str) -> Vec<Item> {
        let accepts = matcher(q, filter);
        let mut seen = HashSet::new();
        let mut rows: Vec<_> = library
            .iter()
            .filter(|item| {
                accepts(item)
                    && self.observed(&item.path) != Some(Observation::Missing)
                    && seen.insert(path_key(&item.path))
            })
            .take(LIMIT)
            .cloned()
            .collect();
        if rows.len() < LIMIT && !q.trim().is_empty() {
            rows.extend(
                self.query(q, filter)
                    .into_iter()
                    .filter(|item| seen.insert(path_key(&item.path)))
                    .take(LIMIT - rows.len()),
            );
        } else {
            self.previous.take();
        }
        self.checked.retain(|path| seen.contains(&path_key(path)));
        self.pending.clear();
        rows.retain(|item| {
            if self.checked.contains(&item.path) {
                true
            } else {
                self.pending.push(item.path.clone());
                false
            }
        });
        // Seed the first type check without waiting for the periodic tick.
        // Further batches rotate with existing retries, even for zero results.
        let query = self.previous.get_mut();
        if query.probing.is_empty() && !query.excluded.is_empty() {
            self.pending
                .extend(query.probe_next(&self.dirs).iter().cloned());
        }
        rows
    }

    fn query(&self, q: &str, filter: &str) -> Vec<Item> {
        if q.trim().is_empty() {
            return vec![];
        }
        let mut previous = self.previous.borrow_mut();
        if previous.q == q && previous.filter == filter {
            return previous.items.clone();
        }
        let terms = Terms::new(q, filter);
        let mut best = BinaryHeap::with_capacity(LIMIT + 1);
        let mut excluded = VecDeque::new();
        let typed = !matches!(filter, "" | "全部" | "all");
        let mut consider = |best: &mut BinaryHeap<_>,
                            di: usize,
                            ei: usize,
                            penalty: i32,
                            changes: Option<&Changes>| {
            let dir = &self.dirs[di];
            let e = &dir.entries[ei];
            let (folder, category) = match changes.and_then(|c| c.get(OsStr::new(&e.name))) {
                Some(Observation::Missing) => return,
                Some(Observation::Present { folder, .. }) => (*folder, kind(&e.key, *folder)),
                None => (e.folder, e.kind),
            };
            if !terms.accepts(&e.key, &dir.key, category) {
                if typed
                    && filter != category
                    && (filter == "文件夹" || folder)
                    && terms.accepts(&e.key, &dir.key, kind(&e.key, !folder))
                {
                    excluded.push_back((di as u32, ei as u32));
                }
                return;
            }
            let score = terms.score(&e.key, penalty, folder);
            let rank = (-score, e.key.len(), &e.key, di, ei);
            if best.len() < LIMIT {
                best.push(rank);
            } else if best.peek().is_some_and(|worst| rank < *worst) {
                *best.peek_mut().unwrap() = rank;
            }
        };
        let depth = |dir: &str| (dir.matches('\\').count() as i32 * 2).min(24);
        if let Some(ids) = self.index.candidates(&terms) {
            for &(di, ei) in ids {
                consider(
                    &mut best,
                    di as usize,
                    ei as usize,
                    depth(&self.dirs[di as usize].key),
                    self.changes.get(&self.dirs[di as usize].path),
                );
            }
        } else {
            for (di, dir) in self.dirs.iter().enumerate() {
                // Path tokens can occur in the directory or cross the final separator.
                if terms.paths.iter().any(|w| {
                    !dir.key.contains(w)
                        && !w.rsplit_once('\\').is_some_and(|(prefix, _)| {
                            dir.key.trim_end_matches('\\').ends_with(prefix)
                        })
                }) {
                    continue;
                }
                let penalty = depth(&dir.key);
                let changes = self.changes.get(&dir.path);
                for ei in 0..dir.entries.len() {
                    consider(&mut best, di, ei, penalty, changes);
                }
            }
        }
        let items: Vec<_> = best
            .into_sorted_vec()
            .into_iter()
            .map(|(_, _, _, di, ei)| {
                let dir = &self.dirs[di];
                let entry = &dir.entries[ei];
                let path = dir.path.join(&entry.name);
                let (is_dir, size, modified) = match self.observed(&path) {
                    Some(Observation::Present {
                        folder,
                        size,
                        modified,
                    }) => (folder, size, modified),
                    _ => (entry.folder, entry.size, entry.modified),
                };
                Item {
                    path,
                    is_dir,
                    size,
                    modified,
                    ..Item::default()
                }
            })
            .collect();
        *previous = LastQuery {
            q: q.into(),
            filter: filter.into(),
            items: items.clone(),
            excluded,
            probing: HashSet::new(),
        };
        items
    }
}

impl Drop for Search {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn matches(item: &Item, q: &str, filter: &str) -> bool {
        matcher(q, filter)(item)
    }
    fn finish(search: &mut Search) {
        let start = Instant::now();
        while search.busy() {
            search.poll();
            assert!(start.elapsed() < Duration::from_secs(15));
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn cached_search_drops_external_renames_but_survives_transient_errors() {
        crate::library::tests::fixture(|dir| {
            let mut s = Search::new(dir);
            let root = dir.join("samples");
            fs::create_dir(&root).unwrap();
            let old = root.join("report.pdf");
            fs::write(&old, b"ok").unwrap();
            s.start(vec![root.clone()], vec![]);
            finish(&mut s);
            assert_eq!(s.query("report", "").len(), 1);
            assert!(!s.refresh_cached(
                &[(old.clone(), Err(io::ErrorKind::PermissionDenied.into()))].into()
            ));
            fs::write(&old, b"changed").unwrap();
            assert!(s.refresh_cached(&[(old.clone(), old.metadata())].into()));
            assert_eq!(s.query("report", "")[0].size, 7);
            fs::rename(&old, root.join("other.pdf")).unwrap();
            assert!(s.refresh_cached(&[(old.clone(), old.metadata())].into()));
            assert!(s.query("report", "").is_empty());
        });
    }

    #[test]
    fn missing_hits_before_the_limit_are_replaced_for_both_sources() {
        crate::library::tests::fixture(|base| {
            let first_live = LIMIT + 3;
            let count = first_live + LIMIT;
            let paths: Vec<_> = (0..count)
                .map(|i| base.join(format!("sample-{i:03}.pdf")))
                .collect();
            let sample = base.join("probe");
            fs::write(&sample, b"ok").unwrap();
            let metadata = sample.metadata().unwrap();
            let mut library: Vec<_> = paths
                .iter()
                .map(|path| {
                    let mut item = Item {
                        path: path.clone(),
                        tag: "keep".into(),
                        ..Item::default()
                    };
                    item.update(&metadata);
                    item
                })
                .collect();
            for local in [true, false] {
                let mut search = Search::new(base);
                if !local {
                    let mut dir = Directory {
                        path: base.to_owned(),
                        key: String::new(),
                        entries: library
                            .iter()
                            .map(|item| Entry {
                                name: item
                                    .path
                                    .file_name()
                                    .unwrap()
                                    .to_string_lossy()
                                    .into_owned(),
                                key: String::new(),
                                kind: "",
                                folder: false,
                                size: item.size,
                                modified: item.modified,
                            })
                            .collect(),
                    };
                    dir.prepare();
                    search.dirs.push(Arc::new(dir));
                    search.index = Postings::build(&search.dirs);
                }
                let rows = if local {
                    library.as_mut_slice()
                } else {
                    &mut []
                };
                for pass in 0..=3 {
                    let got = search.results(rows, "sample", "文档");
                    assert!(got
                        .iter()
                        .all(|item| paths[first_live..].contains(&item.path)));
                    if pass == 3 {
                        assert!(search.pending().is_empty());
                        assert!(got
                            .iter()
                            .map(|item| &item.path)
                            .eq(paths[first_live..].iter()));
                        break;
                    }
                    assert_eq!(search.pending().len(), [LIMIT, LIMIT, 3][pass]);
                    let stats = search
                        .pending()
                        .iter()
                        .map(|path| {
                            let result = if paths[..first_live].contains(path) {
                                Err(io::ErrorKind::NotFound.into())
                            } else {
                                Ok(metadata.clone())
                            };
                            (path.clone(), result)
                        })
                        .collect();
                    crate::runtime::update_metadata(rows, &stats);
                    assert!(search.refresh_cached(&stats));
                }
                assert_eq!(library.len(), count);
                assert!(library.iter().all(|item| item.tag == "keep"));
                assert_eq!(search.retry_paths().len(), 64);
            }
        });
    }

    #[test]
    fn only_confirmed_missing_is_hidden_and_retries_can_restore_the_last_hit() {
        crate::library::tests::fixture(|base| {
            let path = base.join("resumed.txt");
            let mut library = [Item {
                path: path.clone(),
                tag: "keep".into(),
                ..Item::default()
            }];
            let mut search = Search::new(base);
            assert!(search.results(&library, "resumed", "").is_empty());
            assert!(search.refresh_cached(
                &[(path.clone(), Err(io::ErrorKind::PermissionDenied.into()))].into()
            ));
            assert_eq!(search.results(&library, "resumed", "").len(), 1);
            assert!(search.refresh_cached(&[(path.clone(), path.metadata())].into()));
            assert!(search.results(&library, "resumed", "").is_empty());
            assert!(search.pending().is_empty());
            assert!(!search
                .refresh_cached(&[(path.clone(), Err(io::ErrorKind::TimedOut.into()))].into()));
            assert!(search.results(&library, "resumed", "").is_empty());
            assert_eq!(search.retry_paths(), vec![path.clone()]);
            fs::write(&path, b"back").unwrap();
            let stats = [(path.clone(), path.metadata())].into();
            assert!(crate::runtime::update_metadata(&mut library, &stats));
            assert!(search.refresh_cached(&stats));
            search.results(&library, "resumed", "");
            assert!(search.refresh_cached(&stats));
            let hits = search.results(&library, "resumed", "");
            assert_eq!(hits.len(), 1);
            assert_eq!(hits[0].tag, "keep");
            assert_eq!(hits[0].size, 4);
        });
    }

    #[test]
    fn type_only_query_finds_a_replacement_without_first_searching_all() {
        crate::library::tests::fixture(|base| {
            for folder in [true, false] {
                let root = base.join(folder.to_string());
                fs::create_dir(&root).unwrap();
                let path = root.join("report.pdf");
                let make = |directory: bool| {
                    if directory {
                        fs::create_dir(&path).unwrap();
                    } else {
                        fs::write(&path, b"old").unwrap();
                    }
                };
                make(!folder);
                let mut search = Search::new(base);
                search.start(vec![root], vec![]);
                finish(&mut search);
                fs::rename(&path, base.join(format!("old-{folder}"))).unwrap();
                make(folder);
                let filter = if folder { "文件夹" } else { "文档" };
                assert!(search.results(&[], "report", filter).is_empty());
                assert_eq!(search.pending(), std::slice::from_ref(&path));
                assert!(search.refresh_cached(&[(path.clone(), path.metadata())].into()));
                let hits = search.results(&[], "report", filter);
                assert_eq!(hits.len(), 1);
                assert_eq!(hits[0].is_dir, folder);
                assert!(search.pending().is_empty() && !search.busy());
            }
        });
    }

    #[test]
    fn excluded_names_rotate_in_bounded_batches_and_stop_on_a_new_query() {
        crate::library::tests::fixture(|base| {
            let root = base.join("root");
            fs::create_dir(&root).unwrap();
            for i in 0..100 {
                fs::write(root.join(format!("report-{i}.pdf")), b"x").unwrap();
            }
            let mut search = Search::new(base);
            search.start(vec![root], vec![]);
            finish(&mut search);
            assert!(search.results(&[], "report", "文件夹").is_empty());
            assert_eq!(search.pending().len(), 64);
            let mut checked: HashSet<_> = search.pending().iter().cloned().collect();
            let stats = checked.iter().map(|p| (p.clone(), p.metadata())).collect();
            assert!(search.refresh_cached(&stats));
            assert!(search.results(&[], "report", "文件夹").is_empty());
            assert!(search.pending().is_empty());
            checked.extend(search.retry_paths());
            assert_eq!(checked.len(), 100);
            assert!(search.results(&[], "report", "图片").is_empty());
            assert!(search.pending().is_empty() && search.retry_paths().is_empty());
        });
    }

    #[cfg(windows)]
    #[test]
    fn library_and_index_aliases_share_one_row_and_keep_library_spelling() {
        crate::library::tests::fixture(|dir| {
            let root = dir.join("samples");
            fs::create_dir(&root).unwrap();
            fs::write(root.join("book.pdf"), b"1").unwrap();
            let mut search = Search::new(dir);
            search.start(vec![root.clone()], vec![]);
            finish(&mut search);
            let mut local = Item::from_path(&root.join("Book.pdf"));
            local.tag = "文档资料".to_owned();
            let mut extended = local.clone();
            extended.path = fs::canonicalize(&local.path).unwrap();
            let library = [local, extended];
            search.results(&library, "book", "文档");
            let p = &library[0].path;
            assert_eq!(search.pending(), std::slice::from_ref(p));
            assert!(search.refresh_cached(&[(p.clone(), p.metadata())].into()));
            let hits = search.results(&library, "book", "文档");
            assert_eq!(hits.len(), 1);
            assert_eq!(hits[0].path, *p);
            assert_eq!(hits[0].tag, "文档资料");
            assert!(search.pending().is_empty());
        });
    }

    #[test]
    fn replacing_a_document_with_a_folder_reranks_and_refilters_without_rescanning() {
        crate::library::tests::fixture(|base| {
            let root = base.join("root");
            fs::create_dir(&root).unwrap();
            let path = root.join("report.pdf");
            fs::write(&path, b"text").unwrap();
            let mut search = Search::new(base);
            search.start(vec![root], vec![]);
            finish(&mut search);
            assert_eq!(search.query("report", "文档").len(), 1);
            fs::rename(&path, base.join("saved")).unwrap();
            fs::create_dir(&path).unwrap();
            assert!(search.refresh_cached(&[(path.clone(), path.metadata())].into()));
            assert!(search.query("report", "文档").is_empty());
            assert!(search.query("report", "文件夹")[0].is_dir);
            assert!(search.query("report", "全部")[0].is_dir);
            fs::rename(&path, base.join("folder")).unwrap();
            fs::rename(base.join("saved"), &path).unwrap();
            assert!(search.refresh_cached(&[(path.clone(), path.metadata())].into()));
            assert!(search.query("report", "文件夹").is_empty());
            let hit = search.query("report", "文档").pop().unwrap();
            assert!(!hit.is_dir);
            assert_eq!(hit.size, 4);
            assert!(!search.busy());
        });
    }

    #[test]
    fn matches_names_types_and_windows_paths() {
        let f = Item {
            path: PathBuf::from(r"D:\资料\项目\年度 报告.PDF"),
            ..Default::default()
        };
        assert!(matches(&f, "d: 年度 报告", "文档"));
        assert!(matches(&f, "D:/资料/项目/年 .pdf", "全部"));
        assert!(!matches(&f, "年度 C:", "文档"));
        assert!(!matches(&f, "年度", "图片"));
        assert!(!matches(&f, "年度 缺失", "文档"));
        assert!(matches(&f, "", ""));
    }

    #[test]
    fn indexed_results_equal_full_sort_with_and_without_postings() {
        crate::library::tests::fixture(|base| {
            let mut search = Search::new(base);
            for d in 0..4 {
                let dir = base.join(format!("资料-{d}"));
                fs::create_dir(&dir).unwrap();
                let mut entries = vec![];
                for i in 0..85 {
                    let prefix = ["年度", "夏日", "KELVIN", "Été", "alpha"][i % 5];
                    let suffix = ["JPG", "pdf", "Md", "rs"][i % 4];
                    let name = format!("sample-{prefix}-{i:03}.{suffix}");
                    fs::write(dir.join(&name), []).unwrap();
                    entries.push(Entry {
                        name,
                        size: 0,
                        modified: i as u64,
                        folder: false,
                        key: String::new(),
                        kind: "",
                    });
                }
                let mut block = Directory {
                    path: dir,
                    entries,
                    key: String::new(),
                };
                block.prepare();
                search.dirs.push(Arc::new(block));
            }
            let dirs = &search.dirs;
            let index = Postings::build(dirs);
            assert!(index.candidates(&Terms::new("sample", "")).is_none());
            assert!(index.candidates(&Terms::new("夏日", "")).is_some());
            for fast in [false, true] {
                if fast {
                    search.index = Postings::build(dirs);
                }
                for q in [
                    "sample",
                    "a",
                    "0",
                    "KELVIN",
                    "été",
                    "夏日",
                    "年度 .PDF",
                    "alpha sample",
                    "资料-0/sa",
                    "资料-1/ 00",
                    "资料-2/sAmple-夏",
                    "资料-3/手稿",
                    "nohit",
                    "年",
                    "SAMpLE-",
                ] {
                    for filter in ["全部", "图片", "文档", "应用"] {
                        let terms = Terms::new(q, filter);
                        let mut all = vec![];
                        for (di, dir) in dirs.iter().enumerate() {
                            let penalty = (dir.key.matches('\\').count() as i32 * 2).min(24);
                            for (ei, e) in dir.entries.iter().enumerate() {
                                if terms.accepts(&e.key, &dir.key, e.kind) {
                                    all.push((
                                        -terms.score(&e.key, penalty, e.folder),
                                        e.key.len(),
                                        &e.key,
                                        di,
                                        ei,
                                    ));
                                }
                            }
                        }
                        all.sort_unstable();
                        let expected: Vec<_> = all
                            .into_iter()
                            .take(LIMIT)
                            .map(|(_, _, _, d, i)| dirs[d].path.join(&dirs[d].entries[i].name))
                            .collect();
                        for _ in 0..2 {
                            let got: Vec<_> = search
                                .query(q, filter)
                                .into_iter()
                                .map(|i| i.path)
                                .collect();
                            assert_eq!(got, expected, "{q} {filter} indexed={fast}");
                        }
                    }
                }
            }
        })
    }

    #[test]
    fn crowded_postings_fall_back_instead_of_losing_hits() {
        for n in [0, 1, 255, 256, 257, 300, 301] {
            let dir = Directory {
                path: "root".into(),
                key: "root".into(),
                entries: (0..n)
                    .map(|i| Entry {
                        name: format!("aaa-{i}"),
                        key: format!("aaaaa-{i}"),
                        folder: false,
                        kind: "",
                        size: 0,
                        modified: 0,
                    })
                    .collect(),
            };
            let index = Postings::build(&[Arc::new(dir)]);
            let ids = index.candidates(&Terms::new("aaa", ""));
            assert_eq!(ids.map(<[_]>::len), (n <= 256).then_some(n));
        }
    }

    #[test]
    fn identical_query_finds_new_folder_and_follows_a_moved_file() {
        crate::library::tests::fixture(|base| {
            let root = base.join("mapped");
            fs::create_dir(&root).unwrap();
            let mut s = Search::new(base);
            s.ensure_current(Some(&root), &[]);
            finish(&mut s);
            assert!(s.query("项目资料", "全部").is_empty());

            let folder = root.join("项目资料");
            fs::create_dir(&folder).unwrap();
            let paper = root.join("paper.pdf");
            fs::write(&paper, "abc").unwrap();
            s.invalidate();
            s.ensure_current(Some(&root), &[]);
            finish(&mut s);
            assert_eq!(s.query("项目资料", "全部")[0].path, folder);
            assert_eq!(s.query("paper", "全部")[0].path, paper);

            let moved = folder.join("paper.pdf");
            fs::rename(&paper, &moved).unwrap();
            s.invalidate();
            s.ensure_current(Some(&root), &[]);
            finish(&mut s);
            let hits = s.query("paper", "全部");
            assert_eq!(hits.len(), 1);
            assert_eq!(hits[0].path, moved);
            s.ensure_current(Some(&root), &[]);
            assert!(!s.busy(), "ordinary keystrokes must not restart the scan");
        });
    }

    #[test]
    fn no_op_keeps_running_and_finished_scans_and_real_writes_restart_them() {
        crate::library::tests::fixture(|base| {
            let root = base.join("root");
            fs::create_dir(&root).unwrap();
            fs::write(root.join("old.txt"), "test").unwrap();
            let mut s = Search::new(base);
            s.ensure_current(Some(&root), &[]);
            let old = s.cancel.clone();
            s.after_operation(false);
            s.ensure_current(Some(&root), &[]);
            assert!(Arc::ptr_eq(&s.cancel, &old) && s.busy());
            finish(&mut s);
            assert_eq!(s.query("old", "全部").len(), 1);
            s.after_operation(false);
            s.ensure_current(Some(&root), &[]);
            assert!(!s.busy() && !old.load(Ordering::Relaxed));
            assert_eq!(s.query("old", "全部").len(), 1);
            fs::write(root.join("new.txt"), "test").unwrap();
            s.after_operation(true);
            s.ensure_current(Some(&root), &[]);
            assert!(s.busy() && old.load(Ordering::Relaxed));
            finish(&mut s);
            assert_eq!(s.query("new", "全部").len(), 1);
        });
    }

    #[test]
    fn invalidation_drops_an_in_flight_scan_and_coalesces_changes() {
        crate::library::tests::fixture(|base| {
            let mut s = Search::new(base);
            s.ensure_current(Some(base), &[]);
            let old = s.cancel.clone();
            s.invalidate();
            assert!(old.load(Ordering::Relaxed));
            assert!(!s.poll());
            fs::write(base.join("late.txt"), "new").unwrap();
            s.invalidate();
            assert!(!s.busy());
            s.ensure_current(Some(base), &[]);
            finish(&mut s);
            assert_eq!(s.query("late", "全部").len(), 1);
        });
    }

    #[test]
    fn isolated_cache_scan_refresh_and_scope() {
        crate::library::tests::fixture(|base| {
            let dir = base.join("扫描");
            let other = base.join("另一个");
            let sub = dir.join("资料");
            fs::create_dir_all(&sub).unwrap();
            fs::create_dir_all(&other).unwrap();
            fs::write(sub.join("Deck.PNG"), b"yes").unwrap();
            fs::write(sub.join("deck2.zip"), b"zip").unwrap();
            fs::write(sub.join("desktop.ini"), b"skip").unwrap();
            fs::write(other.join("photo.jpg"), b"other").unwrap();
            let mut search = Search::new(base);
            assert!(!search.busy());
            assert_eq!(search.len(), 0);
            let roots = vec![dir.clone(), sub.clone()];
            search.start(roots.clone(), vec![]);
            finish(&mut search);
            assert_eq!(search.len(), 3);
            assert_eq!(search.query("deck", "全部")[0].path, sub.join("Deck.PNG"));
            assert_eq!(search.query("DECK", "图片").len(), 1);
            assert_eq!(search.query("资料", "文件夹").len(), 1);
            assert_eq!(search.query("deck", "压缩包").len(), 1);
            assert!(Cache::load(&search.cache, &roots).is_some());
            assert!(Cache::load(&search.cache, std::slice::from_ref(&other)).is_none());
            fs::write(sub.join("deck3.jpg"), b"new").unwrap();
            search.start(roots, vec![]);
            finish(&mut search);
            assert_eq!(search.query("deck", "图片").len(), 2);
            search.start(vec![other], vec![]);
            finish(&mut search);
            assert_eq!(search.len(), 1);
            assert!(search.query("deck", "全部").is_empty());
        });
    }
}

#[cfg(test)]
#[path = "search_bench.rs"]
mod bench;
