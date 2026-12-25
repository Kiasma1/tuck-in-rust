use super::*;
use library::validate_folder_name;
use organize::FileIdentity;
impl raw_window_handle::HasDisplayHandle for App {
    fn display_handle(
        &self,
    ) -> Result<raw_window_handle::DisplayHandle<'_>, raw_window_handle::HandleError> {
        Ok(raw_window_handle::DisplayHandle::windows())
    }
}
impl raw_window_handle::HasWindowHandle for App {
    fn window_handle(
        &self,
    ) -> Result<raw_window_handle::WindowHandle<'_>, raw_window_handle::HandleError> {
        let raw = raw_window_handle::Win32WindowHandle::new(
            std::num::NonZeroIsize::new(self.hwnd)
                .ok_or(raw_window_handle::HandleError::Unavailable)?,
        );
        // The frame owns this HWND for the lifetime of the modal, synchronous dialog.
        Ok(unsafe {
            raw_window_handle::WindowHandle::borrow_raw(raw_window_handle::RawWindowHandle::Win32(
                raw,
            ))
        })
    }
}

fn forget_message(library: &Library, path: &Path) -> String {
    let detail = if library.has_origin(path) {
        "移除记录后，将无法通过本程序还原到原位置。"
    } else {
        "只移除收纳记录，文件位置保持不变。"
    };
    format!("{} 将保留在磁盘上。{detail}", leaf(path))
}

// Only new desktop objects can be the result of a shell drop. A name alone
// is never sufficient: Explorer may rename it or the user may drop elsewhere.
struct DesktopBefore {
    dir: PathBuf,
    files: HashMap<PathBuf, Option<FileIdentity>>,
}

impl DesktopBefore {
    fn capture(dir: PathBuf) -> Option<Self> {
        let mut files = HashMap::new();
        for entry in fs::read_dir(&dir).ok()? {
            let path = entry.ok()?.path();
            files.insert(library::path_key(&path), FileIdentity::read(&path));
        }
        Some(Self { dir, files })
    }

    fn arrivals(&self, draft: &RecycleDraft) -> std::io::Result<Vec<(PathBuf, bool)>> {
        self.arrivals_with(draft, FileIdentity::read)
    }

    fn arrivals_with(
        &self,
        draft: &RecycleDraft,
        identify: impl Fn(&Path) -> Option<FileIdentity>,
    ) -> std::io::Result<Vec<(PathBuf, bool)>> {
        let mut found = Vec::new();
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            let path = entry.path();
            let key = library::path_key(&path);
            let Some(now) = identify(&path) else {
                // A new name may still be locked by Explorer. Exclude it from
                // automatic collection before it becomes readable again.
                if !self.files.contains_key(&key)
                    && !entry
                        .metadata()
                        .is_ok_and(|m| m.is_dir() || library::is_link(&m))
                {
                    found.push((path, false));
                }
                continue;
            };
            if now.stamp.directory
                || self
                    .files
                    .get(&key)
                    .is_some_and(|old| old.as_ref().is_none_or(|f| f.id == now.id))
            {
                continue;
            }
            if draft.original.iter().any(|old| old.id == now.id) {
                found.push((path, true));
            } else if draft.paths.iter().zip(&draft.original).any(|(p, old)| {
                !old.stamp.directory
                    && old.stamp.len == now.stamp.len
                    && old.stamp.modified.is_some()
                    && old.stamp.modified == now.stamp.modified
                    && copied_name(p, &path)
            }) {
                // A copy or a move between volumes gets a new ID. Do not
                // automatically move this plausible copy while awaiting review.
                found.push((path, false));
            }
        }
        Ok(found)
    }
}

fn copied_name(source: &Path, dest: &Path) -> bool {
    let from = library::path_key(source);
    let to = library::path_key(dest);
    if from.file_name() == to.file_name() {
        return true;
    }
    let Some(stem) = from.file_stem().and_then(|s| s.to_str()) else {
        return false;
    };
    from.extension() == to.extension()
        && to
            .file_stem()
            .and_then(|s| s.to_str())
            .and_then(|s| s.strip_prefix(stem))
            .and_then(|s| s.trim().strip_prefix('('))
            .and_then(|s| s.strip_suffix(')'))
            .is_some_and(|s| s.parse::<usize>().is_ok())
}

pub(super) struct TagReview {
    pub(super) plan: library::TagScan,
    captured: Option<Vec<Option<library::FileId>>>,
    pending: Option<std::sync::mpsc::Receiver<Vec<Option<library::FileId>>>>,
}

impl TagReview {
    fn new(plan: library::TagScan) -> Self {
        let mut review = Self {
            plan,
            captured: None,
            pending: None,
        };
        review.check();
        review
    }

    fn check(&mut self) {
        let paths: Vec<_> = self
            .plan
            .changes
            .iter()
            .map(|row| (self.captured.is_none() || row.selected).then(|| row.path.clone()))
            .collect();
        let (tx, rx) = std::sync::mpsc::channel();
        self.pending = Some(rx);
        std::thread::spawn(move || {
            let versions = paths
                .iter()
                .map(|p| {
                    FileIdentity::read(p.as_ref()?)
                        .filter(|f| !f.stamp.directory)
                        .map(|f| f.id)
                })
                .collect();
            let _ = tx.send(versions);
        });
    }

    // Capture on preview, check again on submit. Only the UI thread commits
    // after both disk identities and the previewed rule transitions match.
    fn poll(&mut self, lib: &mut Library) -> Result<Option<usize>, String> {
        let Some(rx) = self.pending.as_ref() else {
            return Ok(None);
        };
        let current = match rx.try_recv() {
            Ok(current) => current,
            Err(std::sync::mpsc::TryRecvError::Empty) => return Ok(None),
            Err(_) => return Err("文件核对中断，请重新扫描标签".into()),
        };
        self.pending = None;
        let Some(original) = &self.captured else {
            for (row, id) in self.plan.changes.iter_mut().zip(&current) {
                row.selected &= id.is_some();
            }
            self.captured = Some(current);
            return Ok(None);
        };
        for (i, row) in self
            .plan
            .changes
            .iter()
            .enumerate()
            .filter(|(_, row)| row.selected)
        {
            if current[i].is_none() || current[i] != original[i] {
                return Err(format!(
                    "{} 已变化或无法访问，未修改标签。请重新扫描",
                    leaf(&row.path)
                ));
            }
        }
        lib.apply_scan(&self.plan).map(Some)
    }
}

