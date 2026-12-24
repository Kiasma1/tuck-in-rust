//! Desktop and direct file transfers. The watcher never receives the shared desktop.
//! A batch has exclusive access to the library until its last event is consumed.
use super::*;
use library::DesktopEntry;
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
        Arc,
    },
    time::SystemTime,
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Task {
    Scan,
    Collect,
    Restore,
}

#[derive(Clone, Default, Debug)]
pub(crate) enum Outcome {
    #[default]
    Pending,
    Moved(PathBuf),
    Copied(PathBuf),
    Tagged(PathBuf),
    Restored(PathBuf),
    Failed(String),
    Review(String),
    RestoreFailed(PathBuf, String),
}
impl Outcome {
    fn undo_path(&self) -> Option<&Path> {
        match self {
            Self::Moved(p) | Self::RestoreFailed(p, _) => Some(p),
            _ => None,
        }
    }
    fn error(&self) -> Option<&str> {
        match self {
            Self::Failed(e) | Self::Review(e) | Self::RestoreFailed(_, e) => Some(e),
            _ => None,
        }
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct Stamp {
    pub(crate) created: Option<SystemTime>,
    pub(crate) modified: Option<SystemTime>,
    pub(crate) len: u64,
    pub(crate) directory: bool,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct FileIdentity {
    pub(crate) id: (u64, [u8; 16]),
    pub(crate) stamp: Stamp,
}

impl FileIdentity {
    pub(crate) fn directory_id(path: &Path) -> Result<library::FileId, String> {
        Self::read(path)
            .filter(|item| item.stamp.directory)
            .map(|item| item.id)
            .ok_or_else(|| format!("无法核对目标目录，请重新选择 · {}", path.display()))
    }

    pub(crate) fn read(path: &Path) -> Option<Self> {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
        };
        // Both the ID and metadata must describe the same object. Never follow a replacement link.
        let file = fs::File::options()
            .access_mode(FILE_READ_ATTRIBUTES)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
            .ok()?;
        let m = file.metadata().ok()?;
        if library::is_link(&m) || (!m.is_file() && !m.is_dir()) {
            return None;
        }
        Some(Self {
            id: platform::file_id(&file)?,
            stamp: Stamp {
                created: m.created().ok(),
                modified: m.modified().ok(),
                len: m.len(),
                directory: m.is_dir(),
            },
        })
    }
}

#[derive(Clone)]
struct Row {
    entry: DesktopEntry,
    shared: bool,
    checked: bool,
    stamp: Option<FileIdentity>,
    outcome: Outcome,
}
impl Row {
    fn selectable(&self) -> bool {
        self.entry.reason.is_none()
    }
    fn selected(&self) -> bool {
        self.checked && self.selectable()
    }
}

#[derive(Clone)]
struct Sources {
    dirs: [Option<PathBuf>; 2],
    data: PathBuf,
    exe: Option<PathBuf>,
    skip: bool,
}
impl Sources {
    fn scan(&self, lib: &Library) -> Vec<Row> {
        let mut rows = Vec::new();
        let actual = self.dirs.each_ref().map(|p| {
            p.as_ref()
                .and_then(|p| fs::canonicalize(p).ok())
                .map(|p| library::path_key(&p))
        });
        // An unresolved shared root cannot prove that a redirected personal
        // desktop is private. Apply the public consent rule until verified.
        let personal_is_shared = actual[0]
            .as_ref()
            .zip(actual[1].as_ref())
            .is_none_or(|(personal, public)| personal.starts_with(public));
        for (i, dir) in self.dirs.iter().enumerate() {
            // A redirected personal desktop inside the shared tree also needs consent.
            let shared = i == 1 || dir.is_some() && personal_is_shared;
            if i == 0 && actual[0].is_some() && actual[0] == actual[1] {
                continue;
            }
            let entries = dir
                .as_ref()
                .ok_or_else(|| {
                    if i == 1 {
                        "无法定位公共桌面，请手动核对并勾选项目"
                    } else {
                        "无法定位个人桌面"
                    }
                    .to_owned()
                })
                .and_then(|path| {
                    library::scan_desktop(path, self.skip, lib, &self.data, self.exe.as_deref())
                });
            let entries = entries.unwrap_or_else(|reason| {
                vec![DesktopEntry {
                    path: dir.clone().unwrap_or_else(|| {
                        PathBuf::from(if shared {
                            "公共桌面"
                        } else {
                            "个人桌面"
                        })
                    }),
                    is_dir: true,
                    reason: Some(reason),
                    copy_only: false,
                }]
            });
            for mut entry in entries {
                if let (Some(parent), Some(other), Some(name)) =
                    (&actual[i], &actual[1 - i], entry.path.file_name())
                {
                    if other.starts_with(library::path_key(&parent.join(name))) {
                        entry.reason = Some("包含另一处桌面".into());
                        entry.copy_only = false;
                    }
                }
                let signature = FileIdentity::read(&entry.path);
                if signature.is_none() && (entry.reason.is_none() || entry.copy_only) {
                    entry.reason = Some("文件已变化或无法访问".into());
                    entry.copy_only = false;
                }
                let checked = !shared && entry.reason.is_none();
                rows.push(Row {
                    entry,
                    shared,
                    checked,
                    stamp: signature,
                    outcome: Outcome::Pending,
                });
            }
        }
        rows.sort_by_key(|r| (r.shared, !r.selectable()));
        rows
    }
}

struct Batch {
    sources: Sources,
    copy: bool,
    subfolders: bool,
    tag: Option<String>,
}

impl Batch {
    fn run(
        &self,
        lib: &mut Library,
        jobs: &[(usize, Row)],
        cancel: &AtomicBool,
        mut report: impl FnMut(usize, Outcome, Option<FileIdentity>),
    ) {
        if cancel.load(Ordering::Acquire) {
            return;
        }
        // Restoring from the vault does not need to enumerate either desktop.
        let current: HashMap<_, _> = if jobs
            .iter()
            .any(|(_, r)| matches!(r.outcome, Outcome::Pending | Outcome::Failed(_)))
        {
            self.sources
                .scan(lib)
                .into_iter()
                .map(|mut r| {
                    r.entry.set_copy_mode(self.copy);
                    (r.entry.path.clone(), r)
                })
                .collect()
        } else {
            HashMap::new()
        };
        for (index, row) in jobs {
            if cancel.load(Ordering::Acquire) {
                break;
            }
            let src = &row.entry.path;
            let mut signature = row.stamp.clone();
            let result = match &row.outcome {
                Outcome::Moved(p) | Outcome::RestoreFailed(p, _) => {
                    if let Some(original) = signature
                        .as_ref()
                        .filter(|s| FileIdentity::read(p).as_ref() == Some(*s))
                    {
                        lib.restore_checked(p, original)
                            .unwrap_or_else(|e| Outcome::RestoreFailed(p.clone(), e))
                    } else {
                        Outcome::RestoreFailed(
                            p.clone(),
                            "收纳文件已变化或无法访问，请核对后单独还原".into(),
                        )
                    }
                }
                Outcome::Pending | Outcome::Failed(_) => {
                    let valid = current.get(src).is_some_and(|r| {
                        r.selectable()
                            && row.selected()
                            && r.shared == row.shared
                            && r.stamp == row.stamp
                            && r.stamp.is_some()
                            && FileIdentity::read(src) == row.stamp
                    });
                    if !valid {
                        Outcome::Failed("项目已变化、被移走或不再可选，请重新扫描".into())
                    } else {
                        match lib.collect_checked(
                            src,
                            self.tag.as_deref(),
                            self.copy,
                            self.subfolders,
                            row.stamp.as_ref(),
                        ) {
                            Err(e) => Outcome::Failed(e),
                            Ok(Outcome::Moved(p)) => {
                                // Across volumes both the ID and creation time may change.
                                signature = FileIdentity::read(&p);
                                if signature.is_some() {
                                    Outcome::Moved(p)
                                } else {
                                    Outcome::Review(format!("请核实收纳位置 {}", p.display()))
                                }
                            }
                            Ok(outcome) => outcome,
                        }
                    }
                }
                _ => continue,
            };
            report(*index, result, signature);
            if lib.load_error().is_some() {
                break;
            }
        }
    }
}

enum Update {
    Scanned(Vec<Row>),
    Item(usize, Outcome, Option<FileIdentity>),
    Finished(Box<Library>),
}
struct Worker {
    task: Task,
    cancel: Arc<AtomicBool>,
    rx: Receiver<Update>,
    done: usize,
    total: usize,
}
impl Worker {
    fn spawn(
        task: Task,
        lib: &Library,
        total: usize,
        run: impl FnOnce(&mut Library, &AtomicBool, &mpsc::Sender<Update>) + Send + 'static,
    ) -> Self {
        let mut library = lib.clone();
        library.files_may_have_changed = false;
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        std::thread::spawn(move || {
            run(&mut library, &stop, &tx);
            if task != Task::Scan {
                let _ = tx.send(Update::Finished(Box::new(library)));
            }
        });
        Self {
            task,
            rx,
            cancel,
            done: 0,
            total,
        }
    }

    fn stop(&self) {
        self.cancel.store(true, Ordering::Release);
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stop();
    }
}

#[path = "file_transfer.rs"]
mod file_transfer;
pub(crate) use file_transfer::{Operation, Transfer};

#[derive(Default)]
struct Stats {
    selected: usize,
    shared: usize,
    moved: usize,
    copied: usize,
    tagged: usize,
    restored: usize,
    failed: usize,
    review: usize,
    kept: usize,
    undo: usize,
    retry: usize,
}
impl Stats {
    fn record(&mut self, outcome: &Outcome) {
        match outcome {
            Outcome::Moved(_) => self.moved += 1,
            Outcome::Copied(_) => self.copied += 1,
            Outcome::Tagged(_) => self.tagged += 1,
            Outcome::Restored(_) => self.restored += 1,
            Outcome::Pending => self.kept += 1,
            Outcome::Review(_) => self.review += 1,
            Outcome::Failed(_) | Outcome::RestoreFailed(..) => self.failed += 1,
        }
    }

    fn summary(&self) -> String {
        [
            ("已移动", self.moved),
            ("已复制", self.copied),
            ("已更新标签", self.tagged),
            ("已还原", self.restored),
            ("需要核对", self.review),
            ("失败", self.failed),
        ]
        .into_iter()
        .filter(|(_, n)| *n > 0)
        .map(|(label, n)| format!("{label} {n} 项"))
        .collect::<Vec<_>>()
        .join(" · ")
    }
}
pub(super) struct Sheet {
    sources: Sources,
    rows: Vec<Row>,
    worker: Option<Worker>,
    report: bool,
    copy: bool,
    tag: Option<usize>,
    filter: usize,
    stopped: bool,
    fatal: Option<String>,
    arm_undo: bool,
    preview_unchecked: bool,
}

impl Sheet {
    fn new(sources: Sources, lib: &Library, copy: bool) -> Self {
        let mut sheet = Self::idle(sources, copy);
        sheet.start(Task::Scan, lib, false);
        sheet
    }
    fn idle(sources: Sources, copy: bool) -> Self {
        Self {
            sources,
            rows: vec![],
            worker: None,
            report: false,
            copy,
            tag: None,
            filter: 0,
            stopped: false,
            fatal: None,
            arm_undo: false,
            preview_unchecked: false,
        }
    }
    pub(super) fn review_only(&mut self) {
        self.preview_unchecked = true;
    }
    fn set_copy_mode(&mut self, copy: bool) {
        self.copy = copy;
        for row in &mut self.rows {
            if row.entry.copy_only {
                row.entry.set_copy_mode(copy);
                row.checked = false;
            }
        }
    }
    pub(super) fn busy(&self) -> bool {
        self.worker.is_some()
    }
    pub(super) fn escape(&mut self) -> bool {
        if self.arm_undo {
            self.arm_undo = false;
            return false;
        }
        if let Some(w) = &self.worker {
            w.stop();
            return false;
        }
        true
    }
    fn stats(&self) -> Stats {
        let mut s = Stats::default();
        for r in &self.rows {
            if r.selected() {
                s.selected += 1;
                s.shared += r.shared as usize;
            }
            s.record(&r.outcome);
            s.undo += r.outcome.undo_path().is_some() as usize;
            s.retry += (r.selected() && matches!(r.outcome, Outcome::Failed(_))) as usize;
        }
        s
    }
    fn group(&self, shared: bool) -> (usize, usize, usize) {
        let mut counts = (0, 0, 0);
        for row in self.rows.iter().filter(|r| r.shared == shared) {
            counts.0 += row.selected() as usize;
            counts.1 += row.selectable() as usize;
            counts.2 += 1;
        }
        counts
    }
    fn toggle_group(&mut self, shared: bool) {
        let (on, available, _) = self.group(shared);
        for r in self.rows.iter_mut().filter(|r| r.shared == shared) {
            r.checked = r.selectable() && on < available;
        }
    }
    fn jobs(&self, task: Task) -> Vec<(usize, Row)> {
        self.rows
            .iter()
            .enumerate()
            .filter(|(_, r)| match task {
                Task::Scan => false,
                Task::Collect if self.report => {
                    matches!(r.outcome, Outcome::Failed(_)) && r.selected()
                }
                Task::Collect => matches!(r.outcome, Outcome::Pending) && r.selected(),
                Task::Restore => r.outcome.undo_path().is_some(),
            })
            .map(|(i, r)| (i, r.clone()))
            .collect()
    }
    fn start(&mut self, task: Task, lib: &Library, subfolders: bool) {
        if self.busy() {
            return;
        }
        let jobs = self.jobs(task);
        if task != Task::Scan && (jobs.is_empty() || self.fatal.is_some()) {
            return;
        }
        self.arm_undo = false;
        self.stopped = false;
        self.filter = 0;
        if task == Task::Scan {
            self.report = false;
            self.rows.clear();
            self.fatal = lib.load_error().map(str::to_owned);
        }
        let batch = Batch {
            sources: self.sources.clone(),
            copy: self.copy,
            subfolders,
            tag: self
                .tag
                .and_then(|i| lib.tags.get(i))
                .map(|t| t.name.clone()),
        };
        self.worker = Some(Worker::spawn(
            task,
            lib,
            jobs.len(),
            move |library, cancel, tx| {
                if task == Task::Scan {
                    let _ = tx.send(Update::Scanned(batch.sources.scan(library)));
                } else {
                    batch.run(library, &jobs, cancel, |i, result, signature| {
                        if tx.send(Update::Item(i, result, signature)).is_err() {
                            cancel.store(true, Ordering::Release);
                        }
                    });
                }
            },
        ));
    }
    fn poll(&mut self, app: &mut App) {
        let Some(w) = self.worker.as_mut() else {
            return;
        };
        loop {
            match w.rx.try_recv() {
                Ok(Update::Scanned(rows)) => {
                    self.rows = rows;
                    self.set_copy_mode(self.copy);
                    if self.preview_unchecked {
                        for r in &mut self.rows {
                            r.checked = false;
                        }
                    }
                    self.worker = None;
                    break;
                }
                Ok(Update::Item(i, result, signature)) => {
                    if app.prefs.watch {
                        app.watch.completed(&self.rows[i].entry.path, &result);
                    }
                    self.rows[i].stamp = signature;
                    self.rows[i].outcome = result;
                    w.done += 1;
                }
                Ok(Update::Finished(lib)) => {
                    self.stopped = w.done < w.total;
                    self.report = true;
                    self.worker = None;
                    app.library = *lib;
                    app.reload_files(app.library.files_may_have_changed);
                    break;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.worker = None;
                    app.library = Library::load_in(&app.dir, &app.library.root, app.sandbox);
                    app.reload_files(true);
                    self.fatal = Some("任务中断，请检查桌面和收纳目录，再重新扫描".to_string());
                    break;
                }
            }
        }
    }
    pub(super) fn check_stage(&self, n: usize) -> bool {
        let s = self.stats();
        !self.busy()
            && match n {
                10 => !self.report && s.shared == 0 && s.selected == 2 && self.rows.len() == 5,
                11 => !self.report && s.shared == 2 && s.selected == 4,
                12 => self.report && s.moved == 3 && s.failed == 1 && s.kept == 1,
                13 => self.report && s.restored == 3 && s.failed == 1 && s.kept == 1,
                _ => false,
            }
    }
}

impl App {
    pub(super) fn organize_dialog(&mut self) {
        if self.organize.is_some() {
            return;
        }
        let sources = Sources {
            dirs: [
                self.desktop_path(),
                if self.sandbox {
                    Some(self.dir.join("PublicDesktop"))
                } else {
                    library::public_desktop()
                },
            ],
            data: self.dir.clone(),
            exe: std::env::current_exe().ok(),
            skip: self.prefs.skip,
        };
        self.editor = None;
        self.tag_scan = None;
        self.close_panel();
        self.settings = false;
        self.organize = Some(Sheet::new(sources, &self.library, self.prefs.copy));
    }
    pub(super) fn organize_ui(&mut self, ui: &mut Ui, screen: Rect) {
        if let Some(mut sheet) = self.organize.take() {
            sheet.poll(self);
            if !sheet.show(ui, screen, self) {
                self.organize = Some(sheet);
            }
        }
    }
}
#[cfg(test)]
#[path = "organize_tests.rs"]
mod tests;
#[path = "organize_ui.rs"]
mod ui;
