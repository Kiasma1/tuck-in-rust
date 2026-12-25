#![windows_subsystem = "windows"]
mod calendar;
mod dialogs;
mod drawer;
mod files;
mod host;
mod library;
mod motion;
mod notes;
mod organize;
mod paint;
mod platform;
mod preview;
mod runtime;
mod scene;
mod search;
mod settings;
mod skin;
mod theme;
mod transfer;
use crate::scene::*;
use library::{Item, Library, Tag};
use serde::{Deserialize, Serialize};
use skin::*;
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use transfer::Watch;
use windows_sys::Win32::Foundation::RECT;
const VERSION: &str = concat!("v", env!("CARGO_PKG_VERSION"));
const PRODUCT: &str = concat!("Tuck In v", env!("CARGO_PKG_VERSION"));
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
struct Prefs {
    lang: usize,
    edge: usize,
    scope: usize,
    zone: usize,
    width: u32,
    delay: u32,
    hide: u32,
    copy: bool,
    subfolders: bool,
    skip: bool,
    watch: bool,
    popup: bool,
    hint: bool,
    active_monitor: bool,
    shortcut: bool,
    login: bool,
    calendar: bool,
    pinned: bool,
    bubble: [f32; 3],
    top_h: f32,
    theme: usize,
    reduce_motion: bool,
    click_only: bool,
}
impl Default for Prefs {
    fn default() -> Self {
        Self {
            lang: 0,
            edge: 0,
            scope: 0,
            zone: 1,
            width: 4,
            delay: 80,
            hide: 160,
            copy: false,
            subfolders: true,
            skip: false,
            watch: false,
            popup: true,
            hint: true,
            active_monitor: false,
            shortcut: true,
            login: false,
            calendar: true,
            pinned: false,
            bubble: [0.; 3],
            top_h: 0.,
            theme: 0,
            reduce_motion: false,
            click_only: false,
        }
    }
}
// Missing display options may use defaults. Only a fresh install may
// inherit the default Move mode without an explicit choice on disk.
#[derive(Deserialize)]
struct SavedPrefs {
    copy: bool,
    #[serde(flatten)]
    rest: Prefs,
}

impl SavedPrefs {
    fn resolve(self) -> Prefs {
        Prefs {
            copy: self.copy,
            ..self.rest
        }
    }

    fn read<'de, D: serde::Deserializer<'de>>(input: D) -> Result<Prefs, D::Error> {
        Self::deserialize(input).map(Self::resolve)
    }
}

// A lock on settings.json need not prevent us from recording a failed save.
// Never resume automatic moves from stale settings after such a failure.
const UNSAVED_PREFS: &str = "settings-unsaved.flag";

impl Prefs {
    fn write(&self, dir: &Path) -> std::io::Result<()> {
        library::atomic_write(&dir.join("settings.json"), |out| {
            Ok(serde_json::to_writer_pretty(out, self)?)
        })?;
        match fs::remove_file(dir.join(UNSAVED_PREFS)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    // Only a missing file is a first launch. Never turn a failed read into Move.
    fn load(dir: &Path, confirm_reset: impl FnOnce(&str) -> bool) -> Result<Option<Self>, String> {
        use std::io::{Read, Write};
        let marker = dir.join(UNSAVED_PREFS);
        let paused = marker
            .try_exists()
            .map_err(|e| format!("无法确认上次设置是否已保存，自动收纳未启动。{e}"))?;
        let safe_mode = |mut prefs: Self| {
            if paused {
                prefs.watch = false;
                prefs.copy = true;
                // Older markers are empty. A failed login rollback records the
                // previous switch without consulting or changing the registry.
                let mut value = [0; 2];
                let read = fs::File::open(&marker).and_then(|mut f| f.read(&mut value));
                if matches!(read, Ok(1)) && matches!(value[0], b'0' | b'1') {
                    prefs.login = value[0] == b'1';
                }
            }
            Some(prefs)
        };
        let path = dir.join("settings.json");
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(safe_mode(Self::default()))
            }
            Err(e) => {
                return Err(format!(
                    "无法读取 {}，请检查访问权限后重新启动。{e}",
                    path.display()
                ))
            }
        };
        let error = match serde_json::from_slice::<SavedPrefs>(&bytes) {
            Ok(saved) => return Ok(safe_mode(saved.resolve())),
            Err(e) => e,
        };
        let backup = dir.join(format!(
            "settings-error-{}.json",
            chrono::Local::now().format("%Y%m%d-%H%M%S-%f")
        ));
        let message = format!(
            "设置文件损坏或缺少收纳方式。\n\n确定后将备份原文件并恢复默认设置，收纳方式改为「复制」，关闭自动收纳。文件和标签保持原样。取消将退出且保留原设置。\n\n备份位置  {}\n{error}",
            backup.display()
        );
        if !confirm_reset(&message) {
            return Ok(None);
        }
        let mut out = fs::File::create_new(&backup)
            .map_err(|e| format!("备份设置失败，原设置未修改。{e}"))?;
        out.write_all(&bytes)
            .and_then(|()| out.sync_all())
            .map_err(|e| format!("无法完整备份，原设置未修改。{e}"))?;
        drop(out);
        if fs::read(&path).ok().as_deref() != Some(&bytes) {
            return Err("设置文件已变化，请重新启动后再试".into());
        }
        let prefs = Self {
            copy: true,
            ..Self::default()
        };
        prefs
            .write(dir)
            .map_err(|e| format!("设置未恢复，原文件已备份到 {}。{e}", backup.display()))?;
        Ok(Some(prefs))
    }