pub(super) struct RecycleDraft {
    pub(super) paths: Vec<PathBuf>,
    original: Vec<FileIdentity>,
    // Keep explicit children for both checks, but never ask Windows to
    // process the same subtree twice.
    covered: Vec<(PathBuf, FileIdentity)>,
}

impl RecycleDraft {
    fn capture(paths: Vec<PathBuf>) -> Result<Self, String> {
        let original = paths
            .iter()
            .map(|p| {
                FileIdentity::read(p)
                    .ok_or_else(|| format!("无法确认文件身份，已取消删除 · {}", p.display()))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let roots = organize::Operation::roots(&paths)?;
        let mut draft = Self {
            paths: Vec::new(),
            original: Vec::new(),
            covered: Vec::new(),
        };
        for (i, (path, version)) in paths.into_iter().zip(original).enumerate() {
            if roots[i] == i {
                draft.paths.push(path);
                draft.original.push(version);
            } else {
                draft.covered.push((path, version));
            }
        }
        Ok(draft)
    }

    fn verify(&self) -> Result<(), String> {
        for (path, original) in self
            .paths
            .iter()
            .zip(&self.original)
            .chain(self.covered.iter().map(|(p, version)| (p, version)))
        {
            if FileIdentity::read(path).as_ref() != Some(original) {
                return Err(format!(
                    "项目已变化或无法访问，整批删除已取消。请重新选择 · {}",
                    path.display()
                ));
            }
        }
        Ok(())
    }
}

/// The path is captured when the dialog opens so confirming it cannot create
/// a directory in a different view.
pub(super) struct FolderDraft {
    parent: PathBuf,
    canonical_parent: PathBuf,
    parent_id: library::FileId,
    name: String,
    error: Option<String>,
    focus: bool,
}

fn create_child_folder(
    lib: &Library,
    parent: &Path,
    parent_id: library::FileId,
    name: &str,
) -> Result<(), String> {
    validate_folder_name(name)?;
    let available = lib
        .unique(parent, Path::new(name), true)
        .map_err(|e| e.to_string())?;
    if available != parent.join(name) {
        return Err(format!(
            "名称已被文件或历史记录占用，可用「{}」",
            leaf(&available)
        ));
    }
    if FileIdentity::directory_id(parent)? != parent_id {
        return Err("当前目录已变化，请重新打开后再试".into());
    }
    fs::create_dir(available).map_err(|error| {
        if error.kind() == std::io::ErrorKind::AlreadyExists {
            "此目录已有同名文件或文件夹".into()
        } else {
            format!("无法新建文件夹 · {error}")
        }
    })
}

impl App {
    fn folder_parent(&self, parent: &Path) -> Result<(PathBuf, library::FileId), String> {
        if !parent.is_absolute() || !self.allowed_path(parent) {
            return Err("当前目录不可用于新建文件夹".into());
        }
        let id = FileIdentity::directory_id(parent)?;
        let real = fs::canonicalize(parent).map_err(|e| format!("无法访问当前目录 · {e}"))?;
        if let Ok(config) = fs::canonicalize(&self.dir) {
            if real == config || !self.sandbox && real.starts_with(config) {
                return Err("不能在应用配置目录中创建文件夹".into());
            }
        }
        Ok((real, id))
    }

    fn begin_new_folder(&mut self) {
        let Some(parent) = self.folder().cloned() else {
            return;
        };
        match self.folder_parent(&parent) {
            Ok((canonical_parent, parent_id)) => {
                self.new_folder = Some(FolderDraft {
                    parent,
                    canonical_parent,
                    parent_id,
                    name: String::new(),
                    error: None,
                    focus: true,
                });
            }
            Err(error) => self.notify(error),
        }
    }

    pub(super) fn new_folder_ui(&mut self, ctx: &Context) {
        let Some(mut draft) = self.new_folder.take() else {
            return;
        };
        let response = Modal::new(Id::new("new-folder"))
            .frame(
                Frame::NONE
                    .fill(gray(26))
                    .corner_radius(16)
                    .inner_margin(20)
                    .stroke(Stroke::new(1.0_f32, gray(76))),
            )
            .show(ctx, |ui| {
                let width = (ctx.screen_rect().width() - 72.).clamp(200., 430.);
                ui.set_max_width(width);
                ui.set_min_width(width);
                ui.spacing_mut().item_spacing.y = 10.;
                ui.label(RichText::new("新建文件夹").strong().size(16.));
                let target = if validate_folder_name(&draft.name).is_err() {
                    draft.parent.display().to_string()
                } else {
                    draft.parent.join(&draft.name).display().to_string()
                };
                ui.label(RichText::new("目标位置").color(gray(161)).size(11.));
                ui.add(Label::new(RichText::new(&target).color(gray(207)).size(12.)).truncate())
                    .on_hover_text(&target);
                let name = ui.add(
                    TextEdit::singleline(&mut draft.name)
                        .hint_text("输入文件夹名称")
                        .desired_width(width),
                );
                if draft.focus {
                    name.request_focus();
                    draft.focus = false;
                }
                if name.changed() {
                    draft.error = None;
                }
                if let Some(error) = &draft.error {
                    ui.label(RichText::new(error).size(12.).color(Color32::LIGHT_RED));
                }
                let keyboard_submit = (name.has_focus() || name.lost_focus())
                    && ui.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Enter));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let create = ui
                        .add_enabled(
                            !draft.name.is_empty(),
                            Button::new("创建").min_size(vec2(68., 28.)),
                        )
                        .clicked()
                        || keyboard_submit;
                    let cancel = ui
                        .add(Button::new("取消").min_size(vec2(68., 28.)))
                        .clicked();
                    (create, cancel)
                })
                .inner
            });
        let (create, cancel) = response.inner;
        if cancel || response.should_close() {
            return;
        }
        if create {
            let result = if self.folder() == Some(&draft.parent) {
                self.folder_parent(&draft.parent).and_then(|(real, id)| {
                    if real != draft.canonical_parent || id != draft.parent_id {
                        return Err("当前目录已发生变化，请重新打开后再试".into());
                    }
                    create_child_folder(&self.library, &real, id, &draft.name)
                })
            } else {
                Err("当前目录已发生变化，请重新打开后再试".into())
            };
            match result {
                Ok(()) => {
                    self.reload_files(true);
                    self.notify(format!("已创建「{}」", draft.name));
                    return;
                }
                Err(error) => {
                    draft.error = Some(error);
                    draft.focus = true;
                }
            }
        }
        self.new_folder = Some(draft);
    }
}

