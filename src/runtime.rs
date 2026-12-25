use super::*;
use std::sync::atomic::{AtomicBool, Ordering};

// A slow drive can hold one synchronous filesystem call even after cancellation.
// Keep one spare reader, and only the most recent request when both are busy.
#[derive(Default)]
pub(super) struct DirectoryReads {
    wanted: Option<PathBuf>,
    jobs: Vec<(std::sync::Arc<AtomicBool>, DirectoryReader)>,
}

impl DirectoryReads {
    pub(super) fn cancel(&mut self) {
        self.wanted = None;
        for (stop, _) in &self.jobs {
            stop.store(true, Ordering::Relaxed);
        }
    }

    pub(super) fn request(&mut self, path: PathBuf) {
        if self.wanted.as_ref() != Some(&path) {
            self.cancel();
            self.wanted = Some(path);
            self.start_if_ready();
        }
    }

    fn poll(&mut self) -> Option<(PathBuf, std::io::Result<library::DirectoryListing>)> {
        use std::sync::mpsc::TryRecvError;
        let mut ready = None;
        self.jobs.retain(|(stop, rx)| {
            let result = match rx.try_recv() {
                Ok(result) => result,
                Err(TryRecvError::Disconnected) => Err(std::io::Error::other("目录读取中断")),
                Err(TryRecvError::Empty) => return true,
            };
            if !stop.load(Ordering::Relaxed) {
                ready = Some(result);
            }
            false
        });
        if let Some(result) = ready {
            return Some((self.wanted.take()?, result));
        }
        self.start_if_ready();
        None
    }

    fn start_if_ready(&mut self) {
        let Some(path) = self.wanted.as_ref() else {
            return;
        };
        if self.jobs.len() < 2
            && self
                .jobs
                .iter()
                .all(|(stop, _)| stop.load(Ordering::Relaxed))
        {
            let (tx, rx) = std::sync::mpsc::channel();
            let stop = std::sync::Arc::new(AtomicBool::new(false));
            self.jobs.push((stop.clone(), rx));
            let path = path.clone();
            std::thread::spawn(move || {
                let _ = tx.send(library::list_dir(&path, || stop.load(Ordering::Relaxed)));
            });
        }
    }
}

impl Drop for DirectoryReads {
    fn drop(&mut self) {
        self.cancel();
    }
}

pub(super) type FileStats = HashMap<PathBuf, std::io::Result<fs::Metadata>>;

#[derive(Default)]
pub(super) struct MetadataRefresh {
    cursor: usize,
    search_cursor: usize,
    remaining: usize,
    pending: Option<std::sync::mpsc::Receiver<FileStats>>,
    discard: bool,
}

impl MetadataRefresh {
    pub(super) fn restart(&mut self, items: &[Item]) {
        self.discard_pending();
        self.cursor = 0;
        self.search_cursor = 0;
        self.remaining = items.len();
    }

    pub(super) fn discard_pending(&mut self) {
        // Keep the receiver until the worker finishes. Switching back to the
        // original vault must not resurrect its pre-switch reply.
        self.discard = self.pending.is_some();
    }

    fn batch(paths: &mut Vec<PathBuf>, items: &[Item], cursor: &mut usize, limit: usize) {
        if items.is_empty() {
            *cursor = 0;
            return;
        }
        let start = *cursor % items.len();
        let n = items.len().min(limit);
        paths.extend(
            items
                .iter()
                .cycle()
                .skip(start)
                .take(n)
                .map(|item| item.path.clone()),
        );
        *cursor = (start + n) % items.len();
    }