    fn validate(&mut self) {
        self.lang = self.lang.min(7);
        self.edge = self.edge.min(2);
        self.scope = self.scope.min(2);
        self.zone = self.zone.min(2);
        if self.theme >= theme::NAMES.len() {
            self.theme = 0;
        }
        self.width = self.width.clamp(1, 40);
        self.delay = self.delay.min(2000);
        self.hide = self.hide.min(5000);
    }
}
#[derive(Clone, PartialEq, Eq, Debug, Hash, Default)]
enum View {
    #[default]
    None,
    All,
    Untagged,
    Calendar,
    Notes,
    Settings,
    Tag(usize),
    Map(usize),
    Search,
}

impl View {
    fn search_results(&self, path: &[PathBuf]) -> bool {
        *self == Self::Search && path.is_empty()
    }
}

#[derive(Default)]
struct Editor {
    idx: Option<usize>,
    name: String,
    ext: String,
    color: [u8; 3],
    first: bool,
}
struct Shot {
    folder: PathBuf,
    stage: usize,
    count: u32,
    start: Instant,
    stage_start: Instant,
}
type DirectoryReader = std::sync::mpsc::Receiver<std::io::Result<library::DirectoryListing>>;

// Resize writes can wait for release. Failed writes pause automatic collection
// and are retried after a short delay, on another edit and before shutdown.
#[derive(Default, PartialEq, Debug)]
enum PrefsSave {
    #[default]
    Saved,
    Resizing,
    RetryAt(Instant),
}

impl PrefsSave {
    fn failed(&self) -> bool {
        matches!(self, Self::RetryAt(_))
    }

    fn update(
        &mut self,
        mut previous: Prefs,
        current: &Prefs,
        pointer_down: bool,
        dir: &Path,
    ) -> std::io::Result<()> {
        if *current != previous {
            previous.bubble = current.bubble;
            previous.top_h = current.top_h;
            if pointer_down && *current == previous {
                if !self.failed() {
                    *self = Self::Resizing;
                }
                return Ok(());
            }
            *self = Self::Resizing;
        } else {
            match self {
                Self::RetryAt(at) if Instant::now() >= *at => {}
                Self::Resizing if !pointer_down => {}
                _ => return Ok(()),
            }
        }
        self.flush(current, dir)
    }

    fn change_login(
        &mut self,
        previous: bool,
        current: &mut Prefs,
        dir: &Path,
        apply: impl FnOnce(bool) -> Result<(), String>,
    ) -> Result<(), String> {
        // Never change the Run key while a save can still be discarded on exit.
        if let Err(e) = self.persist(current, dir, None) {
            // An error removing the unsaved marker can occur after the write.
            // Restore the previous value or leave it queued for the next retry.
            current.login = previous;
            let _ = self.persist(current, dir, Some(previous));
            return Err(format!("开机启动未更改。{e}"));
        }
        if let Err(error) = apply(current.login) {
            current.login = previous;
            self.persist(current, dir, Some(previous))
                .map_err(|e| format!("开机启动未更改。{error}。无法回写原设置。{e}"))?;
            return Err(format!("开机启动未更改。{error}"));
        }
        Ok(())
    }

    fn flush(&mut self, prefs: &Prefs, dir: &Path) -> std::io::Result<()> {
        if *self == Self::Saved {
            return Ok(());
        }
        self.persist(prefs, dir, None)
    }

    fn persist(
        &mut self,
        prefs: &Prefs,
        dir: &Path,
        restore_login: Option<bool>,
    ) -> std::io::Result<()> {
        if let Err(e) = prefs.write(dir) {
            *self = Self::RetryAt(Instant::now() + Duration::from_secs(3));
            // An unwritable directory may block this too. The exit prompt
            // checks for the marker before describing the next startup.
            let marker = fs::File::create_new(dir.join(UNSAVED_PREFS));
            if let (Ok(mut file), Some(previous)) = (marker, restore_login) {
                use std::io::Write;
                let _ = file
                    .write_all(if previous { b"1" } else { b"0" })
                    .and_then(|()| file.sync_all());
            }
            return Err(e);
        }
        *self = Self::Saved;
        Ok(())
    }

    fn allow_exit(
        &mut self,
        prefs: &Prefs,
        dir: &Path,
        confirm: impl FnOnce(&str) -> bool,
    ) -> bool {
        let Err(error) = self.flush(prefs, dir) else {
            return true;
        };
        let next = if dir.join(UNSAVED_PREFS).is_file() {
            "下次启动将关闭自动收纳并使用复制模式。"
        } else {
            "无法写入暂停标记。下次启动将沿用旧设置，可能自动移动文件。"
        };
        if confirm(&format!(
            "设置仍未保存。{error}\n{next}\n\n确定放弃本次更改并退出？取消将保留当前设置并继续重试。"
        )) {
            *self = Self::Saved;
            return true;
        }
        false
    }
}

struct App {
    notes: notes::Notes,
    theme_menu: Option<Rect>,
    motion: motion::Panel,
    prefs: Prefs,
    prefs_save: PrefsSave,
    dir: PathBuf,
    sandbox: bool,
    hwnd: isize,
    work: RECT,
    tray: Option<platform::Tray>,
    pass: bool,
    icons: Icons,
    library: Library,
    tag_counts: Option<HashMap<String, usize>>,
    metadata: runtime::MetadataRefresh,
    directory: runtime::DirectoryReads,
    listed: Option<PathBuf>,
    search: search::Search,
    calendar: calendar::Calendar,
    files: files::Files,
    query: String,
    view: View,
    items: Vec<Item>,
    path: Vec<PathBuf>,
    show: bool,
    anim_at: Instant,
    anim_from: f32,
    amount: f32,
    entered: Option<Instant>,
    left: Option<Instant>,
    grace: Instant,
    target: f32,
    beak: f32,
    hover: Option<(View, Instant)>,
    preview_left: Option<Instant>,
    drag_tag: Option<usize>,
    drop_tag: Option<String>,
    drop_folder: Option<PathBuf>,
    recycling: Option<dialogs::RecycleDraft>,
    new_folder: Option<dialogs::FolderDraft>,
    drag_finished: bool,
    settings: bool,
    editor: Option<Editor>,
    tag_scan: Option<dialogs::TagReview>,
    organize: Option<organize::Sheet>,
    transfer: Option<organize::Transfer>,
    info: Option<(String, Instant)>,
    last_poll: Instant,
    watch: Watch,
    shot: Option<Shot>,
    focus_search: bool,
}
fn confirm_warning(title: &str, message: &str) -> bool {
    rfd::MessageDialog::new()
        .set_title(title)
        .set_level(rfd::MessageLevel::Warning)
        .set_description(message)
        .set_buttons(rfd::MessageButtons::OkCancel)
        .show()
        == rfd::MessageDialogResult::Ok
}