impl App {
    pub fn map_folder(&mut self) {
        if let Some(path) = rfd::FileDialog::new()
            .set_parent(self)
            .set_title(t("setLinkedLabel"))
            .pick_folder()
        {
            match self.library.add_mapping(path) {
                Ok(()) => {
                    self.search.invalidate();
                    self.refresh();
                }
                Err(e) => self.notify(e),
            }
        }
        self.grace = Instant::now() + Duration::from_secs(1);
    }
    pub fn change_root(&mut self) {
        if let Some(path) = rfd::FileDialog::new()
            .set_parent(self)
            .set_title(t("setPickDir"))
            .pick_folder()
        {
            match self.library.change_root(&path) {
                Ok(()) => {
                    self.watch.reset();
                    self.metadata.restart(&self.library.items);
                    self.search.invalidate();
                    self.close_panel();
                    self.notify("已切换保存目录，原文件保留在原处")
                }
                Err(e) => self.notify(e),
            }
        }
        self.grace = Instant::now() + Duration::from_secs(1);
    }
    pub fn open_root(&mut self) {
        if let Err(e) =
            fs::create_dir_all(&self.library.root).and_then(|_| open::that(&self.library.root))
        {
            self.notify(e)
        }
    }
    pub fn add_files(&mut self, tag: Option<String>) {
        if let Some(paths) = rfd::FileDialog::new()
            .set_parent(self)
            .set_title(t("addFiles"))
            .pick_files()
        {
            self.collect_paths(paths, tag)
        }
        self.grace = Instant::now() + Duration::from_secs(2);
    }
    pub fn collect_paths(&mut self, paths: Vec<PathBuf>, tag: Option<String>) {
        self.start_transfer(
            paths,
            organize::Operation::Collect {
                tag,
                copy: self.prefs.copy,
                subfolders: self.prefs.subfolders,
                expected: None,
            },
        );
    }
    pub(super) fn reload_files(&mut self, files_may_have_changed: bool) {
        self.files.sync_groups(&mut self.library);
        self.directory.cancel();
        self.listed = None;
        if files_may_have_changed {
            self.metadata.discard_pending();
        }
        self.search.after_operation(files_may_have_changed);
        self.refresh();
    }
    pub(super) fn allowed_path(&self, p: &Path) -> bool {
        !self.sandbox
            || matches!((fs::canonicalize(p),fs::canonicalize(&self.dir)),(Ok(path),Ok(root)) if path.starts_with(&root))
    }
    fn check_files(&self, paths: &[PathBuf]) -> Result<(), String> {
        if paths.is_empty() {
            return Err("请选择文件".into());
        }
        for path in paths {
            if !self.allowed_path(path) {
                return Err("测试模式仅支持样例文件".into());
            }
            self.library.check_source(path)?;
        }
        Ok(())
    }
    fn prepare_shell(&mut self, draft: &RecycleDraft) -> Result<(), String> {
        self.check_files(&draft.paths)?;
        draft.verify()?;
        self.library.begin_shell(&draft.paths, &draft.original)?;
        if let Err(e) = draft.verify() {
            self.library.finish_shell(&draft.paths, false)?;
            return Err(e);
        }
        Ok(())
    }

    fn shell_result(&mut self, paths: &[PathBuf], outcome: platform::ShellResult, deleting: bool) {
        let changed = outcome.files_may_have_changed;
        match self.library.finish_shell(paths, changed) {
            Ok(count) => match outcome.result {
                Err(err) => self.notify(err),
                Ok(()) if deleting => self.notify(format!("已回收 {count} / {} 项", paths.len())),
                Ok(()) if count > 0 => self.notify(format!("已移出 {count} 项")),
                _ => {}
            },
            Err(e) => self.notify(format!("外部操作待核对，请重启 · {e}")),
        }
        if changed {
            self.reload_files(true);
        }
    }