    // Check the viewport first. A startup/manual sweep walks the library
    // across frames even when the panel is closed. During search, continue
    // checking library rows whose type may no longer match the active filter.
    fn schedule(
        &mut self,
        library: &[Item],
        visible: &[PathBuf],
        search: Option<(&mut search::Search, &[Item])>,
        periodic: bool,
    ) {
        if self.pending.is_some() {
            return;
        }
        let mut paths = Vec::new();
        if periodic || self.remaining != 0 && self.cursor == 0 {
            paths.extend_from_slice(visible);
        }
        if let Some((search, results)) = search {
            paths.extend_from_slice(search.pending());
            if periodic {
                paths.extend(search.retry_paths());
                Self::batch(&mut paths, results, &mut self.search_cursor, 64);
            }
        }
        if self.remaining != 0 || periodic {
            let n = if self.remaining == 0 {
                64
            } else {
                self.remaining.min(64)
            };
            Self::batch(&mut paths, library, &mut self.cursor, n);
            self.remaining = self.remaining.min(library.len()).saturating_sub(n);
        }
        if paths.is_empty() {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        self.pending = Some(rx);
        std::thread::spawn(move || {
            let mut stats = HashMap::with_capacity(paths.len());
            for path in paths {
                stats.entry(path).or_insert_with_key(|p| p.metadata());
            }
            let _ = tx.send(stats);
        });
    }

    fn poll(&mut self) -> Option<FileStats> {
        let result = self.pending.as_ref()?.try_recv();
        if matches!(result, Err(std::sync::mpsc::TryRecvError::Empty)) {
            return None;
        }
        self.pending = None;
        if std::mem::take(&mut self.discard) {
            return None;
        }
        result.ok()
    }
}

pub(super) fn update_metadata(items: &mut [Item], stats: &FileStats) -> bool {
    let mut changed = false;
    for item in items {
        if let Some(Ok(meta)) = stats.get(&item.path) {
            let before = (item.size, item.modified, item.is_dir);
            item.update(meta);
            changed |= before != (item.size, item.modified, item.is_dir);
        }
    }
    changed
}

pub(super) fn toward_panel(edge: usize, velocity: Vec2) -> bool {
    match edge {
        1 => velocity.x < -60.,
        2 => velocity.y > 60.,
        _ => velocity.x > 60.,
    }
}

// The drawer and panel are physically separated. Only bridge the facing
// edges; the empty remainder of the drawer is a dismissal target.
fn in_panel_route(edge: usize, drawer: Rect, panel: Rect, p: Pos2) -> bool {
    let bridge = match edge {
        1 => Rect::from_min_max(
            pos2(panel.right(), panel.top()),
            pos2(drawer.left() + 11., panel.bottom()),
        ),
        2 => Rect::from_min_max(
            pos2(panel.left(), drawer.bottom()),
            pos2(panel.right(), panel.top()),
        ),
        _ => Rect::from_min_max(
            pos2(drawer.right() - 11., panel.top()),
            pos2(panel.left(), panel.bottom()),
        ),
    };
    panel.expand(5.).contains(p) || bridge.expand(3.).contains(p)
}
fn unavailable_cursor(visible: bool, last: Option<Pos2>) -> Pos2 {
    last.filter(|_| visible).unwrap_or(pos2(-10000., -10000.))
}

fn preview_due(left: &mut Option<Instant>, now: Instant, keep: bool, delay: Duration) -> bool {
    if keep {
        *left = None;
        return false;
    }
    now.saturating_duration_since(*left.get_or_insert(now)) >= delay
}

#[path = "visual_cases.rs"]
mod visual_cases;
use visual_cases::CASES;

impl App {
    fn capture(&mut self, ctx: &Context) {
        let Some(shot) = &mut self.shot else { return };
        let event = ctx.input(|i| {
            i.events.iter().find_map(|e| match e {
                Event::Screenshot { image, .. } => Some(image.clone()),
                _ => None,
            })
        });
        if let Some(img) = event {
            let [w, h] = img.size;
            let bytes: Vec<u8> = img
                .pixels
                .iter()
                .flat_map(|p| {
                    let [r, g, b, a] = p.to_array();
                    let mix = |v: u8, bg: u8| {
                        v.saturating_add(((255 - a as u32) * bg as u32 / 255) as u8)
                    };
                    [mix(r, 16), mix(g, 17), mix(b, 21), 255]
                })
                .collect();
            let correct = match shot.stage {
                0 => self.view == View::None && self.prefs.pinned,
                1 => self.view == View::All,
                2 | 7 => self.view == View::Calendar,
                3 => self.view == View::Settings,
                27 => self.settings,
                4 | 5 => self.view == View::All,
                6 => !self.show,
                8 => self.view == View::Search && !self.items.is_empty(),
                9 => self.editor.is_some(),
                14..=16 => self.view == View::All,
                17 => self.view == View::None && self.show,
                18 => {
                    self.view == View::All
                        && self.files.web_ready()
                        && self.tag_counts.as_ref().is_some_and(|counts| {
                            counts.len() == 1 && counts.get(&self.library.tags[1].name) == Some(&1)
                        })
                }
                19 => self.files.active(),
                20 => self
                    .recycling
                    .as_ref()
                    .is_some_and(|draft| draft.paths.len() == 1 && preview::html(&draft.paths[0])),
                21 => {
                    self.recycling.is_none()
                        && self
                            .library
                            .items
                            .iter()
                            .any(|i| i.tag == self.library.tags[4].name && i.path.is_file())
                }
                22 => {
                    self.library.items.is_empty()
                        && self.dir.join("重要/山谷旅行.html").is_file()
                        && !self.library.root.join("山谷旅行.html").exists()
                }
                23 => {
                    self.library.root.join("子目录/用户使用指南.txt").is_file()
                        && !self.library.root.join("用户使用指南.txt").exists()
                }
                30 | 32 => {
                    let name = if shot.stage == 30 {
                        "内部拖动.txt"
                    } else {
                        "外部拖动.txt"
                    };
                    self.view == View::Map(0)
                        && self
                            .items
                            .iter()
                            .any(|item| item.path.ends_with("子文件夹"))
                        && self.files.dragging() == (shot.stage == 30)
                        && self.library.root.join(name).is_file()
                        && !self.dir.join("悬停测试/重要/子文件夹").join(name).exists()
                }
                31 => {
                    !self.library.root.join("内部拖动.txt").exists()
                        && self
                            .dir
                            .join("悬停测试/重要/子文件夹/内部拖动.txt")
                            .is_file()
                }
                33 => {
                    !self.library.root.join("外部拖动.txt").exists()
                        && self
                            .dir
                            .join("悬停测试/重要/子文件夹/外部拖动.txt")
                            .is_file()
                }
                36 => {
                    self.view == View::Map(0)
                        && self
                            .library
                            .file_colors()
                            .values()
                            .any(|color| *color == library::FileColor::Red)
                        && self
                            .library
                            .file_colors()
                            .values()
                            .any(|color| *color == library::FileColor::Blue)
                        && self
                            .items
                            .iter()
                            .filter(|item| self.library.file_colors().contains_key(&item.path))
                            .count()
                            == 2
                }
                34 | 35 => {
                    let root = self.dir.join("悬停测试/重要");
                    let (parent, name) = if shot.stage == 34 {
                        (root, "项目素材")
                    } else {
                        (root.join("子文件夹"), "子目录备份")
                    };
                    let folder = parent.join(name);
                    self.new_folder.is_none()
                        && folder.is_dir()
                        && self.items.iter().any(|item| item.path == folder)
                }
                28 | 29 => {
                    self.view == View::All
                        && self.items.len() == 1
                        && self.files.web_blank_ready()
                        && self.files.active() == (shot.stage == 29)
                }
                37..=40 => {
                    self.view == View::Notes
                        && self.notes.count() > 0
                        && self.theme_menu.is_none()
                        && theme::index() == shot.stage - 37
                }
                41 => self.view == View::Notes && !self.notes.editing(),
                42 => self.view == View::Notes && self.notes.editing(),
                43 => {
                    self.view == View::Notes
                        && !self.notes.editing()
                        && notes::Notes::load(&self.dir).count() == 1
                }
                24 => self.editor.as_ref().is_some_and(|e| e.name == "稿件"),
                25 => self.tag_scan.as_ref().is_some_and(|review| {
                    let plan = &review.plan;
                    plan.files == 15
                        && plan.changes.len() == 7
                        && plan.selected() == 6
                        && !plan.changes[0].selected
                }),
                26 => {
                    self.tag_scan.is_none()
                        && self
                            .library
                            .items
                            .iter()
                            .filter(|i| i.tag == "稿件")
                            .count()
                            == 4
                        && self.library.scan_tags().changes.len() == 1
                        && self
                            .library
                            .items
                            .iter()
                            .any(|i| i.tag == "待处理" && i.path.ends_with("新格式.demo"))
                }
                10..=13 => self
                    .organize
                    .as_ref()
                    .is_some_and(|s| s.check_stage(shot.stage)),
                _ => false,
            };
            use std::io::Write;
            let mut out = std::fs::OpenOptions::new()
                .append(true)
                .create(true)
                .open(shot.folder.join("events.txt"))
                .unwrap();
            writeln!(
                out,
                "{} {} {:?} pass={} {}x{} items={} frames={} elapsed_ms={}",
                CASES[shot.stage],
                if correct { "OK" } else { "FAIL" },
                self.view,
                platform::passthrough(self.hwnd),
                w,
                h,
                self.items.len(),
                shot.count,
                shot.stage_start.elapsed().as_millis()
            )
            .unwrap();
            let name = shot.folder.join(format!("{}.png", CASES[shot.stage]));
            image::save_buffer(name, &bytes, w as u32, h as u32, image::ColorType::Rgba8)
                .expect("screenshot");
            shot.stage += 1;
            shot.stage_start = Instant::now();
            shot.count = 0;
        }
        if shot.stage >= CASES.len() || shot.start.elapsed().as_secs() > 180 {
            ctx.send_viewport_cmd(ViewportCommand::Close);
            return;
        }
        let n = shot.stage;
        if shot.count == 0 {
            // Scene fixtures replace the library directly, bypassing App::refresh.
            self.tag_counts = None;
            self.prefs.edge = match n {
                4 => 1,
                5 => 2,
                _ => 0,
            };
            self.show = n != 6;
            self.amount = if self.show { 1. } else { 0. };
            self.anim_from = self.amount;
            self.settings = n == 27;
            if n == 41 {
                self.notes = notes::Notes::load(&self.dir);
                self.view = View::None;
                self.hover = None;
                self.prefs.theme = 0;
            }
            if (37..=40).contains(&n) {
                // Keep the independent theme captures free of the preceding file operation's toast.
                self.info = None;
                if n == 37 {
                    self.prefs.theme = 0;
                }
                self.notes.seed_demo();
                self.view = View::Notes;
                self.beak = 255.;
                self.target = 255.;
                self.preview_left = None;
                self.files.hide();
            }
            if n <= 14 {
                self.view = View::None;
            }
            self.query.clear();
            if n == 14 {
                self.organize = None;
                self.hover = None;
                self.preview_left = None;
            }
            if n == 1 || n == 4 {
                samples(&mut self.library);
            } else if n == 2 {
                self.library.items.clear();
            }
            if n == 30 {
                let mapped = self.dir.join("悬停测试/重要");
                fs::create_dir_all(mapped.join("子文件夹")).unwrap();
                self.library.mappings = vec![mapped];
                let source = self.library.root.join("内部拖动.txt");
                fs::write(&source, "inside drag").unwrap();
                self.view = View::All;
                self.items = vec![Item::from_path(&source)];
                self.path.clear();
                self.files.hide();
            }
            if n == 32 {
                fs::write(self.library.root.join("外部拖动.txt"), "outside drag").unwrap();
                self.view = View::None;
                self.items.clear();
                self.path.clear();
                self.directory.cancel();
                self.listed = None;
                self.files.hide();
            }
            if n == 36 {
                // Reload the persisted sample library before editing colors.
                // Earlier stages use temporary in-memory data to render previews.
                let mut library = Library::load_in(&self.dir, &self.library.root, self.sandbox);
                let parent = library.root.join("颜色测试");
                fs::create_dir(&parent).unwrap();
                library.mappings = vec![parent.clone()];
                let mut entries = Vec::new();
                for (name, color) in [
                    ("红色样例.txt", library::FileColor::Red),
                    ("蓝色样例.txt", library::FileColor::Blue),
                ] {
                    let path = parent.join(name);
                    fs::write(&path, "color fixture").unwrap();
                    library
                        .set_file_colors(std::slice::from_ref(&path), Some(color))
                        .unwrap();
                    entries.push(Item::from_path(&path));
                }
                self.directory.cancel();
                self.listed = None;
                self.path.clear();
                self.view = View::Map(0);
                self.items = entries;
                self.files.hide();
                self.library = library;
            }
            if n == 34 || n == 35 {
                self.view = View::Map(0);
                self.path.clear();
                if n == 35 {
                    self.path.push(self.dir.join("悬停测试/重要/子文件夹"));
                }
                self.directory.cancel();
                self.listed = None;
                self.files.hide();
            }
            if n == 28 {
                let path = self.library.root.join("空白静态预览.html");
                fs::write(&path, "<!doctype html><body><script>document.body.textContent='interactive app'</script>").unwrap();
                // This one-card preview is display-only. Subsequent drag fixtures
                // journal the live index, which must retain the earlier tag scan.
                self.view = View::All;
                self.items = vec![Item::from_path(&path)];
                self.files.hide();
            }
            if n == 24 {
                samples(&mut self.library);
                let path = self.library.root.join("新格式.demo");
                fs::write(&path, "sample").unwrap();
                let mut item = Item::from_path(&path);
                item.tag = "重要工作".into();
                self.library.items.push(item);
                self.view = View::All;
                self.items = self.library.items.clone();
                self.files.hide();
                self.editor = Some(Editor {
                    name: "稿件".into(),
                    ext: "*.TXT".into(),
                    color: [236, 72, 153],
                    ..Default::default()
                });
            }
            if n == 23 {
                let folder = self.library.root.join("子目录");
                fs::create_dir(&folder).unwrap();
                let mut file = Item::from_path(&self.library.root.join("用户使用指南.txt"));
                file.modified = 2000000000;
                self.library.items = vec![Item::from_path(&folder), file];
                self.items = self.library.items.clone();
                self.files.hide();
                self.view = View::All;
            }
            if n == 18 {
                samples(&mut self.library);
                self.library.items.retain(|i| preview::html(&i.path));
                let dir = self.dir.join("重要");
                fs::create_dir(&dir).unwrap();
                self.library.mappings.push(dir);
                self.view = View::All;
                self.items = self.library.items.clone();
                self.files.hide();
            }
            if n == 7 {
                self.calendar.demo()
            }
            if n == 10 {
                // Isolated --check-ui directory, never either live desktop.
                self.editor = None;
                self.library.items.clear();
                for desktop in ["Desktop", "PublicDesktop"] {
                    fs::create_dir(self.dir.join(desktop)).unwrap();
                }
                for name in [
                    "Desktop/demo.txt",
                    "Desktop/changed.txt",
                    "Desktop/.keep",
                    "PublicDesktop/Player.lnk",
                    "PublicDesktop/Guide.jpg",
                ] {
                    fs::write(self.dir.join(name), b"tuck-in demo").unwrap();
                }
            }
            if n == 12 {
                fs::rename(
                    self.dir.join("Desktop/changed.txt"),
                    self.dir.join("changed-after-preview.txt"),
                )
                .unwrap();
            }
            if n == 9 {
                self.editor = Some(Editor {
                    color: [99, 102, 241],
                    first: true,
                    ..Default::default()
                });
            }
        }
        let frames = match n {
            1 | 27 => 80,
            10..=13 => 24,
            14..=17 => 36,
            _ => 12,
        };
        if shot.count == frames
            && shot.stage_start.elapsed() < Duration::from_secs(12)
            && ((n == 18 && !self.files.web_ready()) || (n == 28 && !self.files.web_blank_ready()))
        {
            ctx.request_repaint_after(Duration::from_millis(50));
            return;
        }
        if matches!(n, 30 | 32)
            && shot.count == frames
            && (self.view != View::Map(0) || self.items.is_empty())
            && shot.stage_start.elapsed() < Duration::from_secs(4)
        {
            ctx.request_repaint_after(Duration::from_millis(15));
            return;
        }
        if matches!(n, 34 | 35)
            && shot.count == frames
            && self.directory.wanted.is_some()
            && shot.stage_start.elapsed() < Duration::from_secs(4)
        {
            ctx.request_repaint_after(Duration::from_millis(15));
            return;
        }
        if shot.count == frames
            && (self.transfer.is_some() || self.organize.as_ref().is_some_and(|s| s.busy()))
        {
            ctx.request_repaint();
            return;
        }
        if n == 17
            && shot.count == frames
            && self.view != View::None
            && self
                .preview_left
                .is_some_and(|t| t.elapsed() < Duration::from_millis(550))
        {
            ctx.request_repaint();
            return;
        }
        if shot.count == frames {
            ctx.send_viewport_cmd(ViewportCommand::Screenshot);
        }
        shot.count += 1;
        if n == 4 {
            self.select(View::All, 132.)
        }
        if n == 7 {
            self.select(View::Calendar, 214.)
        }
        if n == 5 {
            self.select(View::All, 80.)
        }
        ctx.request_repaint();
    }
    fn apply_prefs(&mut self, prev: Prefs, ctx: &Context) {
        self.prefs.validate();
        if self.shot.is_some() || (self.prefs == prev && self.prefs_save == PrefsSave::Saved) {
            return;
        }
        if prev.calendar && !self.prefs.calendar {
            self.calendar.cancel_test();
        }
        let reset_watch = prev.watch != self.prefs.watch || prev.skip != self.prefs.skip;
        let retrying = self.prefs_save.failed();
        if prev.shortcut != self.prefs.shortcut {
            if let Some(t) = self.tray.as_mut() {
                if !t.hotkey(self.prefs.shortcut) {
                    self.notify("Alt + Space 注册失败");
                    self.prefs.shortcut = false
                }
            }
        }
        if (!self.prefs.calendar && self.view == View::Calendar) || prev.edge != self.prefs.edge {
            self.close_panel();
        }
        // A release frame can have no delta, or the handle may no longer
        // be drawn. Use the global button state rather than the hover area.
        let down = ctx.input(|i| i.pointer.primary_down());
        let login_changed = prev.login != self.prefs.login && !self.sandbox;
        let saved = if login_changed {
            self.prefs_save.change_login(
                prev.login,
                &mut self.prefs,
                &self.dir,
                platform::autostart,
            )
        } else {
            self.prefs_save
                .update(prev, &self.prefs, down, &self.dir)
                .map_err(|e| e.to_string())
        };
        if self.prefs_save.failed() {
            self.watch.reset();
            if let Err(e) = saved {
                if !retrying || login_changed {
                    self.notify(format!("设置未保存，自动收纳已暂停。{e}"));
                }
            }
            return;
        }
        if reset_watch || retrying {
            self.watch.reset();
            self.watch_tick();
        }
        match saved {
            Err(e) => self.notify(e),
            Ok(()) if retrying => self.notify("设置已保存"),
            _ => {}
        }
    }
    fn escape(&mut self, ctx: &Context) {
        if let Some(job) = &self.transfer {
            if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
                job.stop();
            }
            if ctx.input(|i| i.viewport().close_requested()) {
                ctx.send_viewport_cmd(ViewportCommand::CancelClose);
                self.notify("请先停止传输，等待当前项目完成后再退出");
            }
            return;
        }
        if self.new_folder.is_some() {
            if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
                self.new_folder = None;
            }
            return;
        }
        if self.tag_scan.is_some() {
            if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
                self.tag_scan = None;
            }
            return;
        }
        if self.recycling.is_some() {
            if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
                self.recycling = None;
            }
            return;
        }
        if self.organize.is_some() {
            if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape))
                && self.organize.as_mut().is_some_and(|s| s.escape())
            {
                self.organize = None;
            }
            if self.organize.as_ref().is_some_and(|s| s.busy())
                && ctx.input(|i| i.viewport().close_requested())
            {
                ctx.send_viewport_cmd(ViewportCommand::CancelClose);
                self.notify("请先停止整理，等待当前项目完成后再退出");
            }
            return;
        }
        if self.files.active() {
            return;
        }
        if self.theme_menu.is_some() {
            if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
                self.theme_menu = None;
            }
            return;
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            if !self.settings && self.view == View::Notes && self.notes.escape() {
                return;
            }
            if self.editor.take().is_some() {
                return;
            }
            if self.settings {
                self.settings = false
            } else if self.view != View::None || !self.query.is_empty() {
                self.close_panel();
            } else {
                self.toggle(false)
            }
        }
        if !self.settings
            && !(self.view == View::Notes && self.notes.editing())
            && ctx.input_mut(|i| {
                i.consume_key(Modifiers::CTRL, Key::K)
                    || self.view != View::Notes && i.consume_key(Modifiers::CTRL, Key::F)
            })
        {
            self.toggle(true);
            self.focus_search = true;
        }
    }
    fn pointer(&mut self, ctx: &Context) -> Pos2 {
        let Some(p) = platform::try_cursor() else {
            // Do not synthesize a move to the screen corner on a locked or private desktop.
            return ctx.input(|i| unavailable_cursor(self.show, i.pointer.hover_pos()));
        };
        let scale = ctx.pixels_per_point();
        if !self.show && self.shot.is_none() {
            let mon = platform::monitor(self.prefs.active_monitor);
            if (mon.left, mon.top, mon.right, mon.bottom)
                != (
                    self.work.left,
                    self.work.top,
                    self.work.right,
                    self.work.bottom,
                )
            {
                self.work = mon;
                platform::place(self.hwnd, mon);
            }
        }
        pos2(
            (p.x - self.work.left) as f32 / scale,
            (p.y - self.work.top) as f32 / scale,
        )
    }
    fn process_edges(&mut self, s: Rect, mouse: Pos2, inside: bool, interacting: bool) {
        let now = Instant::now();
        if self.show {
            if self.prefs.pinned || inside || interacting || now < self.grace {
                self.left = None
            } else {
                let d = match self.prefs.edge {
                    0 => mouse.x - 284.,
                    1 => s.width() - 284. - mouse.x,
                    _ => mouse.y - 144.,
                };
                let ms = if d > 52. && self.view == View::None {
                    self.prefs.hide.min(80)
                } else {
                    self.prefs.hide
                };
                let start = self.left.get_or_insert(now);
                if start.elapsed().as_millis() >= ms as u128 {
                    self.toggle(false)
                }
            }
        } else if self.prefs.popup && in_zone(mouse, s, &self.prefs) {
            let start = self.entered.get_or_insert(now);
            if start.elapsed().as_millis() >= self.prefs.delay as u128
                && platform::allowed(self.prefs.scope)
            {
                self.toggle(true)
            }
        } else {
            self.entered = None
        }
    }
    fn check_data(&mut self) {
        self.poll_transfer();
        self.poll_watch();
        if let Some((folder, result)) = self.directory.poll() {
            if self.folder() == Some(&folder) {
                self.items = self.files.directory.accept(result);
            }
        }
        if self.search.poll() && self.view.search_results(&self.path) {
            self.refresh()
        }
        let periodic = self.last_poll.elapsed().as_secs() >= 1 && self.shot.is_none();
        if periodic {
            self.last_poll = Instant::now();
            self.watch_tick();
        }
        if self.transfer.is_some() || self.files.active() {
            return;
        }
        let active = self.show
            && !matches!(
                self.view,
                View::None | View::Calendar | View::Notes | View::Settings
            );
        let folder = self.folder().is_some();
        if active && folder && periodic {
            self.refresh();
        }
        let listing = active && !folder;
        let searching = listing && self.view == View::Search;
        if let Some(stats) = self.metadata.poll() {
            let updated = update_metadata(&mut self.library.items, &stats);
            let results_updated = searching && self.search.refresh_cached(&stats);
            if listing && (updated || results_updated) {
                self.refresh();
            }
        }
        self.metadata.schedule(
            &self.library.items,
            if listing {
                &self.files.visible_paths
            } else {
                &[]
            },
            searching.then_some((&mut self.search, self.items.as_slice())),
            periodic && listing,
        );
    }
    fn handle_drop(&mut self, ctx: &Context, panel: bool) {
        let drops = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .filter_map(|f| f.path.clone())
                .collect::<Vec<_>>()
        });
        if drops.is_empty() {
            return;
        }
        if let Some(tag) = self.drop_tag.clone() {
            self.file_action(files::Action::Tag(drops, tag));
            return;
        }
        if panel && self.files.directory.blocked() {
            self.notify("请在文件夹加载成功后重新拖入");
            return;
        }
        let dir = if panel {
            if self.amount <= 0.92 {
                return;
            }
            match &self.files.panel_drop {
                files::PanelDrop::Blocked => return,
                files::PanelDrop::Folder(path) => Some(path.clone()),
                files::PanelDrop::Blank => self.folder().cloned(),
            }
        } else {
            self.drop_folder.clone()
        };
        if let Some(dir) = dir {
            self.file_action(files::Action::Move(drops, dir));
            return;
        }
        if matches!(self.view, View::Notes | View::Settings) {
            return;
        }
        let target = match self.view {
            View::Tag(i) => self.library.tags.get(i).map(|tag| tag.name.clone()),
            _ => None,
        };
        if self.prefs.copy {
            match organize::Operation::top_level(drops) {
                Ok(paths) => self.collect_paths(paths, target),
                Err(e) => self.notify(e),
            }
            return;
        }
        let msg = format!(
            "将 {} 个项目移动至 {}。移动后可右键还原。继续吗？",
            drops.len(),
            self.library.root.display()
        );
        match organize::Operation::confirmed_drop(&drops, target, self.prefs.subfolders, || {
            self.confirm("移动到收纳箱", msg)
        }) {
            Ok(Some(op)) => self.start_transfer(drops, op),
            Ok(None) => {}
            Err(e) => self.notify(e),
        }
    }
    fn paint(&mut self, ctx: &Context, ui: &mut Ui, s: Rect, p: Pos2) {
        let editing_note = self.view == View::Notes && self.notes.editing();
        // A complete tap can arrive in a single GPUI frame. Only an already
        // visible popup may consume that frame's outside press.
        let theme_popup = self.theme_menu;
        let dialog = theme_popup.is_some()
            || self.tag_scan.is_some()
            || self.settings
            || self.editor.is_some()
            || self.organize.is_some()
            || self.recycling.is_some()
            || self.new_folder.is_some();
        let (drawer, bub) = self.dimensions(s);
        // A transfer owns the library, not the entire Windows desktop.
        let modal = dialog || self.transfer.is_some();
        let mut input = dialog || self.files.active();
        let mut inside = input || editing_note;
        let mut commands = 0..0;
        if self.amount > 0.001 {
            let mut child = ui.new_child(UiBuilder::new().id_salt("primary").max_rect(s));
            if modal {
                child.disable();
                child.set_opacity(1.);
            }
            child.set_opacity(self.amount);
            self.drawer(&mut child, drawer, p);
            input |= drawer.expand(2.).contains(p);
            inside |= drawer.expand(12.).contains(p);
            if self.view != View::None && self.amount > 0.92 {
                commands.start = child.painter().shape_count();
                self.overlay(&mut child, s, bub, p);
                commands.end = child.painter().shape_count();
                let route = in_panel_route(self.prefs.edge, drawer, bub, p);
                input |= route || self.files.active();
                inside |= route || self.files.active();
                if self.shot.as_ref().is_none_or(|s| s.stage >= 14) {
                    let editing = ctx.memory(|m| m.any_popup_open())
                        || (ctx.input(|i| i.focused) && ctx.wants_keyboard_input());
                    let dragging = ctx.is_using_pointer()
                        || ctx.input(|i| i.pointer.any_down() || !i.raw.hovered_files.is_empty());
                    let heading = drawer.contains(p)
                        && toward_panel(self.prefs.edge, ctx.input(|i| i.pointer.velocity()));
                    let keep = modal
                        || editing_note
                        || self.shot.as_ref().is_some_and(|s| s.stage >= 36)
                        || route
                        || self.hover.is_some()
                        || self.files.active()
                        || editing
                        || dragging
                        || heading;
                    let delay = Duration::from_millis(u64::from(self.prefs.hide));
                    if preview_due(&mut self.preview_left, Instant::now(), keep, delay) {
                        self.close_panel();
                    } else if self.preview_left.is_some() {
                        ctx.request_repaint_after(Duration::from_millis(15));
                    }
                }
            }
            if !modal
                && self.transfer.is_none()
                && self.new_folder.is_none()
                && !self.files.active()
                && (drawer.contains(p)
                    || !matches!(
                        self.view,
                        View::None | View::Notes | View::Calendar | View::Settings
                    ) && bub.contains(p))
            {
                self.handle_drop(
                    ctx,
                    !matches!(
                        self.view,
                        View::None | View::Calendar | View::Notes | View::Settings
                    ) && bub.contains(p),
                );
            }
        }
        self.motion.track(commands, &self.view);
        if let Some(anchor) = theme_popup {
            if theme::popup(ui, s, anchor, &mut self.prefs.theme) {
                self.theme_menu = None;
                ctx.request_repaint()
            }
        } else if self.theme_menu.is_some() {
            ctx.request_repaint()
        }
        self.confirm_recycle(ctx);
        self.new_folder_ui(ctx);
        if self.prefs.hint && self.amount < 0.999 {
            let pill = match self.prefs.edge {
                1 => rect(s.right() - 4., s.center().y - 46., 4., 92.),
                2 => rect(s.center().x - 48., 0., 96., 4.),
                _ => rect(0., s.center().y - 46., 4., 92.),
            };
            ui.painter().rect_filled(
                pill,
                3,
                Color32::from_rgba_unmultiplied(235, 235, 235, (92. * (1. - self.amount)) as u8),
            );
        }
        if self.settings {
            let mut child = ui.new_child(UiBuilder::new().id_salt("settings-layer").max_rect(s));
            if self.editor.is_some() || self.tag_scan.is_some() {
                child.disable();
                child.set_opacity(1.);
            }
            self.settings_ui(&mut child, s)
        }
        if self.organize.is_some() {
            self.organize_ui(ui, s)
        }
        if self.editor.is_some() {
            self.editor_ui(ui, s)
        }
        if self.tag_scan.is_some() {
            self.tag_scan_ui(ui, s);
        }
        let mut reminding = false;
        if self.prefs.calendar {
            if let Some((toast, view)) = self.calendar.reminder(ui, s, modal) {
                reminding = true;
                input |= toast.contains(p);
                inside |= toast.contains(p);
                if view {
                    self.toggle(true);
                    self.settings = false;
                    self.select(View::Calendar, 211.);
                    self.grace = Instant::now() + Duration::from_secs(3);
                }
            }
        }
        if let Some(job) = &self.transfer {
            let over = job.show(ui, s, p);
            input |= over;
            inside |= over;
        }
        if self
            .info
            .as_ref()
            .is_some_and(|(_, t)| t.elapsed().as_secs_f32() >= 3.6)
        {
            self.info = None;
        }
        let message = self.info.as_ref().map(|(msg, _)| msg.as_str()).or_else(|| {
            (self.show && !self.settings && self.prefs_save.failed())
                .then_some("设置未保存，自动收纳已暂停。正在重试…")
        });
        if let Some(msg) = message {
            let gal = ui.painter().layout(
                msg.to_owned(),
                font(12., false),
                gray(238),
                s.width().min(550.) - 40.,
            );
            let r = Rect::from_center_size(
                pos2(
                    s.center().x,
                    s.bottom() - if self.transfer.is_some() { 156. } else { 58. },
                ),
                gal.size() + vec2(32., 22.),
            );
            panel(ui.painter(), r, 13, gray(43), 52);
            ui.painter().galley(r.min + vec2(16., 11.), gal, gray(238));
        }
        let holding = ctx.input(|i| i.pointer.any_down()) || ctx.is_using_pointer();
        if self.shot.is_none() {
            inside |= in_zone(p, s, &self.prefs);
            self.process_edges(
                s,
                p,
                inside,
                holding
                    || (ctx.input(|i| i.focused) && ctx.wants_keyboard_input())
                    || ctx.memory(|m| m.any_popup_open()),
            );
            // Do not repaint a full-screen transparent surface for every unrelated
            // mouse movement. Keep the original wake policy for a moving monitor,
            // interactive reminders, edge dwell and all visible transitions.
            platform::wake_area(
                if self.show
                    || self.amount > 0.
                    || self.entered.is_some()
                    || reminding
                    || holding
                    || modal
                    || self.prefs.active_monitor
                {
                    Rect::EVERYTHING
                } else if self.prefs.popup {
                    let area = trigger(s, &self.prefs);
                    let to_px = |pos: Pos2| {
                        pos2(self.work.left as f32, self.work.top as f32)
                            + pos.to_vec2() * ctx.pixels_per_point()
                    };
                    Rect::from_min_max(to_px(area.min), to_px(area.max)).expand(1.)
                } else {
                    Rect::NOTHING
                },
            );
            let pass = !(input || holding);
            if self.pass != pass {
                ctx.send_viewport_cmd(ViewportCommand::MousePassthrough(pass));
                self.pass = pass;
            }
            if !self.show && self.amount <= 0.001 {
                ctx.memory_mut(|m| {
                    if let Some(id) = m.focused() {
                        m.surrender_focus(id)
                    }
                });
            }
            if platform::passthrough(self.hwnd) != pass {
                platform::toggle_input(self.hwnd, pass);
            }
        }
    }
}
impl App {
    // Feed the program's own event queue, never move the system pointer or type in other apps.
    pub(super) fn raw_input_hook(&mut self, ctx: &Context, raw: &mut RawInput) {
        if std::mem::take(&mut self.drag_finished) {
            // OLE runs a nested message loop and may consume the mouse-up.
            raw.events.insert(
                0,
                Event::PointerButton {
                    pos: Pos2::ZERO,
                    button: PointerButton::Primary,
                    pressed: false,
                    modifiers: Modifiers::NONE,
                },
            );
        }
        let Some(shot) = &self.shot else { return };
        raw.events.retain(|e| matches!(e, Event::Screenshot { .. }));
        raw.focused = true;
        let screen = raw.screen_rect.unwrap_or_else(|| ctx.screen_rect());
        let card = at(
            screen.center(),
            (screen.width() - 24.).clamp(324., 640.),
            (screen.height() - 24.).clamp(350., 584.),
        );
        // Exercise the real toolbar and menu (including a coalesced click)
        // rather than injecting the destination theme into preferences.
        if (38..=40).contains(&shot.stage) {
            let board = Rect::from_min_max(screen.min, screen.max.min(pos2(1280., 820.)));
            let (_, panel) = self.dimensions(board);
            let button = pos2(
                panel.right() - if panel.width() <= 790. { 225. } else { 233. },
                panel.top() + if panel.height() < 730. { 34. } else { 40. },
            );
            let pos = match shot.count {
                2 => button,
                6 => button + vec2(-68., 52. + (shot.stage - 37) as f32 * 43.),
                _ => {
                    raw.events.push(Event::PointerGone);
                    return;
                }
            };
            raw.events.push(Event::PointerMoved(pos));
            for pressed in [true, false] {
                raw.events.push(Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                });
            }
            return;
        }
        if shot.stage >= 41 {
            let key = |key, ctrl| Event::Key {
                key,
                pressed: true,
                repeat: false,
                modifiers: if ctrl {
                    Modifiers::CTRL
                } else {
                    Modifiers::NONE
                },
            };
            raw.events.push(Event::PointerMoved(pos2(102., 258.)));
            match (shot.stage, shot.count) {
                (42, 1) => raw.events.push(key(Key::N, false)),
                (42, 4) => raw.events.push(Event::Text("周四计划".into())),
                (42, 5) => raw.events.push(key(Key::Enter, false)),
                (42, 8) => raw.events.push(Event::Text("去海边看日出".into())),
                (43, 2) => raw.events.push(key(Key::Enter, true)),
                _ => {}
            }
            return;
        }
        if shot.stage >= 36 {
            raw.events.push(Event::PointerGone);
            return;
        }
        if matches!(shot.stage, 34 | 35) {
            let (_, panel) = self.dimensions(screen);
            let secondary = shot.stage == 35 && shot.count <= 3;
            let point = if shot.stage == 34 {
                let width = |text: &str| {
                    ctx.fonts(|fonts| {
                        fonts
                            .layout_no_wrap(tr(text), font(11.5, false), Color32::WHITE)
                            .size()
                            .x
                            + 20.
                    })
                };
                pos2(
                    panel.right()
                        - if panel.width() >= 570. { 117. } else { 55. }
                        - width("+ 添文件")
                        - width("新建文件夹") / 2.,
                    panel.top() + 26.,
                )
            } else {
                panel.center()
                    + if secondary {
                        Vec2::ZERO
                    } else {
                        vec2(40., 18.)
                    }
            };
            raw.events.push(Event::PointerMoved(point));
            if matches!(shot.count, 2 | 3) || shot.stage == 35 && matches!(shot.count, 5 | 6) {
                raw.events.push(Event::PointerButton {
                    pos: point,
                    button: if secondary {
                        PointerButton::Secondary
                    } else {
                        PointerButton::Primary
                    },
                    pressed: matches!(shot.count, 2 | 5),
                    modifiers: Modifiers::NONE,
                });
            }
            if shot.count == 8 {
                raw.events.push(Event::Text(
                    if shot.stage == 34 {
                        "项目素材"
                    } else {
                        "子目录备份"
                    }
                    .into(),
                ));
            }
            if matches!(shot.count, 9 | 10) {
                raw.events.push(Event::Key {
                    key: Key::Enter,
                    pressed: shot.count == 9,
                    repeat: false,
                    modifiers: Modifiers::NONE,
                });
            }
            return;
        }
        if (30..=33).contains(&shot.stage) {
            let frame = shot.count;
            let mapped = pos2(100., 696.);
            let gap = pos2(289., 696.);
            let card = pos2(369., 152.);
            let point = match (shot.stage, frame) {
                (30, 0..=4) => card,
                (30, 5) => card + vec2(24., 0.),
                (30 | 32, _) | (31 | 33, 0) => mapped,
                (31 | 33, 1) => gap,
                _ => card,
            };
            raw.events.push(Event::PointerMoved(point));
            if (shot.stage, frame) == (30, 4) || (shot.stage, frame) == (31, 5) {
                raw.events.push(Event::PointerButton {
                    pos: point,
                    button: PointerButton::Primary,
                    pressed: shot.stage == 30,
                    modifiers: Modifiers::NONE,
                });
            }
            let source = self.library.root.join("外部拖动.txt");
            raw.hovered_files.clear();
            if shot.stage == 32 || shot.stage == 33 && frame < 5 {
                raw.hovered_files.push(crate::scene::HoveredFile {
                    path: Some(source.clone()),
                });
            }
            if (shot.stage, frame) == (33, 5) {
                raw.dropped_files
                    .push(crate::scene::DroppedFile { path: Some(source) });
            }
            return;
        }
        if shot.stage >= 28 {
            let pos = pos2(395., 150.);
            raw.events.push(Event::PointerMoved(pos));
            if shot.stage == 29 {
                if matches!(shot.count, 2 | 3) {
                    raw.events.push(Event::PointerButton {
                        pos,
                        button: PointerButton::Primary,
                        pressed: shot.count == 2,
                        modifiers: Modifiers::NONE,
                    });
                }
                if matches!(shot.count, 6 | 7) {
                    raw.events.push(Event::Key {
                        key: Key::Space,
                        pressed: shot.count == 6,
                        repeat: false,
                        modifiers: Modifiers::NONE,
                    });
                }
            }
            return;
        }
        if shot.stage == 27 {
            // Scroll within the settings viewport, away from tag tooltips.
            let inset = (screen.width() - 48.).clamp(280., 820.) * 0.5 - 14.;
            raw.events
                .push(Event::PointerMoved(screen.center() + vec2(inset, 100.)));
            if shot.count == 3 {
                raw.events.push(Event::MouseWheel {
                    delta: vec2(0., -781.),
                    modifiers: Modifiers::NONE,
                });
            }
            return;
        }
        if shot.stage >= 24 {
            let scan = at(
                screen.center(),
                (screen.width() - 28.).min(632.),
                (screen.height() - 28.).min(540.),
            );
            let (pos, press) = match (shot.stage, shot.count) {
                (24, _) => return,
                (25, 0..=5) => (screen.center() + vec2(122., 118.), 3),
                (25, _) => (scan.left_top() + vec2(43., 161.), 8),
                _ => (scan.right_bottom() - vec2(84., 37.), 4),
            };
            raw.events.push(Event::PointerMoved(pos));
            if shot.count == press || shot.count == press + 1 {
                raw.events.push(Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed: shot.count == press,
                    modifiers: Modifiers::NONE,
                });
            }
            return;
        }
        if shot.stage >= 18 {
            let n = shot.stage;
            let f = shot.count;
            let p = match (n, f) {
                (21..=23, 6) => pos2(358., 172.),
                (23, 7..=9) => pos2(575., 150.),
                (21, 7..=9) => pos2(102., 477.),
                (22, 7..=9) => pos2(102., 660.),
                _ => pos2(395., 150.),
            };
            raw.events.push(Event::PointerMoved(p));
            if n == 19 && matches!(f, 3 | 4) || n >= 21 && matches!(f, 5 | 9) {
                raw.events.push(Event::PointerButton {
                    pos: p,
                    button: if n == 19 {
                        PointerButton::Secondary
                    } else {
                        PointerButton::Primary
                    },
                    pressed: f == 3 || f == 5,
                    modifiers: Modifiers::NONE,
                });
            }
            if (n == 20 || n == 21) && matches!(f, 1 | 2) || n == 20 && matches!(f, 6 | 7) {
                raw.events.push(Event::Key {
                    key: if f <= 2 { Key::Escape } else { Key::Delete },
                    pressed: f == 1 || f == 6,
                    repeat: false,
                    modifiers: Modifiers::NONE,
                });
            }
            return;
        }
        if shot.stage >= 14 {
            let p = match shot.stage {
                14 => pos2(100., 150.),
                15 => pos2(289., 150.),
                16 => pos2(430., 175.),
                _ => pos2(160., 48.),
            };
            raw.events.push(Event::PointerMoved(p));
            return;
        }
        let p = match shot.stage {
            1 => pos2(99., 150.),
            2 => pos2(102., 222.),
            3 => pos2(257., 41.),
            8 => pos2(85., 98.),
            10 => pos2(94., screen.bottom() - 54.),
            11 => card.center_top() + vec2(87., 90.),
            12 => card.right_bottom() - vec2(75., 29.),
            13 if shot.count < 9 => card.left_bottom() + vec2(75., -29.),
            13 => card.right_bottom() - vec2(75., 29.),
            _ => {
                raw.events.push(Event::PointerGone);
                return;
            }
        };
        let frame = if shot.stage == 13 && shot.count >= 9 {
            shot.count - 8
        } else {
            shot.count
        };
        if (2..=5).contains(&frame) {
            raw.events.push(Event::PointerMoved(p));
            if frame == 3 || frame == 4 {
                raw.events.push(Event::PointerButton {
                    pos: p,
                    button: PointerButton::Primary,
                    pressed: frame == 3,
                    modifiers: Modifiers::NONE,
                });
            }
        } else {
            raw.events.push(Event::PointerGone)
        }
        if shot.stage == 8 && frame == 6 {
            raw.events.push(Event::Text("指南".to_owned()));
        }
    }
    pub(super) fn on_exit(&mut self) {
        if self.shot.is_none() {
            if let Err(e) = self.prefs_save.flush(&self.prefs, &self.dir) {
                eprintln!("保存设置失败：{e}");
            }
        }
    }
    pub(super) fn update(&mut self, ctx: &Context) {
        let prev = self.prefs.clone();
        let cmd = platform::command();
        if cmd != 0 {
            self.command(ctx, cmd)
        }
        self.capture(ctx);
        theme::set(self.prefs.theme);
        theme::reduce(
            self.prefs.reduce_motion || platform::reduced_motion() || self.shot.is_some(),
        );
        self.escape(ctx);
        self.check_data();
        self.files.poll_previews(ctx);
        let lang = set_lang(self.prefs.lang);
        self.calendar.set_language(lang);
        let mouse = if self.shot.as_ref().is_some_and(|s| s.stage >= 14)
            || ctx.input(|i| !i.raw.dropped_files.is_empty())
        {
            ctx.input(|i| i.pointer.hover_pos().unwrap_or(Pos2::ZERO))
        } else {
            self.pointer(ctx)
        };
        let t = if theme::reduced() {
            1.
        } else {
            (self.anim_at.elapsed().as_secs_f32() / if self.show { 0.28 } else { 0.17 }).min(1.)
        };
        let to = if self.show { 1. } else { 0. };
        self.amount = self.anim_from + (to - self.anim_from) * easing(t, self.show);
        CentralPanel::default().frame(Frame::NONE).show(ctx, |ui| {
            let mut s = ui.max_rect();
            // Use the reference artboard when it fits. Never resize the system desktop.
            if self
                .shot
                .as_ref()
                .is_some_and(|shot| (37..=40).contains(&shot.stage))
            {
                s.max = s.max.min(pos2(1280., 820.));
            }
            self.paint(ctx, ui, s, mouse);
        });
        self.files.finish_previews(ctx);
        if prev.theme != self.prefs.theme || prev.reduce_motion != self.prefs.reduce_motion {
            ctx.request_repaint()
        }
        self.apply_prefs(prev, ctx);
        if self.shot.is_none() && ctx.input(|i| i.viewport().close_requested()) {
            if let Err(err) = self.notes.flush() {
                ctx.send_viewport_cmd(ViewportCommand::CancelClose);
                self.toggle(true);
                self.select(View::Notes, 255.);
                self.notify(format!("无法保存便签，已取消退出。{err}"));
                return;
            }
        }
        // Tray, Settings and WM_CLOSE all reach this same native close event.
        if self.shot.is_none()
            && ctx.input(|i| i.viewport().close_requested())
            && self.transfer.is_none()
            && self.organize.as_ref().is_none_or(|sheet| !sheet.busy())
            && !self.prefs_save.allow_exit(&self.prefs, &self.dir, |msg| {
                confirm_warning("Tuck In · 设置未保存", msg)
            })
        {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
        }
        if self.sandbox && self.tray.is_some() {
            platform::mark_open(self.hwnd, self.show && self.amount > 0.92);
        }
        if self.shot.is_some() || t < 1. || self.amount != if self.show { 1. } else { 0. } {
            ctx.request_repaint()
        } else {
            ctx.request_repaint_after(Duration::from_millis(
                if self.entered.is_some() || self.left.is_some() {
                    15
                } else if self.show {
                    90
                } else {
                    500
                },
            ));
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directory_requests_bound_slow_reads_and_ignore_late_results_even_on_return() {
        library::tests::fixture(|base| {
            let path = base.join("current");
            fs::create_dir(&path).unwrap();
            let item = path.join("sample.txt");
            fs::write(&item, b"keep").unwrap();
            let mut reads = DirectoryReads::default();
            // Two blocked filesystem calls. Neither slot may be reused until a reply.
            let mut replies = Vec::new();
            for folder in [&path, &base.join("other")] {
                reads.cancel();
                reads.wanted = Some(folder.clone());
                let (tx, rx) = std::sync::mpsc::channel();
                replies.push(tx);
                reads.jobs.push((Default::default(), rx));
            }
            for n in 0..50 {
                reads.request(base.join(n.to_string()));
                assert!(reads.poll().is_none());
                assert_eq!(reads.jobs.len(), 2);
            }
            assert!(reads
                .jobs
                .iter()
                .all(|(stop, _)| stop.load(Ordering::Relaxed)));
            reads.request(path.clone());
            replies[0]
                .send(Err(std::io::Error::other("stale view")))
                .unwrap();
            assert!(reads.poll().is_none());
            assert_eq!(reads.jobs.len(), 2);
            let start = Instant::now();
            loop {
                reads.request(path.clone());
                if let Some((shown, result)) = reads.poll() {
                    assert_eq!(shown, path);
                    assert_eq!(result.unwrap().items[0].path, item);
                    break;
                }
                assert!(start.elapsed() < Duration::from_secs(10));
                std::thread::sleep(Duration::from_millis(1));
            }
            reads.cancel();
            drop(replies);
            assert!(reads.poll().is_none() && reads.jobs.is_empty());
            reads.request(path);
            assert_eq!(
                reads.jobs.len(),
                1,
                "starts without waiting for another frame"
            );
            while reads.poll().is_none() {
                assert!(start.elapsed() < Duration::from_secs(10));
                std::thread::sleep(Duration::from_millis(1));
            }
        });
    }

    fn finish_batch(work: &mut MetadataRefresh) -> FileStats {
        let start = Instant::now();
        loop {
            if let Some(stats) = work.poll() {
                return stats;
            }
            assert!(work.pending.is_some() && start.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn loading_and_switching_use_saved_rows_until_the_background_reply() {
        library::tests::fixture(|base| {
            let cfg = base.join("config");
            let root = base.join("first");
            fs::create_dir(&root).unwrap();
            let path = root.join("report.pdf");
            fs::write(&path, b"old").unwrap();
            let mut lib = Library::load(&cfg, &root);
            let mut item = Item::from_path(&path);
            item.tag = "keep".into();
            item.restore_id = Some((7, [9; 16]));
            lib.items.push(item);
            lib.save().unwrap();

            fs::write(&path, b"changed").unwrap();
            let mut lib = Library::load(&cfg, &root);
            assert_eq!(lib.items[0].size, 3);
            lib.change_root(&base.join("second")).unwrap();
            fs::write(&path, b"new content").unwrap();
            lib.change_root(&root).unwrap();
            assert_eq!(lib.items[0].size, 3);

            let mut work = MetadataRefresh::default();
            work.restart(&lib.items);
            work.schedule(&lib.items, &[], None, false);
            assert!(update_metadata(&mut lib.items, &finish_batch(&mut work)));
            assert_eq!(lib.items[0].size, 11);
            assert_eq!(lib.items[0].tag, "keep");
            assert_eq!(lib.items[0].restore_id, Some((7, [9; 16])));
        });
    }

    #[test]
    fn manual_refresh_discards_an_inflight_reply_and_visits_each_row_in_batches() {
        library::tests::fixture(|dir| {
            let items: Vec<_> = (0..129)
                .map(|i| Item {
                    path: dir.join(format!("item-{i}")),
                    ..Item::default()
                })
                .collect();
            let (tx, rx) = std::sync::mpsc::channel();
            let mut work = MetadataRefresh {
                pending: Some(rx),
                ..Default::default()
            };
            work.restart(&[]);
            work.restart(&items);
            work.schedule(&items, &[], None, false);
            assert_eq!(work.cursor, 0);
            tx.send([(items[0].path.clone(), dir.metadata())].into())
                .unwrap();
            assert!(work.poll().is_none());
            assert!(work.pending.is_none());

            let mut checked = std::collections::HashSet::new();
            for n in [64, 64, 1] {
                work.schedule(&items, &[], None, false);
                let stats = finish_batch(&mut work);
                assert_eq!(stats.len(), n);
                assert!(stats.into_keys().all(|path| checked.insert(path)));
            }
            assert_eq!(checked.len(), items.len());
            work.schedule(&items, &[], None, false);
            assert!(work.pending.is_none());
        });
    }

    #[test]
    fn filtered_out_library_rows_are_rechecked_even_with_zero_search_results() {
        library::tests::fixture(|dir| {
            let path = dir.join("report.pdf");
            fs::write(&path, b"ok").unwrap();
            let mut library = [Item::from_path(&path)];
            let mut search = search::Search::new(dir);
            let mut work = MetadataRefresh::default();
            let mut rows = search.results(&library, "report", "文档");
            for step in 0..4 {
                match step {
                    1 => {
                        fs::rename(&path, dir.join("saved")).unwrap();
                        fs::create_dir(&path).unwrap();
                    }
                    2 => {
                        fs::rename(&path, dir.join("folder")).unwrap();
                        fs::rename(dir.join("saved"), &path).unwrap();
                        assert!(rows.is_empty() && search.pending().is_empty());
                        assert!(search.retry_paths().is_empty());
                    }
                    _ => {}
                }
                work.schedule(
                    &library,
                    &[],
                    Some((&mut search, &rows)),
                    matches!(step, 1 | 2),
                );
                let stats = finish_batch(&mut work);
                update_metadata(&mut library, &stats);
                search.refresh_cached(&stats);
                rows = search.results(&library, "report", "文档");
                assert_eq!(rows.len(), usize::from(matches!(step, 0 | 3)));
            }
            search.leave_results();
            assert!(search.results(&library, "report", "文档").is_empty());
            assert_eq!(search.pending(), &[path]);
        });
    }

    #[test]
    fn background_metadata_can_validate_candidates_without_any_visible_rows() {
        library::tests::fixture(|dir| {
            let candidate = dir.join("first.txt");
            let mut work = MetadataRefresh::default();
            work.schedule(&[], &[], None, true);
            assert!(work.pending.is_none());
            work.schedule(&[], std::slice::from_ref(&candidate), None, true);
            let stats = finish_batch(&mut work);
            assert_eq!(
                stats[&candidate].as_ref().unwrap_err().kind(),
                std::io::ErrorKind::NotFound
            );
        });
    }

    #[test]
    fn background_metadata_checks_visible_paths_on_both_sides_of_500() {
        library::tests::fixture(|dir| {
            for n in [499usize, 500, 5000] {
                let mut items: Vec<_> = (0..n)
                    .map(|i| Item {
                        path: dir.join(format!("item-{i}")),
                        ..Default::default()
                    })
                    .collect();
                let path = items[n - 1].path.clone();
                fs::write(&path, b"updated").unwrap();
                items[n - 1].tag = "keep".into();
                let mut work = MetadataRefresh::default();
                work.schedule(&items, std::slice::from_ref(&path), None, true);
                work.schedule(&items, &[], None, true);
                assert_eq!(work.cursor, 64);
                let stats = finish_batch(&mut work);
                assert_eq!(stats.len(), 65);
                assert!(update_metadata(&mut items, &stats));
                assert_eq!(items[n - 1].size, 7);
                assert_eq!(items[n - 1].tag, "keep");
                assert!(!update_metadata(&mut items, &stats));
                work.schedule(&items, &[], None, true);
                let next = finish_batch(&mut work);
                assert!(next.contains_key(&items[64].path));
            }
        });
    }

    #[test]
    fn unavailable_global_cursor_preserves_window_input_without_opening_the_drawer() {
        let local = pos2(80., 258.);
        assert_eq!(unavailable_cursor(true, Some(local)), local);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280., 820.));
        assert!(!screen.contains(unavailable_cursor(false, Some(local))));
        assert!(!screen.contains(unavailable_cursor(true, None)));
    }

    #[test]
    fn preview_routes_are_connected_without_covering_blank_space() {
        for (edge, drawer, panel, from, to, blank) in [
            (
                0,
                rect(10., 14., 274., 720.),
                rect(306., 22., 850., 700.),
                pos2(272., 131.),
                pos2(400., 330.),
                pos2(145., 610.),
            ),
            (
                1,
                rect(996., 14., 274., 720.),
                rect(124., 22., 850., 700.),
                pos2(1008., 131.),
                pos2(870., 330.),
                pos2(1110., 610.),
            ),
            (
                2,
                rect(16., 10., 1248., 134.),
                rect(50., 166., 1180., 480.),
                pos2(300., 143.),
                pos2(420., 280.),
                pos2(600., 110.),
            ),
        ] {
            for i in 0..=100 {
                let pos = from.lerp(to, i as f32 * 0.01);
                assert!(
                    in_panel_route(edge, drawer, panel, pos),
                    "{edge} at {pos:?}"
                );
            }
            assert!(!in_panel_route(edge, drawer, panel, blank));
            assert!(!in_panel_route(edge, drawer, panel, pos2(1290., 1024.)));
            assert!(toward_panel(edge, to - from));
            assert!(!toward_panel(edge, from - to));
        }
    }
    #[test]
    fn return_to_panel_cancels_pending_hide() {
        let mut left = None;
        let start = Instant::now();
        let mut due = |ms, keep| {
            preview_due(
                &mut left,
                start + Duration::from_millis(ms),
                keep,
                Duration::from_millis(160),
            )
        };
        assert!(!due(0, false));
        assert!(!due(145, true));
        assert!(!due(1000, true));
        assert!(!due(1010, false));
        assert!(!due(1169, false));
        assert!(due(1170, false));
    }
    #[test]
    fn zones() {
        let s = rect(0., 0., 1920., 1080.);
        let mut p = Prefs::default();
        assert!(in_zone(pos2(2., 540.), s, &p));
        assert!(!in_zone(pos2(1., 10.), s, &p));
        assert!(!in_zone(pos2(-1., 540.), s, &p));
        p.edge = 1;
        assert!(in_zone(pos2(1919., 540.), s, &p));
        p.edge = 2;
        p.zone = 0;
        assert!(in_zone(pos2(920., 1.), s, &p));
        assert!(!in_zone(pos2(900., 1.), s, &p));
    }
    #[test]
    fn trigger_matches_point_spec_at_every_edge() {
        let mut samples = 0;
        let mut wakes = 0;
        for (w, h) in [(2560., 1392.), (960., 612.), (1365.5, 751.5)] {
            let s = rect(0., 0., w, h);
            for edge in 0..3 {
                for zone in 0..3 {
                    for width in [1, 4, 40] {
                        let c = Prefs {
                            edge,
                            zone,
                            width,
                            ..Default::default()
                        };
                        let area = trigger(s, &c);
                        for n in -1..=1001 {
                            let f = n as f32 / 1000.;
                            let p = pos2(w * f, h * (1. - f));
                            if in_zone(p, s, &c) {
                                wakes += 1;
                            }
                            samples += 1;
                            for offset in [-1., 0., 1., width as f32, width as f32 + 1.] {
                                let (p, along, span) = match edge {
                                    0 => (pos2(offset, f * h), f * h, h),
                                    1 => (pos2(w - offset, f * h), f * h, h),
                                    _ => (pos2(f * w, offset), f * w, w),
                                };
                                let distance = (along - span * 0.5).abs();
                                let expected = s.contains(p)
                                    && offset <= width as f32
                                    && match zone {
                                        0 => distance <= 46.,
                                        1 => distance <= span * 0.3,
                                        _ => true,
                                    };
                                if zone != 1 || (distance - span * 0.3).abs() > 0.001 {
                                    assert_eq!(area.contains(p), expected);
                                }
                            }
                        }
                    }
                }
            }
        }
        println!("closed pointer wake eligibility {wakes}/{samples}");
        assert!(wakes > 0 && wakes * 20 < samples);
    }
    #[test]
    fn dismissal_uses_the_last_uninterrupted_leave() {
        let base = Instant::now();
        for mask in 0u32..256 {
            for delay in [0, 1, 15, 16, 80, 160, 5000] {
                let mut since = None;
                let mut start = None;
                for (i, ms) in [0, 1, 15, 16, 79, 80, 160, 5000].into_iter().enumerate() {
                    let keep = mask & (1 << i) != 0;
                    start = if keep { None } else { start.or(Some(ms)) };
                    let expected = start.is_some_and(|s| ms >= s + delay);
                    assert_eq!(
                        preview_due(
                            &mut since,
                            base + Duration::from_millis(ms),
                            keep,
                            Duration::from_millis(delay)
                        ),
                        expected
                    );
                }
            }
        }
    }
    #[test]
    fn timing_is_monotonic() {
        for open in [true, false] {
            assert_eq!(easing(0., open), 0.);
            assert_eq!(easing(1., open), 1.);
            for i in 0..100 {
                assert!(easing(i as f32 / 100., open) <= easing((i + 1) as f32 / 100., open));
            }
        }
    }
}