fn main() -> std::io::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let check = args
        .windows(2)
        .find(|w| w[0] == "--check-ui")
        .map(|w| PathBuf::from(&w[1]));
    let native = args
        .windows(2)
        .find(|w| w[0] == "--native-test")
        .map(|w| PathBuf::from(&w[1]));
    let sandbox = check.is_some() || native.is_some() || args.iter().any(|s| s == "--sandbox");
    if !sandbox && !platform::unique() {
        return Ok(());
    }
    if let Some(folder) = check.as_ref().or(native.as_ref()) {
        // Every diagnostic run owns a fresh location. An old config could point at a real vault.
        if fs::create_dir(folder).is_err() {
            eprintln!("Choose a new --check-ui folder");
            std::process::exit(2)
        }
        let trace = folder.join("panic.log");
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let _ = fs::write(
                &trace,
                format!("{info}\n{}", std::backtrace::Backtrace::force_capture()),
            );
            previous(info);
        }));
    }
    let dir = if sandbox {
        check
            .clone()
            .or_else(|| native.clone())
            .unwrap_or_else(|| std::env::temp_dir().join("TuckInRust-Sandbox"))
            .join("data")
    } else {
        dirs::data_local_dir()
            .expect("LOCALAPPDATA")
            .join("TuckInRust")
    };
    fs::create_dir_all(&dir).expect("create app data");
    let mut prefs = match Prefs::load(&dir, |message| {
        confirm_warning("Tuck In · 恢复设置", message)
    }) {
        Ok(Some(prefs)) => prefs,
        Ok(None) => return Ok(()),
        Err(error) => {
            rfd::MessageDialog::new()
                .set_title("Tuck In · 无法加载设置")
                .set_level(rfd::MessageLevel::Error)
                .set_description(error)
                .show();
            return Ok(());
        }
    };
    prefs.validate();
    let root = if sandbox {
        dir.join("DeskTag收纳箱")
    } else {
        dirs::document_dir()
            .unwrap_or_else(|| dir.clone())
            .join("DeskTag收纳箱")
    };
    let mut library = Library::load_in(&dir, &root, sandbox);
    match library
        .review_interrupted(|message| confirm_warning("Tuck In · 核对中断的传输", &message))
    {
        Ok(true) => {}
        Ok(false) => return Ok(()),
        Err(e) => {
            rfd::MessageDialog::new()
                .set_title("Tuck In · 无法保存核对结果")
                .set_level(rfd::MessageLevel::Error)
                .set_description(e)
                .show();
            return Ok(());
        }
    }
    if check.is_some() {
        prefs = Prefs {
            lang: 1,
            pinned: true,
            ..Default::default()
        }
    }
    if native.is_some() {
        prefs.shortcut = false;
        prefs.popup = false;
        platform::test_mode();
    }
    let review = !sandbox && args.iter().any(|s| s == "--review-desktop");
    let shown = native.is_none()
        && !args.iter().any(|a| a == "--hidden")
        && (review || prefs.pinned || args.iter().any(|a| a == "--open") || sandbox);
    host::run(move |hwnd, ctx| {
        set_lang(prefs.lang);
        let work = platform::monitor(false);
        platform::place(hwnd, work);
        platform::toggle_input(hwnd, true);
        let calendar = calendar::Calendar::load(&dir);
        let mut files = files::Files::default();
        files.set_dir(&dir);
        files.sync_groups(&mut library);
        let mut info = library.load_error().map(|s| (s.to_owned(), Instant::now()));
        if dir.join(UNSAVED_PREFS).is_file() && info.is_none() {
            info = Some((
                "上次设置未保存，已关闭自动收纳并使用复制模式。".into(),
                Instant::now(),
            ));
        }
        if check.is_none() {
            platform::watch_cursor(ctx.clone());
        }
        let tray = if sandbox && native.is_none() {
            None
        } else {
            let mut tray = platform::Tray::new();
            if !tray.hotkey(prefs.shortcut) {
                info = Some(("Alt + Space 正被占用，可从托盘打开".into(), Instant::now()))
            }
            if !tray.ok {
                info = Some(("托盘图标创建失败，请从设置退出".into(), Instant::now()))
            }
            Some(tray)
        };

        let now = Instant::now();
        let shot = check.map(|folder| Shot {
            folder,
            stage: 0,
            count: 0,
            start: now,
            stage_start: now,
        });
        let mut app = App {
            notes: notes::Notes::load(&dir),
            theme_menu: None,
            motion: motion::Panel::default(),
            prefs,
            prefs_save: PrefsSave::default(),
            dir: dir.clone(),
            sandbox,
            hwnd,
            work,
            tray,
            pass: true,
            icons: Icons::new(ctx),
            library,
            tag_counts: None,
            metadata: runtime::MetadataRefresh::default(),
            directory: runtime::DirectoryReads::default(),
            listed: None,
            search: search::Search::new(&dir),
            calendar,
            files,
            query: String::new(),
            view: View::None,
            items: vec![],
            path: vec![],
            show: shown,
            anim_at: now,
            anim_from: 0.,
            amount: 0.,
            entered: None,
            left: None,
            grace: now + Duration::from_secs(3),
            target: 132.,
            beak: 132.,
            hover: None,
            preview_left: None,
            drag_tag: None,
            drop_tag: None,
            drop_folder: None,
            recycling: None,
            new_folder: None,
            drag_finished: false,
            settings: false,
            editor: None,
            tag_scan: None,
            organize: None,
            transfer: None,
            info,
            last_poll: now,
            watch: Watch::default(),
            shot,
            focus_search: false,
        };
        if app.shot.is_none() {
            app.metadata.restart(&app.library.items);
        }
        if review && shown {
            app.organize_dialog();
            if let Some(sheet) = &mut app.organize {
                sheet.review_only();
            }
        }
        app
    })
}
fn samples(lib: &mut Library) {
    lib.items.clear();
    let _ = fs::create_dir_all(&lib.root);
    for (n, idx) in [
        ("暖日山谷摄影.png", 4),
        ("深灰界面视觉稿.png", 4),
        ("暗夜极光壁纸.png", 4),
        ("山谷旅行.html", 1),
        ("产品设计规范-v2.md", 1),
        ("季度排期表.xlsx", 1),
        ("年度路线图-2026.md", 5),
        ("用户使用指南.txt", 1),
        ("周会纪要-12月.txt", 1),
        ("版本发布清单.txt", 5),
        ("待整理灵感草稿.txt", 6),
        ("项目资源归档-2026.zip", 7),
        ("轻音乐-专注背景.mp3", 3),
        ("界面交互演示.mp4", 2),
    ] {
        let path = lib.root.join(n);
        // Populate only the isolated visual check. Never replace an existing file.
        if let Ok(mut dest) = std::fs::File::create_new(&path) {
            use std::io::Write;
            if n.ends_with(".png") {
                let mut img = image::RgbImage::new(350, 220);
                for (x, y, pixel) in img.enumerate_pixels_mut() {
                    let u = x as f32 / 350.;
                    let v = y as f32 / 220.;
                    let data = match idx {
                        4 if n.starts_with('暖') => {
                            let k = (-10. * ((u - 0.7).powi(2) + (v - 0.4).powi(2))).exp();
                            if v > 0.65 + 0.07 * (5. * u).sin() {
                                [23, 23, 31]
                            } else {
                                [
                                    (31. + 210. * k) as u8,
                                    (29. + 119. * k) as u8,
                                    (98. - 21. * k) as u8,
                                ]
                            }
                        }
                        4 if n.starts_with('深') => {
                            if (40..310).contains(&x) && (36..185).contains(&y) {
                                if x < 116 {
                                    [35, 35, 39]
                                } else {
                                    [48, 48, 52]
                                }
                            } else {
                                [20, 20, 24]
                            }
                        }
                        _ => [
                            20,
                            (30. + 117. * (1. - v)) as u8,
                            (68. + 68. * v + 36. * (6. * u).cos()) as u8,
                        ],
                    };
                    *pixel = image::Rgb(data)
                }
                let _ = img.write_to(&mut dest, image::ImageFormat::Png);
            } else if n.ends_with(".html") {
                let _=dest.write_all("<!doctype html><meta charset=utf-8><style>body{padding:80px;color:#164745;background:linear-gradient(120deg,#e2f6ec,#8bc6bf);font:32px sans-serif}h1{margin:30px 0;font-size:100px}</style>TRAVEL JOURNAL &nbsp; / &nbsp; 06<h1>山谷旅行</h1>沿着溪流，走进夏天。".as_bytes());
            } else if n.ends_with(".txt") || n.ends_with(".md") {
                let _ = write!(
                    dest,
                    "{}\n\n1. 极速全盘索引优化\n2. 桌面整理与文档预览\n3. 更新使用说明",
                    n.split('.').next().unwrap()
                );
            }
        }
        lib.items.push(Item {
            path,
            tag: lib.tags[idx].name.clone(),
            modified: 1797500000 + lib.items.len() as u64,
            size: 190,
            is_dir: false,
            ..Item::default()
        });
    }
}
fn easing(t: f32, open: bool) -> f32 {
    let (x1, y1, x2, y2) = if open {
        (0.22, 1., 0.36, 1.)
    } else {
        (0.32, 0., 0.2, 1.)
    };
    motion::bezier(t, x1, y1, x2, y2)
}
fn trigger(s: Rect, c: &Prefs) -> Rect {
    let mut zone = s;
    let w = c.width as f32;
    match c.edge {
        2 => zone.max.y = zone.min.y + w,
        1 => zone.min.x = zone.max.x - w,
        _ => zone.max.x = zone.min.x + w,
    }
    let (lo, hi, center, span) = if c.edge == 2 {
        (&mut zone.min.x, &mut zone.max.x, s.center().x, s.width())
    } else {
        (&mut zone.min.y, &mut zone.max.y, s.center().y, s.height())
    };
    let half = match c.zone {
        0 => 46.,
        1 => span * 0.3,
        _ => span,
    };
    *lo = lo.max(center - half);
    *hi = hi.min(center + half);
    zone.intersect(s)
}
fn in_zone(p: Pos2, s: Rect, c: &Prefs) -> bool {
    trigger(s, c).contains(p)
}
impl App {
    fn notify(&mut self, s: impl ToString) {
        self.info = Some((s.to_string(), Instant::now()));
    }
    fn close_panel(&mut self) {
        self.theme_menu = None;
        self.search.leave_results();
        self.tag_counts = None;
        self.view = View::None;
        self.query.clear();
        self.path.clear();
        self.directory.cancel();
        self.listed = None;
        self.files.hide();
        self.recycling = None;
        self.new_folder = None;
        self.preview_left = None;
    }
    fn toggle(&mut self, show: bool) {
        if self.show != show {
            self.anim_from = self.amount;
            self.show = show;
            self.anim_at = Instant::now();
        }
        self.entered = None;
        self.left = None;
        if show {
            self.grace = Instant::now() + Duration::from_millis(520)
        } else {
            self.close_panel();
            self.settings = false;
            self.editor = None;
            self.tag_scan = None;
            self.organize = None;
            self.hover = None;
        }
    }
    fn select(&mut self, view: View, p: f32) {
        self.select_panel(view, p, false);
    }
    fn select_panel(&mut self, view: View, p: f32, preserve_drag: bool) {
        self.preview_left = None;
        if self.view == View::None {
            self.beak = p;
        }
        self.target = p;
        if self.view != view || preserve_drag && !self.path.is_empty() {
            if view != View::Search {
                self.query.clear();
            }
            self.view = view;
            self.path.clear();
            self.files.change_view(preserve_drag);
            self.refresh();
        }
    }
    fn folder(&self) -> Option<&PathBuf> {
        self.path.last().or_else(|| {
            if let View::Map(i) = self.view {
                self.library.mappings.get(i)
            } else {
                None
            }
        })
    }
    fn refresh(&mut self) {
        if !self.view.search_results(&self.path) {
            self.search.leave_results();
        }
        self.tag_counts = None;
        if let Some(path) = self.folder().cloned() {
            if self.listed.as_ref() != Some(&path) {
                self.items.clear();
                self.files.directory = files::DirectoryState::Loading;
                self.listed = Some(path.clone());
            }
            self.directory.request(path);
            return;
        }
        self.directory.cancel();
        self.listed = None;
        self.files.directory = files::DirectoryState::Ready;
        let lib = &self.library;
        self.items = match self.view {
            View::Search => {
                self.search
                    .ensure_current(self.sandbox.then_some(self.dir.as_path()), &lib.mappings);
                self.search
                    .results(&lib.items, &self.query, self.files.search_filter())
            }
            View::All => lib.items.clone(),
            View::Untagged => lib
                .items
                .iter()
                .filter(|i| i.tag.is_empty())
                .cloned()
                .collect(),
            View::Tag(n) => lib
                .items
                .iter()
                .filter(|i| lib.tags.get(n).is_some_and(|tag| i.tag == tag.name))
                .cloned()
                .collect(),
            _ => vec![],
        };
    }
    fn title(&self) -> String {
        if let Some(p) = self.path.last() {
            return leaf(p);
        }
        match self.view {
            View::All => t("allFilesTitle"),
            View::Untagged => t("untaggedTitle"),
            View::Tag(i) => self
                .library
                .tags
                .get(i)
                .map(|v| tr(&v.name))
                .unwrap_or_default(),
            View::Map(i) => self
                .library
                .mappings
                .get(i)
                .map(|p| leaf(p))
                .unwrap_or_default(),
            View::Search => t("searchTitle"),
            _ => String::new(),
        }
    }
    fn command(&mut self, ctx: &Context, n: u32) {
        if self.transfer.is_some() && !matches!(n, 1..=3) {
            if n == 11 {
                self.notify("请先停止传输，等待当前项目完成后再退出");
            }
            return;
        }
        if let Some(sheet) = self.organize.as_ref() {
            if sheet.busy() {
                if n == 11 {
                    self.notify("请先停止整理，等待当前项目完成后再退出");
                }
                return;
            }
            if n == 9 || n == 2 {
                return;
            }
            if n == 10 {
                self.organize = None;
            }
        }
        match n {
            1..=3 => {
                let open = n == 2 || n == 1 && !self.show;
                self.toggle(open);
                if open {
                    self.grace = Instant::now() + Duration::from_secs(3);
                    if !self.sandbox {
                        platform::focus(self.hwnd)
                    }
                }
            }
            4 => {
                self.prefs.pinned = !self.prefs.pinned;
                self.toggle(true)
            }
            5..=7 => {
                self.prefs.edge = (n - 5) as usize;
                self.toggle(true)
            }
            8 => self.open_root(),
            9 => {
                self.toggle(true);
                self.organize_dialog()
            }
            10 => {
                self.toggle(true);
                self.settings = true;
                if !self.sandbox {
                    platform::focus(self.hwnd)
                }
            }
            11 => ctx.send_viewport_cmd(ViewportCommand::Close),
            _ => {}
        }
    }
    fn dimensions(&self, s: Rect) -> (Rect, Rect) {
        let w = s.width();
        let h = s.height();
        let pref = &self.prefs;
        let edge = pref.edge;
        let bw = pref.bubble[edge];
        let d = 1. - self.amount;
        if edge == 2 {
            let max = (w - 32.).max(240.);
            let width = if bw > 0. { bw.max(520.).min(max) } else { max };
            let high = (h - 176.).max(200.);
            let bh = if pref.top_h > 0. {
                pref.top_h.max(330.)
            } else {
                (high * 0.84).max(440.)
            }
            .min(high);
            (
                rect(16., 10. - 150. * d, w - 32., 134.),
                rect((w - width) / 2., 166., width, bh),
            )
        } else {
            let max = (w - 316.).max(240.);
            let bw = if bw > 0. {
                bw.max(460.).min(max)
            } else {
                max.min(916.)
            };
            (
                rect(
                    if edge == 0 {
                        14. - 300. * d
                    } else {
                        w - 280. + 300. * d
                    },
                    21.,
                    266.,
                    h - 42.,
                ),
                rect(
                    if edge == 0 { 298. } else { w - 298. - bw },
                    21.,
                    bw,
                    h - 42.,
                ),
            )
        }
    }
    fn resize(&mut self, ui: &mut Ui, r: Rect) {
        let e = self.prefs.edge;
        let mut edges = vec![(if e == 1 { r.left() } else { r.right() }, false)];
        if e == 2 {
            edges.push((r.left(), false));
            edges.push((r.bottom(), true))
        }
        for (i, (p, y)) in edges.into_iter().enumerate() {
            let a = if y {
                rect(r.left() + 10., p - 4., r.width() - 20., 8.)
            } else {
                rect(p - 4., r.top() + 10., 8., r.height() - 20.)
            };
            let h = ui
                .interact(a, Id::new(("resize", i)), Sense::click_and_drag())
                .on_hover_cursor(if y {
                    CursorIcon::ResizeVertical
                } else {
                    CursorIcon::ResizeHorizontal
                });
            if h.double_clicked() {
                if y {
                    self.prefs.top_h = 0.
                } else {
                    self.prefs.bubble[e] = 0.
                }
            }
            if h.dragged() {
                if y {
                    self.prefs.top_h = r.height() + h.drag_delta().y;
                } else {
                    let scale = if e == 2 {
                        if i == 0 {
                            2.
                        } else {
                            -2.
                        }
                    } else if e == 1 {
                        -1.
                    } else {
                        1.
                    };
                    self.prefs.bubble[e] = r.width() + scale * h.drag_delta().x;
                }
            }
        }
    }
    fn overlay(&mut self, ui: &mut Ui, s: Rect, r: Rect, pointer: Pos2) {
        if self.view == View::None {
            return;
        }
        let edge = self.prefs.edge;
        if theme::reduced() || (self.target - self.beak).abs() < 0.4 {
            self.beak = self.target
        } else {
            self.beak += (self.target - self.beak) * 0.24;
            ui.ctx().request_repaint();
        }
        bubble(ui.painter(), r, edge, self.beak);
        if self.view == View::Settings {
            self.settings_ui(ui, r);
            self.resize(ui, r);
            return;
        }
        let mut content = r;
        if self.view.search_results(&self.path) && !self.files.active() {
            let (offset, open) = self.notes.results(ui, r, &self.query);
            if open {
                self.select(View::Notes, 258.);
                return;
            }
            content.min.y += offset;
        }
        if self.view != View::Notes && r.width() >= 570. && !self.files.active() {
            let slot = rect(content.right() - 107., content.top() + 11., 54., 30.);
            let h = hit(ui, slot, "panel-theme");
            let pal = theme::get();
            let ink = ui.painter().literal();
            if h.hovered() {
                ink.rect_filled(slot, 9, pal.wash);
            }
            ink.circle_filled(slot.left_center() + vec2(10., 0.), 5., pal.accent);
            ink.text(
                slot.left_center() + vec2(20., 0.),
                Align2::LEFT_CENTER,
                "主题",
                font(12., true),
                pal.sub,
            );
            if h.clicked() {
                self.theme_menu = Some(slot)
            }
        }
        if self.view == View::Notes {
            match self.notes.ui(ui, r) {
                notes::Action::Close => self.close_panel(),
                notes::Action::Theme(anchor) => self.theme_menu = Some(anchor),
                notes::Action::None => {}
            }
        } else if self.view == View::Calendar {
            if self.calendar.ui(ui, r) {
                self.close_panel()
            }
        } else {
            let title = self.title();
            let progress = if !self.search.pending().is_empty() {
                Some("正在核对搜索结果…".to_owned())
            } else if self.search.busy() {
                Some(t("searchIndexing"))
            } else {
                None
            };
            let loading = progress.is_some();
            let status = progress.unwrap_or_else(|| {
                let mut label = t("searchIndexed").replace("{n}", &self.search.len().to_string());
                if self.search.truncated {
                    label.push_str(" · 已达索引上限");
                }
                label
            });
            let results = self.view.search_results(&self.path);
            let linked = matches!(self.view, View::Map(_)) || self.view == View::Search && !results;
            let folder_target = self.drop_folder.clone().or_else(|| {
                if !self.files.directory.blocked() && r.contains(pointer) {
                    self.folder().cloned()
                } else {
                    None
                }
            });
            self.files.drag_target(
                self.drop_tag.clone(),
                folder_target,
                self.dimensions(s).0.union(r),
                pointer,
            );
            self.files
                .configure(linked, self.prefs.subfolders, &self.query, &status, loading);
            if let Some(act) = self.files.ui(
                ui,
                content,
                &title,
                &self.items,
                &self.library,
                results,
                !self.path.is_empty(),
            ) {
                self.file_action(act);
            }
            self.files.overlay(ui, s);
        }
        if !self.files.active() {
            self.resize(ui, r);
        }
    }
}