    fn drag_out(&mut self, paths: Vec<PathBuf>) -> Result<(), String> {
        self.check_files(&paths)?;
        let draft = RecycleDraft::capture(paths)?;
        let before = self
            .prefs
            .watch
            .then(|| self.desktop_path().and_then(DesktopBefore::capture))
            .flatten();
        self.prepare_shell(&draft)?;
        platform::toggle_input(self.hwnd, true);
        let result = platform::drag(&draft.paths);
        platform::toggle_input(self.hwnd, false);
        self.pass = false;
        self.drag_finished = true;
        let check = self.prefs.watch && result.files_may_have_changed;
        self.shell_result(&draft.paths, result, false);
        if check && self.library.load_error().is_none() {
            if let Some(arrivals) = before.and_then(|snap| snap.arrivals(&draft).ok()) {
                let mut uncertain = Vec::new();
                for (path, verified) in arrivals {
                    self.watch_restored(&path);
                    if !verified {
                        uncertain.push(leaf(&path));
                    }
                }
                if !uncertain.is_empty() {
                    self.notify(format!(
                        "以下桌面文件可能是拖出的副本，已跳过自动收纳，请核对 · {}",
                        uncertain.join("、")
                    ));
                }
            } else {
                self.watch.reset();
                self.notify("无法核对桌面变化，将重新记录已有文件。请检查本次拖出的项目。");
            }
        }
        Ok(())
    }
    pub fn confirm_recycle(&mut self, ctx: &Context) {
        let Some(RecycleDraft { paths, .. }) = self.recycling.as_ref() else {
            return;
        };
        let mut confirmed = false;
        let mut cancel = false;
        crate::scene::Modal::new(Id::new("recycle-confirm"))
            .frame(
                Frame::NONE
                    .fill(Color32::from_gray(35))
                    .corner_radius(16)
                    .inner_margin(22)
                    .stroke(Stroke::new(1_f32, Color32::from_gray(71))),
            )
            .show(ctx, |ui| {
                ui.set_width((ctx.screen_rect().width() - 68.).clamp(260., 440.));
                ui.label(
                    RichText::new(format!("将 {} 项移到回收站？", paths.len()))
                        .size(18.)
                        .strong()
                        .color(Color32::WHITE),
                );
                ui.add_space(6.);
                ui.label(
                    RichText::new(
                        "原文件和所选文件夹中的内容将从当前位置移走。可从 Windows 回收站还原。",
                    )
                    .size(13.)
                    .color(Color32::from_gray(204)),
                );
                ui.add_space(10.);
                Frame::NONE
                    .fill(Color32::from_gray(26))
                    .corner_radius(8)
                    .inner_margin(10)
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ScrollArea::vertical().max_height(168.).show(ui, |ui| {
                            for p in paths {
                                ui.label(RichText::new(leaf(p)).size(13.).color(Color32::WHITE));
                                ui.add(
                                    Label::new(
                                        RichText::new(p.display().to_string())
                                            .size(12.)
                                            .color(Color32::from_gray(168)),
                                    )
                                    .wrap(),
                                );
                                ui.add_space(3.);
                            }
                        });
                    });
                ui.add_space(14.);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let btn = |s: &str, c| {
                        Button::new(RichText::new(s).size(13.).color(Color32::WHITE))
                            .fill(c)
                            .corner_radius(8)
                            .min_size(vec2(103., 32.))
                    };
                    confirmed = ui
                        .add(btn("移到回收站", Color32::from_rgb(193, 54, 49)))
                        .clicked();
                    cancel = ui.add(btn("取消", Color32::from_gray(63))).clicked();
                });
            });
        if cancel {
            self.recycling = None;
        } else if confirmed {
            let draft = self.recycling.take().unwrap();
            if let Err(e) = self.prepare_shell(&draft) {
                self.notify(e);
                self.reload_files(false);
                return;
            }
            let result = platform::recycle(self.hwnd, &draft.paths);
            self.shell_result(&draft.paths, result, true);
        }
    }
    pub fn confirm(&self, title: &str, message: String) -> bool {
        rfd::MessageDialog::new()
            .set_parent(self)
            .set_title(title)
            .set_description(message)
            .set_buttons(rfd::MessageButtons::OkCancel)
            .show()
            == rfd::MessageDialogResult::Ok
    }
    pub fn file_action(&mut self, act: files::Action) {
        use files::Action::*;
        if self.transfer.is_some() {
            return;
        }
        match act {
            Close => self.close_panel(),
            NewFolder => self.begin_new_folder(),
            ColorMark(paths, color) => {
                // The library validates each distinct source before the single index write.
                if self.sandbox && !paths.iter().all(|p| self.allowed_path(p)) {
                    self.notify("测试模式仅支持样例文件");
                    return;
                }
                match self.library.set_file_colors(&paths, color) {
                    Ok(count) if color.is_some() => self.notify(format!("已标记 {count} 项")),
                    Ok(count) => self.notify(format!("已清除 {count} 项的颜色标记")),
                    Err(error) => self.notify(error),
                }
            }
            Add => {
                let tag = if let View::Tag(i) = self.view {
                    self.library.tags.get(i).map(|t| t.name.clone())
                } else {
                    None
                };
                self.add_files(tag)
            }
            Open(path) => {
                if path.is_dir() {
                    self.path.push(path);
                    self.refresh();
                } else if let Err(e) = open::that(&path) {
                    self.notify(e)
                }
            }
            Back => {
                self.path.pop();
                self.refresh()
            }
            Reveal(path) => {
                if let Err(e) = std::process::Command::new("explorer.exe")
                    .arg("/select,")
                    .arg(path)
                    .spawn()
                {
                    self.notify(e)
                }
            }
            Restore(path) => {
                match self.library.confirm_legacy_restore(&path, |message| {
                    confirm_warning("Tuck In · 核对旧版还原记录", &message)
                }) {
                    Ok(true) => self.start_transfer(vec![path], organize::Operation::Restore),
                    Ok(false) => {}
                    Err(message) => self.notify(message),
                }
            }
            Forget(path) => {
                let msg = forget_message(&self.library, &path);
                if self.confirm("从收纳箱移除", msg) {
                    if let Err(e) = self.library.forget(&path) {
                        self.notify(e)
                    } else {
                        self.reload_files(false)
                    }
                }
            }
            Tag(paths, name) => {
                if !paths.iter().all(|p| self.allowed_path(p)) {
                    return;
                }
                match self.library.tag_references(&paths, &name) {
                    Ok(()) => {
                        for p in &paths {
                            self.watch_restored(p);
                        }
                        self.refresh()
                    }
                    Err(e) => self.notify(e),
                }
            }
            Browser(path) => {
                if !self.allowed_path(&path) {
                    return;
                }
                match preview::browser_preview(&path) {
                    Ok(()) => self.toggle(false),
                    Err(e) => self.notify(e),
                }
            }
            Move(_, dir)
                if self.folder() == Some(&dir)
                    && matches!(self.files.directory, files::DirectoryState::Failed(_)) =>
            {
                self.notify("无法访问此文件夹，请重试后再拖入");
            }
            Move(paths, dir) => match organize::Operation::moving(dir) {
                Ok(op) => self.start_transfer(paths, op),
                Err(e) => self.notify(e),
            },
            Recycle(paths) => {
                if let Err(e) = self.check_files(&paths) {
                    self.notify(e);
                    return;
                }
                match RecycleDraft::capture(paths) {
                    Ok(draft) => self.recycling = Some(draft),
                    Err(e) => self.notify(e),
                }
            }
            Drag(paths) => {
                if let Err(err) = self.drag_out(paths) {
                    self.notify(err);
                }
            }
            Filter => self.refresh(),
            Refresh => {
                if self.folder().is_some() {
                    self.listed = None;
                } else {
                    self.files.invalidate_previews();
                    self.metadata.restart(&self.library.items);
                    if self.view == View::Search {
                        self.search.invalidate();
                    }
                }
                self.refresh()
            }
        }
    }
    pub fn edit(&mut self, idx: Option<usize>) {
        let idx = idx.filter(|n| *n < self.library.tags.len());
        let tag = idx
            .map(|n| self.library.tags[n].clone())
            .unwrap_or_else(|| Tag {
                color: [99, 102, 241],
                ..Tag::default()
            });
        self.editor = Some(Editor {
            idx,
            name: tag.name,
            ext: tag.extensions.join(" "),
            color: tag.color,
            first: true,
        });
    }
    pub fn editor_ui(&mut self, ui: &mut Ui, s: Rect) {
        let Some(mut ed) = self.editor.take() else {
            return;
        };
        let r = at(s.center(), 386., 292.);
        let x = r.left() + 18.;
        let y = r.top();
        let p = ui.painter().clone();
        p.rect_filled(s, 0, Color32::from_black_alpha(107));
        shadow(&p, r, 16, 58);
        panel(&p, r, 16, gray(26), 36);
        left_text(
            &p,
            pos2(x, y + 26.),
            if ed.idx.is_some() {
                "编辑颜色标签"
            } else {
                "新增颜色标签"
            },
            14.,
            true,
            240,
        );
        p.hline(r.x_range(), y + 50., (1., white(20)));
        let field = |ui: &mut Ui, top: f32, v: &mut String, hint: &str| {
            let b = rect(x, top, r.width() - 36., 32.);
            panel(&p, b, 8, gray(19), 30);
            ui.put(
                b.shrink2(vec2(8., 2.)),
                TextEdit::singleline(v)
                    .text_color(gray(235))
                    .font(font(12., false))
                    .hint_text(hint)
                    .frame(false)
                    .vertical_align(Align::Center)
                    .desired_width(b.width() - 16.),
            )
        };
        let name = field(ui, y + 64., &mut ed.name, "标签名称");
        if ed.first {
            name.request_focus();
            ed.first = false;
        }
        for (i, c) in [
            0x6366f1_u32,
            0xfacc15,
            0x0ea5e9,
            0x14b8a6,
            0x22c55e,
            0xf97316,
            0xef4444,
            0xa855f7,
            0xec4899,
            0x64748b,
        ]
        .into_iter()
        .enumerate()
        {
            let rgb = [(c >> 16) as u8, (c >> 8) as u8, c as u8];
            let pt = pos2(x + 15. + i as f32 * 35.5, y + 123.);
            p.circle_filled(pt, 10., Color32::from_rgb(rgb[0], rgb[1], rgb[2]));
            if hit(ui, at(pt, 28., 28.), ("color", i)).clicked() {
                ed.color = rgb;
            }
            if rgb == ed.color {
                p.circle_stroke(pt, 13., (1.4, gray(224)));
            }
        }
        left_text(
            &p,
            pos2(x, y + 161.),
            t("setExtRulesLabel"),
            11.5,
            false,
            180,
        );
        field(ui, y + 176., &mut ed.ext, ".docx .pdf .txt");
        left_text(
            &p,
            pos2(x, y + 222.),
            "重复后缀优先自建标签，同类按左侧顺序。重扫可预览变化。",
            11.,
            false,
            160,
        );
        p.hline(r.x_range(), y + 238., (1., white(20)));
        let mut close = button(
            ui,
            rect(x + 119., y + 249., 54., 30.),
            "cancel-edit",
            &t("cancel"),
            false,
        );
        let save = button(
            ui,
            rect(x + 180., y + 249., 58., 30.),
            "apply-edit",
            "保存",
            false,
        );
        let scan = primary(
            ui,
            rect(x + 245., y + 249., 105., 30.),
            "save-rescan",
            "保存并重扫",
            true,
        );
        if scan || save || ui.input(|i| i.key_pressed(Key::Enter)) {
            let extensions = ed
                .ext
                .split(|c: char| c.is_whitespace() || ",，;；".contains(c))
                .map(|s| s.trim_start_matches(['*', '.']))
                .filter(|s| !s.is_empty())
                .map(|s| format!(".{}", s.to_lowercase()))
                .collect();
            let tag = Tag {
                name: ed.name.trim().to_owned(),
                color: ed.color,
                extensions,
                ..Tag::default()
            };
            match self.library.set_tag(ed.idx, Some(tag)) {
                Ok(()) => {
                    self.refresh();
                    if scan {
                        self.preview_tags();
                    }
                    close = true;
                }
                Err(e) => self.notify(e),
            }
        }
        if let Some(i) = ed.idx {
            if button(
                ui,
                rect(x, y + 249., 86., 30.),
                "remove-tag",
                "删除标签",
                false,
            ) {
                let name = &self.library.tags[i].name;
                if self.confirm(
                    "删除标签",
                    format!("删除「{name}」并取消对应文件的标签？文件留在原处。"),
                ) {
                    match self.library.set_tag(Some(i), None) {
                        Ok(()) => {
                            self.view = View::None;
                            self.refresh();
                            close = true;
                        }
                        Err(e) => self.notify(e),
                    }
                }
            }
        }
        if !close {
            self.editor = Some(ed)
        }
    }
    pub(super) fn preview_tags(&mut self) {
        if let Some(e) = self.library.load_error() {
            self.notify(e.to_owned());
            return;
        }
        self.tag_scan = Some(TagReview::new(self.library.scan_tags()));
        if !self.sandbox {
            platform::focus(self.hwnd);
        }
    }

    pub(super) fn tag_scan_ui(&mut self, ui: &mut Ui, screen: Rect) {
        let Some(mut review) = self.tag_scan.take() else {
            return;
        };
        match review.poll(&mut self.library) {
            Ok(Some(count)) => {
                self.files.hide();
                self.refresh();
                self.notify(format!("已更新 {count} 个文件的标签"));
                return;
            }
            Ok(None) => {}
            Err(e) => {
                self.metadata.restart(&self.library.items);
                self.notify(e);
                return;
            }
        }
        let busy = review.pending.is_some();
        if busy {
            ui.ctx().request_repaint_after(Duration::from_millis(16));
        }
        let eligible = |i: usize| review.captured.as_ref().is_none_or(|ids| ids[i].is_some());
        let scan = &mut review.plan;
        let r = at(
            screen.center(),
            (screen.width() - 28.).min(632.),
            (screen.height() - 28.).min(540.),
        );
        let x = r.left() + 22.;
        let w = r.width() - 44.;
        let y = r.top();
        let p = ui.painter().clone();
        p.rect_filled(screen, 0, Color32::from_black_alpha(120));
        shadow(&p, r, 18, 60);
        panel(&p, r, 18, gray(28), 40);
        let n = scan.changes.len();
        let valid = (0..n).filter(|&i| eligible(i)).count();
        left_text(&p, pos2(x, y + 29.), "重新扫描标签", 17., true, 244);
        let counts = format!(
            "已扫描 {} 个文件   ·   {} 个无需调整",
            scan.files,
            scan.files - n
        );
        clip_text(
            &p,
            rect(x + 140., y + 16., w - 140., 26.),
            &counts,
            12.,
            false,
            gray(164),
        );
        left_text(
            &p,
            pos2(x, y + 60.),
            "只更新当前收纳箱的文件标签。手动标签也会替换，原文件留在原处。",
            12.,
            false,
            185,
        );
        let hint = match Tag::pending_name(&self.library.tags) {
            Some(name) => {
                format!("未匹配的文件归入「{name}」。重复后缀优先自建标签，同类按左侧顺序。")
            }
            None => "应用未匹配项时会补建「待处理」标签。".to_owned(),
        };
        clip_text(&p, rect(x, y + 72., w, 20.), &hint, 11.5, false, gray(163));
        let head = rect(x, y + 103., w, 36.);
        let old = x + w * 0.505;
        let new = x + w * 0.769;
        let mark = old + 0.197 * w;
        let list = rect(x, head.bottom(), w, r.bottom() - head.bottom() - 70.);
        panel(
            &p,
            rect(x, head.top(), w, list.bottom() - head.top()),
            10,
            gray(22),
            24,
        );
        let mut selected = scan.selected();
        if valid > 0
            && !busy
            && button_activated(&hit(
                ui,
                rect(x, head.top(), old - x, head.height()),
                "select-tags",
            ))
        {
            for (i, row) in scan.changes.iter_mut().enumerate() {
                row.selected = eligible(i) && selected != valid;
            }
            selected = scan.selected();
        }
        let cy = head.center().y;
        check(
            &p,
            pos2(x + 20., cy),
            valid > 0 && selected == valid,
            selected > 0 && selected < valid,
        );
        for (xx, title) in [(x + 40., "文件名"), (old, "原标签"), (new, "新标签")] {
            left_text(&p, pos2(xx, cy), title, 11.5, true, 165);
        }
        p.hline(head.x_range(), head.bottom(), (1., white(19)));
        if n == 0 {
            center_text(
                &p,
                list.center(),
                if scan.files == 0 {
                    "当前收纳箱没有可分类的文件"
                } else {
                    "所有文件都已按当前规则分类"
                },
                13.,
                false,
                184,
            );
        } else {
            let mut child = ui.new_child(UiBuilder::new().id_salt("scan-list").max_rect(list));
            child.set_clip_rect(list.intersect(ui.clip_rect()));
            child.spacing_mut().item_spacing.y = 0.;
            let palette = &self.library.tags;
            ScrollArea::vertical()
                .max_height(list.height())
                .auto_shrink([false, false])
                .show_rows(&mut child, 44., n, |ui, range| {
                    for i in range {
                        let row = &mut scan.changes[i];
                        let (line, resp) =
                            ui.allocate_exact_size(vec2(ui.available_width(), 44.), Sense::click());
                        if !busy && eligible(i) && button_activated(&resp) {
                            row.selected = !row.selected;
                        }
                        let p = ui.painter();
                        if resp.hovered() {
                            p.rect_filled(line.shrink(2.), 7, white(15));
                        }
                        let cy = line.center().y;
                        check(p, pos2(x + 20., cy), row.selected, false);
                        let ink = if row.selected { gray(236) } else { gray(126) };
                        clip_text(
                            p,
                            rect(x + 40., line.top(), old - x - 54., 44.),
                            &leaf(&row.path),
                            12.5,
                            false,
                            ink,
                        );
                        if !eligible(i) {
                            left_text(p, pos2(old, cy), "无法核对，已跳过", 12., false, 175);
                            resp.on_hover_text(row.path.display().to_string());
                            continue;
                        }
                        let from = if row.from.is_empty() {
                            "未分类"
                        } else {
                            row.from.as_str()
                        };
                        for (xx, end, name) in [
                            (old, mark - 7., from),
                            (new, line.right() - 10., row.to.as_str()),
                        ] {
                            let rgb = palette.iter().find(|t| t.name == name).map_or(
                                if name == "待处理" {
                                    [239, 68, 68]
                                } else {
                                    [125; 3]
                                },
                                |t| t.color,
                            );
                            p.circle_filled(
                                pos2(xx + 5., cy),
                                4.5,
                                Color32::from_rgb(rgb[0], rgb[1], rgb[2]),
                            );
                            clip_text(
                                p,
                                rect(xx + 16., line.top(), end - xx - 16., 44.),
                                &tr(name),
                                12.,
                                false,
                                ink,
                            );
                        }
                        left_text(p, pos2(mark, cy), "→", 13., false, 138);
                        p.hline(
                            (x + 39.)..=line.right() - 8.,
                            line.bottom(),
                            (1., white(13)),
                        );
                        resp.on_hover_cursor(CursorIcon::PointingHand)
                            .on_hover_text(format!(
                                "{}\n{} → {}{}",
                                row.path.display(),
                                from,
                                row.to,
                                if row.unmatched { "（未匹配）" } else { "" }
                            ));
                    }
                });
        }
        let selected = scan.selected();
        let bar = r.bottom() - 37.;
        if n > 0 {
            left_text(
                &p,
                pos2(x, bar),
                if valid < n {
                    format!("已选 {selected} / {valid} 项 · 已跳过 {} 项", n - valid)
                } else {
                    format!("已选 {selected} / {n} 项")
                },
                12.,
                false,
                193,
            );
        }
        if button(
            ui,
            at(
                pos2(r.right() - if n == 0 { 60. } else { 194. }, bar),
                76.,
                32.,
            ),
            "cancel-scan",
            if n == 0 { "完成" } else { "取消" },
            false,
        ) {
            return;
        }
        if n > 0
            && primary(
                ui,
                at(pos2(r.right() - 84., bar), 124., 32.),
                "apply-scan",
                &if busy {
                    "正在核对…".to_owned()
                } else {
                    format!("应用 {selected} 项")
                },
                selected > 0 && !busy,
            )
        {
            review.check();
        }
        self.tag_scan = Some(review);
    }
    pub fn settings_ui(&mut self, ui: &mut Ui, s: Rect) {
        use settings::Action::*;
        let Some(action) = settings::show(
            ui,
            s,
            &mut self.prefs,
            &self.library.root,
            &self.library.tags,
            &self.library.mappings,
            &self.icons,
            self.prefs_save.failed(),
            !self.settings,
        ) else {
            return;
        };
        match action {
            Close => {
                if self.view == View::Settings {
                    self.close_panel()
                }
                self.settings = false;
                self.grace = Instant::now() + Duration::from_secs(1)
            }
            Root => self.change_root(),
            Open => self.open_root(),
            Map => self.map_folder(),
            Unmap(i) => match self.library.remove_mapping(i) {
                Ok(()) => {
                    self.search.invalidate();
                    self.close_panel();
                    self.refresh()
                }
                Err(e) => self.notify(e),
            },
            Tag(i) => self.edit(Some(i)),
            ScanTags => self.preview_tags(),
            Test => self.calendar.test_reminder(),
            Export => self.export_settings(),
            Import => self.import_settings(),
            Quit => ui.ctx().send_viewport_cmd(ViewportCommand::Close),
        }
    }
}

