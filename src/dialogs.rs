use super::*;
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
        Ok(unsafe { raw_window_handle::WindowHandle::borrow_raw(RawWindowHandle::Win32(raw)) })
    }
}
#[derive(PartialEq)]
struct RecycleIdentity {
    id: (u64, [u8; 16]),
    stamp: organize::Stamp,
}

impl RecycleIdentity {
    fn read(path: &Path) -> Option<Self> {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
        };
        // Query both files and folders without following a replacement link.
        let file = fs::File::options()
            .access_mode(FILE_READ_ATTRIBUTES)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
            .ok()?;
        Some(Self {
            id: platform::file_id(&file)?,
            stamp: organize::metadata_stamp(&file.metadata().ok()?)?,
        })
    }
}

pub(super) struct RecycleDraft {
    pub(super) paths: Vec<PathBuf>,
    original: Vec<RecycleIdentity>,
}

impl RecycleDraft {
    fn capture(paths: Vec<PathBuf>) -> Result<Self, String> {
        let original = paths
            .iter()
            .map(|p| {
                RecycleIdentity::read(p)
                    .ok_or_else(|| format!("无法确认文件身份，已取消删除 · {}", p.display()))
            })
            .collect::<Result<_, _>>()?;
        Ok(Self { paths, original })
    }