fn leaf(p: &Path) -> String {
    p.file_name()
        .unwrap_or(p.as_os_str())
        .to_string_lossy()
        .into_owned()
}

#[cfg(test)]
mod prefs_tests {
    use super::*;

    fn read_settings(dir: &Path) -> Prefs {
        assert!(dir.join("settings.json").is_file());
        Prefs::load(dir, |_| panic!("unexpected recovery prompt"))
            .unwrap()
            .unwrap()
    }

    #[test]
    fn each_theme_persists_and_legacy_vault_options_are_unchanged() {
        library::tests::fixture(|dir| {
            let path = dir.join("settings.json");
            fs::write(
                &path,
                br#"{"copy":true,"watch":true,"pinned":true,"bubble":[815.0,701.0,550.0]}"#,
            )
            .unwrap();
            let mut prefs = read_settings(dir);
            assert_eq!(prefs.theme, 0);
            assert!(!prefs.reduce_motion && !prefs.click_only);
            for i in 0..4 {
                prefs.theme = i;
                prefs.reduce_motion = i % 2 == 1;
                prefs.click_only = i > 1;
                prefs.write(dir).unwrap();
                let restored = read_settings(dir);
                assert_eq!(prefs, restored);
                assert!(restored.copy && restored.watch && restored.pinned);
                assert_eq!(restored.bubble, [815., 701., 550.]);
            }
            prefs.theme = usize::MAX;
            prefs.validate();
            assert_eq!(prefs.theme, 0);
        })
    }