#[cfg(test)]
mod removal_tests {
    use super::*;

    #[test]
    fn stale_records_do_not_block_other_tag_changes() {
        library::tests::fixture(|dir| {
            let mut lib = Library::load(&dir.join("cfg"), &dir.join("vault"));
            let paths = ["a.pdf", "b.pdf"].map(|x| dir.join(x));
            for p in &paths {
                fs::write(p, "old").unwrap();
            }
            lib.tag_references(&paths, "重要工作").unwrap();
            fs::rename(&paths[0], dir.join("away")).unwrap();
            let mut review = TagReview::new(lib.scan_tags());
            let start = Instant::now();
            for expected in [None, Some(1)] {
                loop {
                    let result = review.poll(&mut lib).unwrap();
                    if review.pending.is_none() {
                        assert_eq!(result, expected);
                        break;
                    }
                    assert!(start.elapsed() < Duration::from_secs(10));
                    std::thread::sleep(Duration::from_millis(2));
                }
                assert_eq!(review.plan.selected(), 1);
                if expected.is_none() {
                    review.check();
                }
            }
            assert!(lib
                .items
                .iter()
                .any(|i| i.path == paths[0] && i.tag == "重要工作"));
            assert!(lib
                .items
                .iter()
                .any(|i| i.path == paths[1] && i.tag == "文档资料"));
        });
    }