    fn verify(&self) -> Result<(), String> {
        for (path, original) in self.paths.iter().zip(&self.original) {
            if RecycleIdentity::read(path).as_ref() != Some(original) {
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
    name: String,
    error: Option<String>,
    focus: bool,
}

fn validate_folder_name(name: &str) -> Result<(), &'static str> {
    if name.is_empty() {
        return Err("请输入文件夹名称");
    }
    if name != name.trim() || name.ends_with('.') {
        return Err("名称的首尾不能有空白，末尾不能有句点");
    }
    if name.chars().any(|c| {
        c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
    }) || !matches!(
        Path::new(name).components().collect::<Vec<_>>().as_slice(),
        [std::path::Component::Normal(_)]
    ) {
        return Err("请输入单个文件夹名称，不能包含路径或非法字符");
    }
    if name.encode_utf16().count() > 255 {
        return Err("文件夹名称太长");
    }
    let head = name.split('.').next().unwrap_or(name).trim_end();
    let device = head.to_ascii_uppercase();
    if matches!(
        device.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || ["COM", "LPT"].iter().any(|prefix| {
        device.strip_prefix(prefix).is_some_and(|suffix| {
            matches!(
                suffix,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
    }) {
        return Err("此名称由 Windows 保留");
    }
    if library::ignored(&name.to_ascii_lowercase()) {
        return Err("此名称由 Tuck In 保留");
    }
    Ok(())
}

fn create_child_folder(parent: &Path, name: &str) -> Result<(), String> {
    validate_folder_name(name)?;
    fs::create_dir(parent.join(name)).map_err(|error| {
        if error.kind() == std::io::ErrorKind::AlreadyExists {
            "此目录已有同名文件或文件夹".into()
        } else {
            format!("无法新建文件夹 · {error}")
        }
    })
}

impl App {
    fn folder_parent(&self, parent: &Path) -> Result<PathBuf, String> {
        if !parent.is_absolute() || !self.allowed_path(parent) {
            return Err("当前目录不可用于新建文件夹".into());
        }
        let meta = fs::symlink_metadata(parent).map_err(|e| format!("无法访问当前目录 · {e}"))?;
        if !meta.is_dir() || library::is_link(&meta) {
            return Err("请选择可用的真实目录".into());
        }
        let real = fs::canonicalize(parent).map_err(|e| format!("无法访问当前目录 · {e}"))?;
        if let Ok(config) = fs::canonicalize(&self.dir) {
            if real == config || !self.sandbox && real.starts_with(config) {
                return Err("不能在应用配置目录中创建文件夹".into());
            }
        }
        Ok(real)
    }

    fn begin_new_folder(&mut self) {
        let Some(parent) = self.folder().cloned() else {
            return;
        };
        match self.folder_parent(&parent) {
            Ok(canonical_parent) => {
                self.new_folder = Some(FolderDraft {
                    parent,
                    canonical_parent,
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
                self.folder_parent(&draft.parent).and_then(|real| {
                    if real != draft.canonical_parent {
                        return Err("当前目录已发生变化，请重新打开后再试".into());
                    }
                    create_child_folder(&real, &draft.name)
                })
            } else {
                Err("当前目录已发生变化，请重新打开后再试".into())
            };
            match result {
                Ok(()) => {
                    self.directory = None;
                    self.search.invalidate();
                    self.refresh();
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
            if !self.library.mappings.contains(&path) {
                self.library.mappings.push(path);
                self.persist();
            } else {
                self.notify("该文件夹已经映射")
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
                    self.watch = Watch::default();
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
        let mut ok = 0;
        let n = paths.len();
        let mut error = None;
        for path in paths {
            if self.sandbox && !path.starts_with(&self.dir) && !self.prefs.copy {
                error = Some("测试模式仅允许复制外部文件".to_owned());
                continue;
            }
            match self.library.collect(
                &path,
                tag.as_deref(),
                self.prefs.copy,
                self.prefs.subfolders,
            ) {
                Ok(_) => {
                    ok += 1;
                    self.watch_restored(&path);
                }
                Err(e) => error = Some(e),
            }
        }
        self.refresh();
        if let Some(e) = error {
            self.notify(format!("成功 {ok}/{n} · {e}"))
        } else if n != 0 {
            self.notify(format!("已收纳 {ok} 个项目"))
        }
    }
    fn reload_files(&mut self) {
        self.directory = None;
        self.listed = None;
        self.search.invalidate();
        self.refresh();
    }
    fn allowed_path(&self, p: &Path) -> bool {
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
    fn shell_result(&mut self, paths: &[PathBuf], result: Result<(), String>, deleting: bool) {
        match self.library.reconcile(paths) {
            Ok(count) => match result {
                Err(err) => self.notify(err),
                Ok(()) if deleting => self.notify(format!("已回收 {count} / {} 项", paths.len())),
                Ok(()) if count > 0 => self.notify(format!("已移出 {count} 项")),
                _ => {}
            },
            Err(e) => self.notify(format!("更新收纳记录失败 · {e}")),
        }
        self.reload_files();
    }
    pub fn confirm_recycle(&mut self, ctx: &Context) {
        let Some(RecycleDraft { paths, .. }) = self.recycling.as_ref() else {
            return;
        };
        let mut confirmed = false;
        let mut cancel = false;
        egui::Modal::new(Id::new("recycle-confirm"))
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
            if let Err(e) = self.check_files(&draft.paths).and_then(|()| draft.verify()) {
                self.notify(e);
                self.reload_files();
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
        match act {
            Close => self.close_panel(),
            NewFolder => self.begin_new_folder(),
            ColorMark(paths, color) => {
                let count = paths.len();
                match self
                    .check_files(&paths)
                    .and_then(|()| self.library.set_file_colors(&paths, color))
                {
                    Ok(()) if color.is_some() => self.notify(format!("已标记 {count} 项")),
                    Ok(()) => self.notify(format!("已清除 {count} 项的颜色标记")),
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
            Restore(path) => match self.library.restore(&path) {
                Ok(p) => {
                    self.watch_restored(&p);
                    self.notify(format!("已还原到 {}", p.display()));
                    self.refresh()
                }
                Err(e) => self.notify(e),
            },
            Forget(path) => {
                let msg = format!(
                    "{} 将保留在磁盘上。移除记录后，将无法通过本程序还原到原位置。",
                    leaf(&path)
                );
                if self.confirm("从收纳箱移除", msg) {
                    if let Err(e) = self.library.forget(&path) {
                        self.notify(e)
                    } else {
                        self.refresh()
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
            Move(paths, dir) => {
                if !self.allowed_path(&dir) {
                    return;
                }
                if let Err(e) = self.check_files(&paths) {
                    self.notify(e);
                    return;
                }
                let mut moved = 0;
                let mut error = None;
                for p in &paths {
                    match self.library.move_to(p, &dir) {
                        Ok(dest) => {
                            moved += 1;
                            self.watch_restored(&dest);
                        }
                        Err(e) => {
                            error.get_or_insert_with(|| format!("{} · {e}", leaf(p)));
                        }
                    }
                }
                self.reload_files();
                self.notify(if let Some(e) = error {
                    format!("已移动 {moved} / {} 项 · {e}", paths.len())
                } else {
                    format!("已移动 {moved} 项到 {}", dir.display())
                });
            }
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
                if let Err(e) = self.check_files(&paths) {
                    self.notify(e);
                    return;
                }
                platform::toggle_input(self.hwnd, true);
                let result = platform::drag(&paths);
                platform::toggle_input(self.hwnd, false);
                self.pass = false;
                self.drag_finished = true;
                if self.prefs.watch {
                    if let Some(desktop) = self.desktop_path() {
                        for name in paths.iter().filter_map(|p| p.file_name()) {
                            let dest = desktop.join(name);
                            if dest.exists() {
                                self.watch_restored(&dest);
                            }
                        }
                    }
                }
                self.shell_result(&paths, result, false);
            }
            Filter(filter) => {
                self.filter = filter;
                self.refresh()
            }
            Refresh => {
                self.files.invalidate_previews();
                self.library.refresh();
                if self.view == View::Search {
                    self.start_search()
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
                name: String::new(),
                color: [99, 102, 241],
                extensions: vec![],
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
        self.tag_scan = Some(self.library.scan_tags());
        if !self.sandbox {
            platform::focus(self.hwnd);
        }
    }

    pub(super) fn tag_scan_ui(&mut self, ui: &mut Ui, screen: Rect) {
        let Some(mut scan) = self.tag_scan.take() else {
            return;
        };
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
        let fallback = scan.changes.iter().any(|row| row.unmatched)
            && !self.library.tags.iter().any(|t| t.name == "待处理");
        let hint = if fallback {
            "应用未匹配项时会补建「待处理」标签。"
        } else {
            "未匹配的文件归入「待处理」。重复后缀优先自建标签，同类按左侧顺序。"
        };
        left_text(&p, pos2(x, y + 82.), hint, 11.5, false, 163);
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
        if n > 0
            && button_activated(&hit(
                ui,
                rect(x, head.top(), old - x, head.height()),
                "select-tags",
            ))
        {
            for row in &mut scan.changes {
                row.selected = selected != n;
            }
            selected = if selected == n { 0 } else { n };
        }
        let cy = head.center().y;
        check(
            &p,
            pos2(x + 20., cy),
            n > 0 && selected == n,
            selected > 0 && selected < n,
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
                        if button_activated(&resp) {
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
                format!("已选 {selected} / {n} 项"),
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
                &format!("应用 {selected} 项"),
                selected > 0,
            )
        {
            match self.library.apply_scan(&scan) {
                Ok(count) => {
                    self.files.hide();
                    self.refresh();
                    self.notify(format!("已更新 {count} 个文件的标签"));
                    return;
                }
                Err(e) => self.notify(e),
            }
        }
        self.tag_scan = Some(scan);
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
        ) else {
            return;
        };
        match action {
            Close => {
                self.settings = false;
                self.grace = Instant::now() + Duration::from_secs(1)
            }
            Root => self.change_root(),
            Open => self.open_root(),
            Map => self.map_folder(),
            Unmap(i) => {
                if i < self.library.mappings.len() {
                    self.library.mappings.remove(i);
                    self.close_panel();
                    self.persist()
                }
            }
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
mod recycle_tests {
    use super::*;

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
            let new_id = RecycleIdentity::read(&path).unwrap().id;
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
            fs::write(dir.join("已有文件"), b"keep").unwrap();
            assert!(create_child_folder(dir, "已有文件").is_err());
            assert_eq!(fs::read(dir.join("已有文件")).unwrap(), b"keep");
            create_child_folder(dir, "照片备份 2026").unwrap();
            assert!(dir.join("照片备份 2026").is_dir());
            assert!(create_child_folder(dir, "照片备份 2026").is_err());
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
                assert!(create_child_folder(dir, rejected).is_err(), "{rejected}");
            }
            assert_eq!(dir.read_dir().unwrap().count(), 2);
        });
    }
}