    #[test]
    fn panel_resize_writes_only_on_release_including_a_stationary_last_frame() {
        library::tests::fixture(|dir| {
            for edge in 0..3 {
                let root = dir.join(edge.to_string());
                fs::create_dir(&root).unwrap();
                let mut save = PrefsSave::default();
                let mut prefs = Prefs {
                    edge,
                    ..Prefs::default()
                };
                for i in 1..=120 {
                    let prev = prefs.clone();
                    prefs.bubble[edge] = 700. + i as f32;
                    if edge == 2 {
                        prefs.top_h = 500. + i as f32;
                    }
                    save.update(prev, &prefs, true, &root).unwrap();
                    assert!(!root.join("settings.json").exists());
                }
                save.update(prefs.clone(), &prefs, true, &root).unwrap();
                assert!(!root.join("settings.json").exists());
                save.update(prefs.clone(), &prefs, false, &root).unwrap();
                assert_eq!(read_settings(&root), prefs);
                // An idle frame and exit must not repeat the write.
                let path = root.join("settings.json");
                fs::write(&path, b"sentinel").unwrap();
                save.update(prefs.clone(), &prefs, false, &root).unwrap();
                save.flush(&prefs, &root).unwrap();
                assert_eq!(fs::read(&path).unwrap(), b"sentinel");
            }
        });
    }