    #[test]
    fn tag_review_rechecks_selected_identity_and_kind_before_committing() {
        fn wait(review: &mut TagReview, lib: &mut Library) -> Result<Option<usize>, String> {
            let start = Instant::now();
            loop {
                let status = review.poll(lib)?;
                if review.pending.is_none() {
                    return Ok(status);
                }
                assert!(start.elapsed() < Duration::from_secs(10));
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        for mode in ["missing", "file", "dir", "unchanged", "unselected"] {
            crate::library::tests::fixture(|dir| {
                let cfg = dir.join("cfg");
                let mut lib = Library::load(&cfg, &dir.join("vault"));
                let paths = ["a.pdf", "b.pdf"].map(|x| dir.join(x));
                for p in &paths {
                    fs::write(p, "old").unwrap();
                }
                lib.tag_references(&paths, "重要工作").unwrap();
                let mut review = TagReview::new(lib.scan_tags());
                assert!(wait(&mut review, &mut lib).unwrap().is_none());
                let changed = review.plan.changes[0].path.clone();
                if mode != "unchanged" {
                    fs::rename(&changed, dir.join("old")).unwrap();
                    match mode {
                        "dir" => fs::create_dir(&changed).unwrap(),
                        "file" => fs::write(&changed, "new").unwrap(),
                        "unselected" => review.plan.changes[0].selected = false,
                        _ => (),
                    }
                }
                review.check();
                let result = wait(&mut review, &mut lib);
                match mode {
                    "unchanged" => assert_eq!(result, Ok(Some(2))),
                    "unselected" => assert_eq!(result, Ok(Some(1))),
                    _ => {
                        assert!(result.is_err());
                        assert!(Library::load(&cfg, &dir.join("vault"))
                            .items
                            .iter()
                            .all(|i| i.tag == "重要工作"));
                    }
                }
            });
        }
    }

    #[test]
    fn only_forgetting_a_moved_item_loses_a_restore_record() {
        library::tests::fixture(|dir| {
            let mut lib = Library::load(&dir.join("cfg"), &dir.join("vault"));
            let original = dir.join("draft.txt");
            fs::write(&original, b"keep").unwrap();
            let copy = lib.collect(&original, None, true, false).unwrap();
            let moved = lib.collect(&original, None, false, false).unwrap();
            assert!(!forget_message(&lib, &copy).contains("还原"));
            assert!(forget_message(&lib, &moved).contains("还原"));
            for path in [&copy, &moved] {
                lib.forget(path).unwrap();
                assert!(!lib.has_record(path) && !lib.has_origin(path));
                assert!(lib.forget(path).is_err());
                assert_eq!(fs::read(path).unwrap(), b"keep");
            }
        });
    }

    #[test]
    fn implicit_shell_roots_do_not_skip_explicit_child_checks() {
        library::tests::fixture(|base| {
            let parent = base.join("project");
            let file = parent.join("sub/report.txt");
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(&file, b"draft").unwrap();
            let draft = RecycleDraft::capture(vec![file.clone(), parent.clone()]).unwrap();
            assert_eq!(draft.paths, [parent]);
            assert_eq!(draft.original.len(), 1);
            draft.verify().unwrap();
            fs::write(&file, b"edited after prompt").unwrap();
            assert!(draft.verify().is_err());
            assert!(file.exists());
        });
    }

    #[test]
    fn replacing_a_file_with_a_folder_cancels_the_entire_batch() {
        library::tests::fixture(|base| {
            let first = base.join("one.txt");
            let second = base.join("two");
            fs::write(&first, "one").unwrap();
            fs::write(&second, "two").unwrap();
            let draft = RecycleDraft::capture(vec![first.clone(), second.clone()]).unwrap();
            draft.verify().unwrap();
            fs::rename(&second, base.join("old")).unwrap();
            fs::create_dir(&second).unwrap();
            fs::write(second.join("child"), "keep").unwrap();
            assert!(draft.verify().is_err());
            assert_eq!(fs::read(first).unwrap(), b"one");
            assert_eq!(fs::read(second.join("child")).unwrap(), b"keep");
            RecycleDraft::capture(vec![second])
                .unwrap()
                .verify()
                .unwrap();
        });
    }

    #[test]
    fn deletion_rejects_an_edited_replaced_or_missing_file() {
        library::tests::fixture(|base| {
            let path = base.join("note.txt");
            fs::write(&path, "initial").unwrap();
            let first = RecycleDraft::capture(vec![path.clone()]).unwrap();
            fs::write(&path, "edited").unwrap();
            assert!(first.verify().is_err());
            let second = RecycleDraft::capture(vec![path.clone()]).unwrap();
            fs::rename(&path, base.join("original")).unwrap();
            assert!(second.verify().is_err());
            assert!(RecycleDraft::capture(vec![path.clone()]).is_err());
            fs::write(&path, "edited").unwrap();
            let new_id = FileIdentity::read(&path).unwrap().id;
            assert_ne!(second.original[0].id, new_id);
            assert!(second.verify().is_err());
        });
    }
}

#[cfg(test)]
mod folder_tests {
    use super::*;

    #[test]
    fn creates_one_child_and_preserves_existing_entries() {
        crate::library::tests::fixture(|dir| {
            let lib = Library::load(&dir.join("cfg"), &dir.join("vault"));
            let id = FileIdentity::directory_id(dir).unwrap();
            let create = |name| create_child_folder(&lib, dir, id, name);
            fs::write(dir.join("已有文件"), b"keep").unwrap();
            assert!(create("已有文件").is_err());
            assert_eq!(fs::read(dir.join("已有文件")).unwrap(), b"keep");
            create("照片备份 2026").unwrap();
            assert!(dir.join("照片备份 2026").is_dir());
            assert!(create("照片备份 2026").is_err());
            for rejected in [
                "",
                ".",
                "..",
                "文件夹.",
                " 路径",
                "CON",
                "lpt¹.txt",
                "COM1 .abc",
                r"C:\",
                "x/y",
                r"x\y",
                "x:y",
                "x*",
                "x\n",
                "desktop.ini",
            ] {
                assert!(create(rejected).is_err(), "{rejected}");
            }
            assert_eq!(dir.read_dir().unwrap().count(), 2);
        });
    }

    #[test]
    fn new_folder_preserves_old_marks_tagged_children_and_parent_identity() {
        library::tests::fixture(|dir| {
            let mut lib = Library::load(&dir.join("cfg"), &dir.join("vault"));
            let root = dir.join("mapped");
            let project = root.join("Project");
            fs::create_dir_all(&project).unwrap();
            let id = FileIdentity::directory_id(&root).unwrap();
            let child = project.join("file.txt");
            fs::write(&child, b"keep").unwrap();
            lib.tag_reference(&child, "重要工作").unwrap();
            let color = root.join("colored");
            fs::create_dir(&color).unwrap();
            lib.set_file_colors(std::slice::from_ref(&color), Some(library::FileColor::Blue))
                .unwrap();
            fs::rename(&project, dir.join("old-project")).unwrap();
            fs::rename(&color, dir.join("old-color")).unwrap();
            assert!(create_child_folder(&lib, &root, id, "project")
                .unwrap_err()
                .contains("project (1)"));
            assert!(create_child_folder(&lib, &root, id, "colored").is_err());
            assert!(!color.exists() && !project.exists());
            lib.change_root(&dir.join("other")).unwrap();
            assert!(create_child_folder(&lib, &root, id, "Project").is_err());
            create_child_folder(&lib, &root, id, "project (1)").unwrap();
            fs::rename(&root, dir.join("old-mapped")).unwrap();
            fs::create_dir(&root).unwrap();
            assert!(create_child_folder(&lib, &root, id, "different").is_err());
            assert_eq!(root.read_dir().unwrap().count(), 0);
        });
    }
}

#[cfg(test)]
mod shell_drop_tests {
    use super::*;
    #[test]
    fn unrelated_names_replacements_and_explorer_renames_are_distinct() {
        library::tests::fixture(|dir| {
            let desktop = dir.join("desktop");
            let other = dir.join("elsewhere");
            fs::create_dir(&desktop).unwrap();
            fs::create_dir(&other).unwrap();
            let file = dir.join("report.pdf");
            let unrelated = desktop.join("report.pdf");
            fs::write(&file, "original").unwrap();
            fs::write(&unrelated, "older").unwrap();
            let original = RecycleDraft::capture(vec![file.clone()]).unwrap();
            let snapshot = DesktopBefore::capture(desktop.clone()).unwrap();
            let outside = other.join("report.pdf");
            fs::rename(&file, &outside).unwrap();
            assert!(snapshot.arrivals(&original).unwrap().is_empty());
            let renamed = desktop.join("report (2).pdf");
            fs::rename(&outside, &renamed).unwrap();
            assert_eq!(
                snapshot.arrivals(&original).unwrap(),
                vec![(renamed.clone(), true)]
            );
            let snapshot = DesktopBefore::capture(desktop.clone()).unwrap();
            fs::rename(&unrelated, dir.join("older")).unwrap();
            fs::rename(&renamed, &unrelated).unwrap();
            assert_eq!(
                snapshot.arrivals(&original).unwrap(),
                vec![(unrelated, true)]
            );
        });
    }
    #[test]
    fn unreadable_new_desktop_file_is_held_for_review_even_after_explorer_renames_it() {
        library::tests::fixture(|dir| {
            let desktop = dir.join("desktop");
            fs::create_dir(&desktop).unwrap();
            fs::write(desktop.join("existing.txt"), "old").unwrap();
            let source = dir.join("report.txt");
            fs::write(&source, "original").unwrap();
            let draft = RecycleDraft::capture(vec![source.clone()]).unwrap();
            let before = DesktopBefore::capture(desktop.clone()).unwrap();
            let renamed = desktop.join("report (2).txt");
            fs::rename(source, &renamed).unwrap();
            fs::create_dir(desktop.join("directory")).unwrap();
            fs::write(desktop.join("unrelated.txt"), "new").unwrap();
            let pending = before
                .arrivals_with(&draft, |path| {
                    if path.ends_with("unrelated.txt") {
                        FileIdentity::read(path)
                    } else {
                        None
                    }
                })
                .unwrap();
            assert_eq!(pending, vec![(renamed.clone(), false)]);
            assert_eq!(before.arrivals(&draft).unwrap(), vec![(renamed, true)]);
        });
    }

    #[test]
    fn a_new_copy_requires_a_matching_stamp_and_filename() {
        library::tests::fixture(|dir| {
            let desktop = dir.join("desktop");
            fs::create_dir(&desktop).unwrap();
            let p = dir.join("a.docx");
            fs::write(&p, "doc").unwrap();
            let draft = RecycleDraft::capture(vec![p.clone()]).unwrap();
            let before = DesktopBefore::capture(desktop.clone()).unwrap();
            let copy = desktop.join("a (3).docx");
            fs::copy(&p, &copy).unwrap();
            fs::copy(&p, desktop.join("b.docx")).unwrap();
            assert_eq!(before.arrivals(&draft).unwrap(), vec![(copy, false)]);
        });
    }
}