    #[test]
    fn resize_never_defers_copy_or_watch_changes_and_double_click_reset() {
        library::tests::fixture(|dir| {
            let mut save = PrefsSave::default();
            let mut prefs = Prefs {
                bubble: [800., 0., 0.],
                ..Prefs::default()
            };
            save.update(Prefs::default(), &prefs, true, dir).unwrap();
            let prev = prefs.clone();
            prefs.copy = true;
            prefs.bubble[0] += 10.;
            save.update(prev, &prefs, true, dir).unwrap();
            assert_eq!(read_settings(dir), prefs);
            let prev = prefs.clone();
            prefs.watch = true;
            save.update(prev, &prefs, true, dir).unwrap();
            assert_eq!(read_settings(dir), prefs);
            let prev = prefs.clone();
            prefs.bubble[0] = 0.;
            save.update(prev, &prefs, false, dir).unwrap();
            assert_eq!(read_settings(dir), prefs);
        });
    }

    #[test]
    fn exit_flushes_an_unreleased_resize_and_retries_a_failed_release_once() {
        library::tests::fixture(|dir| {
            let mut save = PrefsSave::default();
            let mut prefs = Prefs {
                top_h: 640.,
                ..Prefs::default()
            };
            save.update(Prefs::default(), &prefs, true, dir).unwrap();
            save.flush(&prefs, dir).unwrap();
            assert_eq!(read_settings(dir), prefs);

            let blocked = dir.join("blocked");
            fs::create_dir_all(blocked.join("settings.json")).unwrap();
            let prev = prefs.clone();
            prefs.top_h = 720.;
            save.update(prev, &prefs, true, &blocked).unwrap();
            assert!(save.update(prefs.clone(), &prefs, false, &blocked).is_err());
            // No failure loop while the destination remains unavailable.
            save.update(prefs.clone(), &prefs, false, &blocked).unwrap();
            fs::remove_dir(blocked.join("settings.json")).unwrap();
            save.flush(&prefs, &blocked).unwrap();
            assert_eq!(read_settings(&blocked), prefs);
        });
    }

    #[test]
    fn login_waits_for_saved_settings_and_rolls_back_only_the_switch_on_system_error() {
        library::tests::fixture(|dir| {
            let mut state = PrefsSave::default();
            let mut prefs = Prefs {
                login: true,
                ..Prefs::default()
            };
            let mut system = false;
            state
                .change_login(false, &mut prefs, dir, |on| {
                    assert!(on && read_settings(dir).login);
                    system = on;
                    Ok(())
                })
                .unwrap();
            assert!(system && !state.failed());
            prefs.copy = true;
            prefs.login = false;
            let err = state
                .change_login(true, &mut prefs, dir, |on| {
                    assert!(!on && !read_settings(dir).login);
                    Err("registry denied".into())
                })
                .unwrap_err();
            assert!(err.contains("registry denied"));
            assert!(prefs.login && prefs.copy && !state.failed());
            assert_eq!(read_settings(dir), prefs);
        });
    }

    #[cfg(windows)]
    #[test]
    fn discarding_an_unsaved_login_change_never_touches_the_system() {
        use std::os::windows::fs::OpenOptionsExt;
        library::tests::fixture(|dir| {
            let mut state = PrefsSave::default();
            let mut prefs = Prefs::default();
            prefs.write(dir).unwrap();
            let lock = || {
                fs::File::options()
                    .read(true)
                    .share_mode(1)
                    .open(dir.join("settings.json"))
                    .unwrap()
            };
            let guard = lock();
            prefs.login = true;
            let err = state
                .change_login(false, &mut prefs, dir, |_| {
                    panic!("must not change Run key")
                })
                .unwrap_err();
            assert!(err.contains("开机启动未更改"));
            assert!(!prefs.login && state.failed());
            assert!(state.allow_exit(&prefs, dir, |_| true));
            drop(guard);
            assert!(!read_settings(dir).login);

            // Also cover a lock arriving between the first save and rollback.
            let mut guard = None;
            prefs.login = true;
            let err = state
                .change_login(false, &mut prefs, dir, |_| {
                    guard = Some(lock());
                    Err("registry denied".into())
                })
                .unwrap_err();
            assert!(err.contains("无法回写"));
            assert!(!prefs.login && state.failed());
            assert!(state.allow_exit(&prefs, dir, |_| true));
            drop(guard);
            assert_eq!(fs::read(dir.join(UNSAVED_PREFS)).unwrap(), b"0");
            let recovered = read_settings(dir);
            assert!(!recovered.login && !recovered.watch && recovered.copy);
            recovered.write(dir).unwrap();
            assert!(!dir.join(UNSAVED_PREFS).exists());
        });
    }

    #[cfg(windows)]
    #[test]
    fn locked_settings_pause_moves_across_restart_and_retry_before_exit() {
        use std::os::windows::fs::OpenOptionsExt;
        library::tests::fixture(|dir| {
            let mut state = PrefsSave::default();
            let moving = Prefs {
                watch: true,
                ..Prefs::default()
            };
            moving.write(dir).unwrap();
            let lock = || {
                fs::File::options()
                    .read(true)
                    .share_mode(1)
                    .open(dir.join("settings.json"))
                    .unwrap()
            };
            let stopped = Prefs {
                copy: true,
                ..Prefs::default()
            };
            let guard = lock();
            assert!(state.update(moving.clone(), &stopped, false, dir).is_err());
            assert!(state.failed());
            assert_eq!(read_settings(dir), stopped);
            assert!(!state.allow_exit(&stopped, dir, |msg| {
                assert!(msg.contains("关闭自动收纳"));
                false
            }));
            assert!(state.failed());
            drop(guard);
            state = PrefsSave::RetryAt(Instant::now());
            state.update(stopped.clone(), &stopped, false, dir).unwrap();
            assert!(!state.failed() && !dir.join(UNSAVED_PREFS).exists());
            assert_eq!(read_settings(dir), stopped);

            let guard = lock();
            assert!(state.update(stopped.clone(), &moving, false, dir).is_err());
            let mut resized = moving.clone();
            resized.bubble[0] = 800.;
            state.update(moving, &resized, true, dir).unwrap();
            assert!(state.failed());
            assert!(state.allow_exit(&resized, dir, |_| true));
            drop(guard);
            assert_eq!(read_settings(dir), stopped);
        });
    }

    #[test]
    fn first_launch_and_saved_copy_are_distinct_from_read_errors() {
        library::tests::fixture(|dir| {
            let unexpected = |_: &str| panic!("unexpected recovery prompt");
            assert!(!Prefs::load(dir, unexpected).unwrap().unwrap().copy);
            let saved = Prefs {
                copy: true,
                watch: true,
                ..Prefs::default()
            };
            saved.write(dir).unwrap();
            assert_eq!(Prefs::load(dir, unexpected).unwrap().unwrap(), saved);
            let other = dir.join("unreadable");
            fs::create_dir_all(other.join("settings.json")).unwrap();
            assert!(Prefs::load(&other, unexpected).is_err());
            assert!(other.join("settings.json").is_dir());
        });
    }

    #[test]
    fn missing_copy_requires_consent_even_when_watch_is_enabled() {
        library::tests::fixture(|dir| {
            let path = dir.join("settings.json");
            fs::write(&path, br#"{"copy":false,"watch":true}"#).unwrap();
            let explicit = Prefs::load(dir, |_| panic!()).unwrap().unwrap();
            assert!(explicit.watch && !explicit.copy);
            assert_eq!(explicit.width, Prefs::default().width);

            let incomplete = br#"{"watch":true}"#;
            fs::write(&path, incomplete).unwrap();
            assert!(Prefs::load(dir, |_| false).unwrap().is_none());
            assert_eq!(fs::read(&path).unwrap(), incomplete);
            let safe = Prefs::load(dir, |_| true).unwrap().unwrap();
            assert!(safe.copy && !safe.watch);
            assert_eq!(Prefs::load(dir, |_| panic!()).unwrap().unwrap(), safe);
            assert!(dir.read_dir().unwrap().flatten().any(|entry| {
                entry.path() != path && fs::read(entry.path()).unwrap() == incomplete
            }));
        });
    }

    #[test]
    fn corrupt_settings_need_consent_and_a_backup_before_recovery() {
        library::tests::fixture(|dir| {
            let path = dir.join("settings.json");
            let broken = br#"{"copy":true,"watch":"#;
            fs::write(&path, broken).unwrap();
            assert!(Prefs::load(dir, |_| false).unwrap().is_none());
            assert_eq!(fs::read(&path).unwrap(), broken);
            assert_eq!(dir.read_dir().unwrap().count(), 1);
            let restored = Prefs::load(dir, |_| true).unwrap().unwrap();
            assert!(restored.copy && !restored.watch);
            assert_eq!(Prefs::load(dir, |_| panic!()).unwrap().unwrap(), restored);
            let backup = dir
                .read_dir()
                .unwrap()
                .flatten()
                .find(|f| {
                    f.file_name()
                        .to_string_lossy()
                        .starts_with("settings-error-")
                })
                .unwrap();
            assert_eq!(fs::read(backup.path()).unwrap(), broken);
        });
    }

    #[test]
    fn recovery_never_overwrites_settings_replaced_during_the_prompt() {
        library::tests::fixture(|dir| {
            let path = dir.join("settings.json");
            fs::write(&path, b"broken").unwrap();
            let result = Prefs::load(dir, |_| {
                fs::write(&path, b"{}").unwrap();
                true
            });
            assert!(result.is_err());
            assert_eq!(fs::read(path).unwrap(), b"{}");
        });
    }
}
