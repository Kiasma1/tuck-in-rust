//! Metadata lives outside the vault. Only explicit transfers touch user files.
#[path = "shell_journal.rs"]
mod shell_journal;

use crate::organize::{FileIdentity, Outcome};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs::{self, File, Metadata},
    io::{self, BufWriter, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::UNIX_EPOCH,
};

pub(crate) const IMAGES: &str = "png jpg jpeg webp gif bmp svg ico tif tiff avif heic";
pub(crate) const VIDEOS: &str = "mp4 mov mkv avi webm m4v flv wmv";
pub(crate) const AUDIO: &str = "mp3 wav flac aac ogg m4a wma";
pub(crate) const DOCS: &str =
    "pdf doc docx xls xlsx ppt pptx txt md rtf csv pages numbers key epub";
pub(crate) const ARCHIVES: &str = "zip rar 7z tar gz bz2 xz dmg iso";
pub(crate) const APPS: &str = "lnk url webloc desktop appref-ms exe app";
const WORK: &str =
    "psd ai aep prproj fig sketch xd blend c4d glb gltf obj fbx js ts json html css py";
const PRESETS: [(&str, u32, &str); 8] = [
    ("应用", 0x6366f1, APPS),
    ("文档资料", 0xfacc15, DOCS),
    ("视频素材", 0x0ea5e9, VIDEOS),
    ("音频素材", 0x14b8a6, AUDIO),
    ("图片素材", 0x22c55e, IMAGES),
    ("重要工作", 0xf97316, WORK),
    ("待处理", 0xef4444, ""),
    ("归档备份", 0xa855f7, ARCHIVES),
];

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TagOrigin {
    #[default]
    Custom,
    Builtin,
    Pending,
    Archive,
}

impl TagOrigin {
    fn from_original_name(name: &str) -> Self {
        match name {
            "待处理" => Self::Pending,
            "归档备份" => Self::Archive,
            _ if PRESETS.iter().any(|p| p.0 == name) => Self::Builtin,
            _ => Self::Custom,
        }
    }
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(from = "StoredTag")]
pub struct Tag {
    pub name: String,
    pub color: [u8; 3],
    pub extensions: Vec<String>,
    pub origin: TagOrigin,
}

#[derive(Deserialize)]
struct StoredTag {
    name: String,
    color: [u8; 3],
    extensions: Vec<String>,
    origin: Option<TagOrigin>,
}

impl From<StoredTag> for Tag {
    fn from(tag: StoredTag) -> Self {
        // Legacy indexes and exports only recorded the displayed name. Keep
        // their previous priority rather than guessing from colors or order.
        Self {
            origin: tag
                .origin
                .unwrap_or_else(|| TagOrigin::from_original_name(&tag.name)),
            name: tag.name,
            color: tag.color,
            extensions: tag.extensions,
        }
    }
}

impl Tag {
    fn new_pending() -> Self {
        Self {
            name: "待处理".into(),
            origin: TagOrigin::Pending,
            color: [239, 68, 68],
            extensions: vec![],
        }
    }

    pub(crate) fn pending_name(tags: &[Self]) -> Option<&str> {
        tags.iter()
            .find(|t| t.origin == TagOrigin::Pending)
            .or_else(|| tags.iter().find(|t| t.name == "待处理"))
            .map(|t| t.name.as_str())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileColor {
    Red,
    Orange,
    Yellow,
    Green,
    Blue,
    Purple,
    Gray,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct Item {
    pub path: PathBuf,
    pub tag: String,
    pub size: u64,
    pub modified: u64,
    pub is_dir: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) restore_id: Option<FileId>,
}

impl Item {
    pub fn from_path(path: &Path) -> Self {
        let mut item = Self {
            path: path.to_owned(),
            ..Self::default()
        };
        if let Ok(meta) = path.metadata() {
            item.update(&meta);
        }
        item
    }

    pub(crate) fn update(&mut self, meta: &Metadata) {
        self.size = if meta.is_file() { meta.len() } else { 0 };
        self.is_dir = meta.is_dir();
        self.modified = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_secs());
    }
}

pub(crate) fn ignored(name: &str) -> bool {
    matches!(
        name,
        "desktop.ini" | ".ds_store" | ".localized" | "thumbs.db" | ".deskdock-meta.json"
    ) || name.starts_with("~$")
}

pub struct DirectoryListing {
    pub items: Vec<Item>,
    pub skipped: usize,
}

pub fn list_dir(path: &Path, cancelled: impl Fn() -> bool) -> io::Result<DirectoryListing> {
    if cancelled() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    let entries = path.read_dir()?.map(|entry| entry.map(|e| e.path()));
    read_entries(entries, cancelled)
}

fn read_entries(
    entries: impl IntoIterator<Item = io::Result<PathBuf>>,
    cancelled: impl Fn() -> bool,
) -> io::Result<DirectoryListing> {
    let mut items = Vec::new();
    let mut skipped = 0;
    let mut entries = entries.into_iter();
    while !cancelled() {
        let Some(entry) = entries.next() else { break };
        // Reading a directory entry can itself have blocked on the drive.
        if cancelled() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let Ok(path) = entry else {
            skipped += 1;
            continue;
        };
        if path
            .file_name()
            .is_some_and(|name| ignored(&name.to_string_lossy().to_lowercase()))
        {
            continue;
        }
        let Ok(meta) = path.metadata() else {
            skipped += 1;
            continue;
        };
        let mut item = Item {
            path,
            ..Item::default()
        };
        item.update(&meta);
        items.push(item);
    }
    if cancelled() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    items.sort_by_cached_key(|i| {
        (
            !i.is_dir,
            i.path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_lowercase(),
        )
    });
    Ok(DirectoryListing { items, skipped })
}

#[derive(Clone, Debug)]
pub struct DesktopEntry {
    pub path: PathBuf,
    pub is_dir: bool,
    /// Only entries without a reason are eligible for manual selection.
    pub reason: Option<String>,
    /// This is the only restriction the user can lift by switching to Copy.
    pub copy_only: bool,
}

impl DesktopEntry {
    pub fn set_copy_mode(&mut self, copy: bool) {
        if self.copy_only {
            self.reason = (!copy).then(|| "映射目录或其上级目录，仅可复制".into());
        }
    }
}

/// The shared desktop may be redirected. Ask Windows without creating it.
#[cfg(windows)]
pub fn public_desktop() -> Option<PathBuf> {
    use std::{ffi::OsString, os::windows::ffi::OsStringExt, ptr};
    use windows_sys::Win32::{
        System::Com::CoTaskMemFree,
        UI::Shell::{FOLDERID_PublicDesktop, SHGetKnownFolderPath, KF_FLAG_DONT_VERIFY},
    };
    let mut raw = ptr::null_mut();
    // The caller must free any returned allocation, including on failure.
    let path = unsafe {
        let hr = SHGetKnownFolderPath(
            &FOLDERID_PublicDesktop,
            KF_FLAG_DONT_VERIFY as u32,
            ptr::null_mut(),
            &mut raw,
        );
        let result = if hr >= 0 && !raw.is_null() {
            let mut len = 0;
            while *raw.add(len) != 0 {
                len += 1;
            }
            let wide = std::slice::from_raw_parts(raw, len);
            Some(PathBuf::from(OsString::from_wide(wide)))
        } else {
            None
        };
        CoTaskMemFree(raw.cast());
        result
    };
    path.or_else(|| std::env::var_os("PUBLIC").map(|p| PathBuf::from(p).join("Desktop")))
        .filter(|p| p.is_absolute())
}

#[cfg(not(windows))]
pub fn public_desktop() -> Option<PathBuf> {
    None
}

fn desktop_reason(name: &str, meta: &Metadata, skip: bool) -> Option<&'static str> {
    if is_link(meta) {
        return Some("链接或重解析点");
    }
    if !meta.is_file() && !meta.is_dir() {
        return Some("特殊文件");
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_SYSTEM, FILE_ATTRIBUTE_TEMPORARY,
        };
        let flags = meta.file_attributes();
        if flags & FILE_ATTRIBUTE_SYSTEM != 0 {
            return Some("系统项目");
        }
        if flags & FILE_ATTRIBUTE_HIDDEN != 0 {
            return Some("隐藏项目");
        }
        if flags & FILE_ATTRIBUTE_TEMPORARY != 0 {
            return Some("临时项目");
        }
    }
    if name.starts_with('.') {
        return Some("名称以点开头");
    }
    let ext = name.rsplit_once('.').map_or("", |p| p.1);
    if name.starts_with("~$")
        || matches!(
            ext,
            "crdownload"
                | "part"
                | "tmp"
                | "download"
                | "opdownload"
                | "filepart"
                | "!qb"
                | "partial"
        )
    {
        return Some("临时文件或未完成的下载");
    }
    if skip && matches!(ext, "lnk" | "url" | "webloc" | "desktop" | "appref-ms") {
        return Some("偏好设置已跳过快捷方式");
    }
    None
}

/// Resolve existing ancestors too, since a new vault may not have been created yet.
fn resolved_guard(path: &Path) -> PathBuf {
    for parent in path.ancestors() {
        if let (Ok(real), Ok(suffix)) = (fs::canonicalize(parent), path.strip_prefix(parent)) {
            return real.join(suffix);
        }
    }
    path.to_owned()
}

fn protected_entry(entry: &Path, guard: &Path, contents: bool) -> bool {
    same_or_child(guard, entry) || (contents && same_or_child(entry, guard))
}

pub fn scan_desktop(
    dir: &Path,
    skip: bool,
    lib: &Library,
    data: &Path,
    exe: Option<&Path>,
) -> Result<Vec<DesktopEntry>, String> {
    DesktopRules::new(lib).scan(dir, skip, data, exe)
}

// Background desktop checks only need the protected roots, never the full index.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DesktopRules {
    root: PathBuf,
    vaults: Vec<PathBuf>,
    mappings: Vec<PathBuf>,
}

impl DesktopRules {
    pub(crate) fn new(lib: &Library) -> Self {
        let mut vaults: Vec<_> = lib.vaults.keys().cloned().collect();
        vaults.sort_unstable();
        Self {
            root: lib.root.clone(),
            vaults,
            mappings: lib.mappings.clone(),
        }
    }
    pub(crate) fn scan(
        &self,
        dir: &Path,
        skip: bool,
        data: &Path,
        exe: Option<&Path>,
    ) -> Result<Vec<DesktopEntry>, String> {
        let mut protected = vec![
            (self.root.as_path(), true, "收纳目录、其内容或上级目录"),
            (data, false, "应用数据目录或其上级目录"),
        ];
        protected.extend(
            self.vaults
                .iter()
                .map(|root| (root.as_path(), true, "其他收纳目录、其内容或上级目录")),
        );
        if let Some(exe) = exe {
            protected.push((exe, false, "正在运行的程序或其上级目录"));
        }
        let resolved = resolved_guard(dir);
        let guards: Vec<_> = protected
            .into_iter()
            .filter(|(p, _, _)| !p.as_os_str().is_empty())
            .map(|(p, contents, label)| (p, resolved_guard(p), contents, label))
            .collect();
        let mut entries = scan_entries(dir, skip, |path| {
            let actual = resolved.join(path.file_name()?);
            guards.iter().find_map(|(target, real, contents, label)| {
                (protected_entry(path, target, *contents)
                    || protected_entry(&actual, real, *contents))
                .then_some(*label)
            })
        })?;
        // Resolve each mapping once. A mapping never overrides a stronger exclusion.
        for mapping in &self.mappings {
            let real = resolved_guard(mapping);
            for entry in &mut entries {
                if entry.is_dir && entry.reason.is_none() {
                    let Some(name) = entry.path.file_name() else {
                        continue;
                    };
                    if same_or_child(mapping, &entry.path)
                        || same_or_child(&real, &resolved.join(name))
                    {
                        entry.copy_only = true;
                        entry.set_copy_mode(false);
                    }
                }
            }
        }
        Ok(entries)
    }
}

fn scan_entries(
    dir: &Path,
    skip: bool,
    protected: impl Fn(&Path) -> Option<&'static str>,
) -> Result<Vec<DesktopEntry>, String> {
    let read_error = |e: io::Error| format!("无法读取桌面目录 {}，{e}", dir.display());
    let mut out = Vec::new();
    for entry in dir.read_dir().map_err(read_error)? {
        // Enumeration errors have no trustworthy filename. Do not present a
        // partial listing as a successful scan.
        let entry = entry.map_err(read_error)?;
        let path = entry.path();
        let guard = protected(&path);
        if let Some(item) = desktop_entry(path, entry.metadata(), skip, guard) {
            out.push(item);
        }
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

fn desktop_entry(
    path: PathBuf,
    metadata: io::Result<Metadata>,
    skip: bool,
    guard: Option<&str>,
) -> Option<DesktopEntry> {
    let (is_dir, reason) = match metadata {
        Ok(meta) => {
            let name = path.file_name()?.to_string_lossy().to_lowercase();
            if meta.is_file() && !is_link(&meta) && ignored(&name) && !name.starts_with("~$") {
                return None;
            }
            let reason = guard.or_else(|| desktop_reason(&name, &meta, skip));
            (meta.is_dir(), reason.map(str::to_owned))
        }
        Err(e) => (false, Some(format!("无法读取文件属性，{e}"))),
    };
    Some(DesktopEntry {
        path,
        is_dir,
        reason,
        copy_only: false,
    })
}

#[cfg(test)]
fn desktop_candidates(dir: &Path, skip: bool) -> Vec<PathBuf> {
    scan_entries(dir, skip, |_| None)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|e| e.reason.is_none().then_some(e.path))
        .collect()
}

/// Use an exclusive temporary file in the destination directory. A failed write
/// cannot truncate the last successfully persisted metadata or index.
pub(crate) fn atomic_write(
    path: &Path,
    write: impl FnOnce(&mut BufWriter<File>) -> io::Result<()>,
) -> io::Result<()> {
    atomic_replace(path, write, || Ok(()))
}

fn atomic_replace(
    path: &Path,
    write: impl FnOnce(&mut BufWriter<File>) -> io::Result<()>,
    before_replace: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let dir = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    fs::create_dir_all(dir)?;
    let (tmp, file) = loop {
        let tmp = dir.join(format!(
            ".tuck-{}-{}.tmp",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        match File::create_new(&tmp) {
            Ok(file) => break (tmp, file),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    };
    let result = (|| {
        let mut out = BufWriter::new(file);
        write(&mut out)?;
        out.flush()?;
        out.get_ref().sync_all()?;
        drop(out);
        before_replace()?;
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

// Keep the exact bytes parsed, including legacy formatting. Clones share
// immutable bytes but advance independently when their own write succeeds.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct JsonSnapshot(Option<Arc<Vec<u8>>>);

impl JsonSnapshot {
    pub(crate) fn load<T: serde::de::DeserializeOwned>(path: &Path) -> io::Result<(T, Self)> {
        let bytes = fs::read(path)?;
        let value = serde_json::from_slice(&bytes)?;
        Ok((value, Self(Some(Arc::new(bytes)))))
    }

    fn verify(&self, path: &Path) -> io::Result<()> {
        match fs::symlink_metadata(path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound && self.0.is_none() => return Ok(()),
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            Ok(meta) if meta.is_file() && !is_link(&meta) => {
                if let Some(old) = &self.0 {
                    if meta.len() == old.len() as u64 && fs::read(path)? == **old {
                        return Ok(());
                    }
                }
            }
            _ => {}
        }
        Err(io::Error::other(
            "检测到外部修改，已暂停写入并保留磁盘数据。请重启后核对",
        ))
    }

    pub(crate) fn save(&mut self, path: &Path, bytes: Vec<u8>) -> io::Result<()> {
        atomic_replace(path, |out| out.write_all(&bytes), || self.verify(path))?;
        self.0 = Some(Arc::new(bytes));
        Ok(())
    }
}

pub(crate) fn is_link(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        meta.is_symlink()
    }
}

fn ordinary(path: &Path) -> io::Result<Metadata> {
    let meta = fs::symlink_metadata(path)?;
    if is_link(&meta) || !(meta.is_file() || meta.is_dir()) {
        return Err(io::Error::other(format!(
            "为保护原文件，跳过链接或特殊文件 {}",
            path.display()
        )));
    }
    Ok(meta)
}

#[cfg(windows)]
fn transfer_file(src: &Path, dst: &Path, copy: bool, directory: bool) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        CopyFileW, MoveFileExW, MOVEFILE_COPY_ALLOWED, MOVEFILE_WRITE_THROUGH,
    };
    let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
    let (from, to) = (wide(src), wide(dst));
    // Both paths are NUL-terminated and survive the call. Never specify
    // MOVEFILE_REPLACE_EXISTING, including during restore.
    let ok = unsafe {
        if copy {
            CopyFileW(from.as_ptr(), to.as_ptr(), 1)
        } else {
            // On different volumes MoveFileExW may copy successfully yet leave
            // the original in place. Check the ability to remove it before copying.
            let moved = MoveFileExW(from.as_ptr(), to.as_ptr(), MOVEFILE_WRITE_THROUGH);
            if moved == 0 && !directory && io::Error::last_os_error().raw_os_error() == Some(17) {
                use std::os::windows::fs::OpenOptionsExt;
                use windows_sys::Win32::Storage::FileSystem::DELETE;
                let access = File::options().access_mode(DELETE).open(src).map_err(|e| {
                    io::Error::new(
                        e.kind(),
                        format!("无法移除原件，请检查权限或关闭占用它的程序（{e}）"),
                    )
                })?;
                drop(access);
                MoveFileExW(
                    from.as_ptr(),
                    to.as_ptr(),
                    MOVEFILE_WRITE_THROUGH | MOVEFILE_COPY_ALLOWED,
                )
            } else {
                moved
            }
        }
    };
    if ok == 0 {
        let e = io::Error::last_os_error();
        if directory && e.raw_os_error() == Some(17) {
            return Err(io::Error::other(
                "文件夹跨盘请使用复制模式，或选择同一磁盘的收纳目录",
            ));
        }
        if e.kind() == io::ErrorKind::PermissionDenied {
            return Err(io::Error::new(
                e.kind(),
                format!("权限不足或文件被占用（{e}）"),
            ));
        }
        return Err(e);
    }
    Ok(())
}

#[cfg(not(windows))]
fn transfer_file(src: &Path, dst: &Path, copy: bool, directory: bool) -> io::Result<()> {
    if copy {
        io::copy(&mut File::open(src)?, &mut File::create_new(dst)?)?;
        Ok(())
    } else if directory {
        fs::create_dir(dst)?;
        fs::rename(src, dst)
    } else {
        fs::hard_link(src, dst)?;
        fs::remove_file(src)
    }
}

fn transfer(src: &Path, dst: &Path, copy: bool) -> io::Result<()> {
    let directory = ordinary(src)?.is_dir();
    if directory && copy {
        // Do not follow a child junction, or delete a partial copy recursively
        // on failure. The source is always intact.
        fs::create_dir(dst)?;
        for child in src.read_dir()? {
            let child = child?;
            transfer(&child.path(), &dst.join(child.file_name()), true)?;
        }
        Ok(())
    } else {
        transfer_file(src, dst, copy, directory)
    }
}

/// Compare Windows paths independently of displayed case and the extended
/// spelling returned by canonicalize. This also works for offline paths.
pub(crate) fn path_key(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let text = path.to_string_lossy().replace('/', "\\").to_lowercase();
        if let Some(unc) = text.strip_prefix(r"\\?\unc\") {
            return PathBuf::from(format!(r"\\{unc}"));
        }
        if let Some(drive) = text.strip_prefix(r"\\?\") {
            if drive.as_bytes().get(1) == Some(&b':') {
                return PathBuf::from(drive);
            }
        }
        PathBuf::from(text)
    }
    #[cfg(not(windows))]
    path.to_owned()
}

pub(crate) fn same_path(a: &Path, b: &Path) -> bool {
    a == b || path_key(a) == path_key(b)
}

pub(crate) fn same_or_child(path: &Path, parent: &Path) -> bool {
    path.starts_with(parent) || path_key(path).starts_with(path_key(parent))
}

/// Keep the spelling of child components when a parent was selected by
/// another spelling (e.g. a mapping with a differently capitalized name).
pub(crate) fn relative_to<'a>(path: &'a Path, parent: &Path) -> Option<&'a Path> {
    if let Ok(suffix) = path.strip_prefix(parent) {
        return Some(suffix);
    }
    let key = path_key(path);
    let suffix_len = key
        .strip_prefix(path_key(parent))
        .ok()?
        .components()
        .count();
    let mut components = path.components();
    for _ in suffix_len..components.clone().count() {
        components.next()?;
    }
    Some(components.as_path())
}

fn validate_component(name: &str) -> Result<(), &'static str> {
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
    Ok(())
}

pub(crate) fn validate_folder_name(name: &str) -> Result<(), &'static str> {
    validate_component(name)?;
    if ignored(&name.to_ascii_lowercase()) {
        return Err("此名称由 Tuck In 保留");
    }
    Ok(())
}

pub(crate) fn valid_tag(name: &str) -> bool {
    // Old virtual labels may use app-reserved names such as ~$Draft.
    // New tags and all on-disk directories still use validate_folder_name.
    validate_component(name).is_ok()
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
struct Vault {
    items: Vec<Item>,
    origins: HashMap<PathBuf, PathBuf>,
}

pub(crate) type FileId = (u64, [u8; 16]);

// Keep the original {tag, copy} layout readable. Relocations have no tag,
// so an older build cannot mistake an interrupted move for a collection.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(untagged)]
enum TransferKind {
    Relocate { action: Relocation },
    Collect { tag: String, copy: bool },
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
enum Relocation {
    WithinVault,
    OutsideVault,
    Restore,
}

// The index still describes the original files while this record is present.
// Writes are serialized, so there can be only one pending transfer.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct PendingTransfer {
    src: PathBuf,
    dest: PathBuf,
    #[serde(flatten)]
    kind: TransferKind,
    id: FileId,
    // A known incomplete transfer must not be auto-committed on the next
    // launch, even if one of the two paths has since disappeared.
    #[serde(default)]
    needs_review: bool,
    directory: bool,
    size: u64,
}

impl PendingTransfer {
    fn is_copy(&self) -> bool {
        matches!(self.kind, TransferKind::Collect { copy: true, .. })
    }

    fn destination_id(&self) -> Option<FileId> {
        let file = FileIdentity::read(&self.dest)?;
        if self.directory != file.stamp.directory
            || (!self.directory && self.size != file.stamp.len)
        {
            return None;
        }
        Some(file.id)
    }

    fn review(&self, reason: &str) -> Outcome {
        Outcome::Review(format!(
            "{reason}。请核对 {} 和 {}",
            self.src.display(),
            self.dest.display()
        ))
    }
}

fn ensure_transfer_dir(dir: &Path, changed: &mut bool) -> Result<(), String> {
    if !dir.is_dir() {
        *changed = true;
        fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn absent(path: &Path) -> bool {
    fs::symlink_metadata(path).is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[cfg_attr(test, derive(Default))]
pub struct Library {
    pub root: PathBuf,
    pub tags: Vec<Tag>,
    pub mappings: Vec<PathBuf>,
    pub items: Vec<Item>,
    origins: HashMap<PathBuf, PathBuf>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    file_colors: HashMap<PathBuf, FileColor>,
    #[serde(default)]
    vaults: HashMap<PathBuf, Vault>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending: Option<PendingTransfer>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    shell_pending: Vec<(PathBuf, FileId)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) group_changes: Vec<crate::files::groups::Change>,
    #[serde(skip)]
    sandbox: bool,
    #[serde(skip)]
    color_lookup: std::sync::OnceLock<HashMap<PathBuf, FileColor>>,
    // Set immediately before a filesystem write, including one that may
    // partially succeed. The background worker resets this for each batch.
    #[serde(skip)]
    pub(crate) files_may_have_changed: bool,
    #[serde(skip)]
    config: PathBuf,
    #[serde(skip)]
    snapshot: JsonSnapshot,
    #[serde(skip)]
    error: Option<String>,
}

/// Only indexed files participate. No traversal or access to external volumes.
#[derive(Debug, PartialEq)]
pub struct TagScan {
    root: PathBuf,
    pub files: usize,
    pub changes: Vec<TagChange>,
}

#[derive(Debug, PartialEq)]
pub struct TagChange {
    index: usize,
    pub path: PathBuf,
    pub from: String,
    pub to: String,
    pub unmatched: bool,
    pub selected: bool,
}

impl TagScan {
    pub fn selected(&self) -> usize {
        self.changes.iter().filter(|c| c.selected).count()
    }
}

impl Library {
    #[cfg(test)]
    pub fn load(dir: &Path, default_root: &Path) -> Self {
        Self::load_in(dir, default_root, false)
    }

    pub fn load_in(dir: &Path, default_root: &Path, sandbox: bool) -> Self {
        let config = dir.join("library.json");
        let mut problem = None;
        match JsonSnapshot::load::<Self>(&config) {
            Ok((mut library, snapshot)) => {
                library.config = config;
                library.snapshot = snapshot;
                library.sandbox = sandbox;
                library.recover_transfer();
                library.recover_shell();
                // Present the saved snapshot immediately. MetadataRefresh
                // checks ordinary rows off-thread, separately from recovery.
                return library;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => problem = Some(format!("无法读取 {}，已暂停保存。{e}", config.display())),
        }
        Self {
            config,
            snapshot: JsonSnapshot::default(),
            root: default_root.into(),
            error: problem,
            tags: PRESETS
                .into_iter()
                .map(|(name, rgb, exts)| Tag {
                    origin: TagOrigin::from_original_name(name),
                    name: name.to_owned(),
                    color: [(rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8],
                    extensions: exts
                        .split_whitespace()
                        .map(|ext| format!(".{ext}"))
                        .collect(),
                })
                .collect(),
            mappings: vec![],
            items: vec![],
            origins: HashMap::new(),
            file_colors: HashMap::new(),
            vaults: HashMap::new(),
            pending: None,
            shell_pending: vec![],
            group_changes: vec![],
            sandbox,
            color_lookup: Default::default(),
            files_may_have_changed: false,
        }
    }

    pub fn load_error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn save(&mut self) -> Result<(), String> {
        if let Some(e) = self.load_error() {
            return Err(e.into());
        }
        let bytes = serde_json::to_vec(self).map_err(|e| e.to_string())?;
        self.snapshot
            .save(&self.config, bytes)
            .map_err(|e| format!("无法保存 {}，{e}", self.config.display()))
    }

    // An import published `after` before saving preferences. Undo only
    // our own commit, never a newer backup restored by another process.
    pub(crate) fn rollback_import(&mut self, after: Self) -> Result<(), String> {
        self.snapshot = after.snapshot;
        self.save().inspect_err(|e| self.error = Some(e.clone()))
    }

    pub(crate) fn data_root(&self) -> PathBuf {
        resolved_guard(self.config.parent().unwrap_or(&self.config))
    }

    // Test runs place generated samples below their isolated settings directory.
    // Production runs must protect its entire tree, including disposable caches.
    fn protects_data(&self, resolved: &Path, config: &Path) -> bool {
        same_path(resolved, config)
            || !self.sandbox && same_or_child(resolved, config)
            || self.sandbox && same_or_child(resolved, &config.join("preview-cache-v1"))
    }

    pub fn change_root(&mut self, new: &Path) -> Result<(), String> {
        if !new.is_absolute() || new.to_str().is_none() {
            return Err("请选择完整的目录路径".into());
        }
        if let Some(e) = self.load_error() {
            return Err(e.into());
        }
        let target = resolved_guard(new);
        if self.protects_data(&target, &self.data_root()) {
            return Err("请将收纳目录与应用配置目录分开".into());
        }
        if same_path(&self.root, new) || same_path(&resolved_guard(&self.root), &target) {
            fs::create_dir_all(new).map_err(|e| e.to_string())?;
            return Ok(());
        }
        let stored = self.vaults.keys().find(|p| same_path(p, new)).cloned();
        // Existing legacy vaults must remain selectable to inspect their
        // indexes. Transfers check overlap separately, even after a switch.
        if stored.is_none() {
            let check = |target: &Path| {
                for root in std::iter::once(&self.root).chain(self.vaults.keys()) {
                    if protected_entry(new, root, true)
                        || protected_entry(target, &resolved_guard(root), true)
                    {
                        return Err(format!(
                            "收纳箱不能互相嵌套或重复。请另选与 {} 分开的目录",
                            root.display()
                        ));
                    }
                }
                Ok(())
            };
            check(&target)?;
            fs::create_dir_all(new).map_err(|e| e.to_string())?;
            check(&fs::canonicalize(new).map_err(|e| e.to_string())?)?;
        }
        self.edit(|lib| {
            let prev = Vault {
                items: std::mem::take(&mut lib.items),
                origins: std::mem::take(&mut lib.origins),
            };
            lib.vaults.insert(lib.root.clone(), prev);
            lib.root = stored.as_deref().unwrap_or(new).to_owned();
            if let Some(next) = stored.and_then(|k| lib.vaults.remove(&k)) {
                lib.items = next.items;
                lib.origins = next.origins;
            }
        })
    }

    // Shared by the desktop preview, collection, and rescanning. The bool
    // indicates that no extension matched, even when the fallback was renamed.
    fn classification(&self, path: &Path, directory: bool) -> (&str, bool) {
        let ext = path
            .extension()
            .and_then(|x| x.to_str())
            .unwrap_or_default();
        let matched = self
            .tags
            .iter()
            .filter(|t| {
                !ext.is_empty()
                    && t.extensions.iter().any(|x| {
                        x.trim()
                            .trim_start_matches(['*', '.'])
                            .eq_ignore_ascii_case(ext)
                    })
            })
            .min_by_key(|t| t.origin != TagOrigin::Custom);
        if let Some(rule) = matched {
            return (&rule.name, false);
        }
        if directory {
            if let Some(archive) = self
                .tags
                .iter()
                .find(|t| t.origin == TagOrigin::Archive)
                .or_else(|| self.tags.iter().find(|t| t.name == "归档备份"))
            {
                return (&archive.name, true);
            }
        }
        (Tag::pending_name(&self.tags).unwrap_or("待处理"), true)
    }

    pub(crate) fn classify(&self, path: &Path, directory: bool) -> String {
        self.classification(path, directory).0.to_owned()
    }

    pub fn scan_tags(&self) -> TagScan {
        let mut scan = TagScan {
            root: self.root.clone(),
            files: 0,
            changes: Vec::new(),
        };
        for (index, item) in self.items.iter().enumerate().filter(|(_, i)| !i.is_dir) {
            scan.files += 1;
            let (to, unmatched) = self.classification(&item.path, false);
            if item.tag != to {
                scan.changes.push(TagChange {
                    index,
                    path: item.path.clone(),
                    from: item.tag.clone(),
                    to: to.to_owned(),
                    unmatched,
                    selected: true,
                });
            }
        }
        scan
    }

    pub fn apply_scan(&mut self, scan: &TagScan) -> Result<usize, String> {
        let count = scan.selected();
        if count == 0 {
            return Ok(0);
        }
        // Confirm the exact previewed transition, ignoring only user checkboxes.
        let mut current = self.scan_tags();
        for (now, then) in current.changes.iter_mut().zip(&scan.changes) {
            now.selected = then.selected;
        }
        if &current != scan {
            return Err("收纳记录或后缀规则已变化，请重新扫描标签".into());
        }
        self.edit(|lib| {
            if scan.changes.iter().any(|c| c.selected && c.unmatched)
                && Tag::pending_name(&lib.tags).is_none()
            {
                lib.tags.push(Tag::new_pending());
            }
            for row in scan.changes.iter().filter(|c| c.selected) {
                row.to.clone_into(&mut lib.items[row.index].tag);
            }
        })?;
        Ok(count)
    }

    pub(crate) fn unique(&self, dir: &Path, source: &Path, directory: bool) -> io::Result<PathBuf> {
        let name = source.file_name().ok_or(io::ErrorKind::InvalidInput)?;
        let stem = if directory {
            name
        } else {
            source.file_stem().unwrap_or(name)
        };
        for n in 0..100000 {
            let mut candidate = dir.join(name);
            if n > 0 {
                let mut unique = stem.to_owned();
                unique.push(format!(" ({n})"));
                if !directory {
                    if let Some(ext) = source.extension() {
                        unique.push(".");
                        unique.push(ext);
                    }
                }
                candidate.set_file_name(unique);
            }
            // A temporarily missing directory can still have indexed descendants.
            if !candidate.try_exists()? {
                let key = path_key(&candidate);
                let reserved = self
                    .items
                    .iter()
                    .chain(self.vaults.values().flat_map(|vault| &vault.items))
                    .map(|item| &item.path)
                    .chain(self.file_colors.keys())
                    .any(|path| {
                        let path = path_key(path);
                        path == key || directory && path.starts_with(&key)
                    });
                if !reserved {
                    return Ok(candidate);
                }
            }
        }
        Err(io::Error::other("同名文件过多"))
    }

    // Keep fixture setup terse while production callers handle every outcome.
    #[cfg(test)]
    pub fn collect(
        &mut self,
        src: &Path,
        tag: Option<&str>,
        copy: bool,
        subfolders: bool,
    ) -> Result<PathBuf, String> {
        Self::fixture_path(self.collect_checked(src, tag, copy, subfolders, None)?)
    }

    #[cfg(test)]
    pub fn restore(&mut self, path: &Path) -> Result<PathBuf, String> {
        let original = FileIdentity::read(path).ok_or("文件不可用")?;
        Self::fixture_path(self.restore_checked(path, &original)?)
    }

    #[cfg(test)]
    fn move_to(&mut self, path: &Path, dir: &Path) -> Result<PathBuf, String> {
        let original = FileIdentity::read(path).ok_or("文件不可用")?;
        Self::fixture_path(self.move_to_checked(
            path,
            dir,
            &original,
            FileIdentity::directory_id(dir)?,
        )?)
    }

    #[cfg(test)]
    fn fixture_path(outcome: Outcome) -> Result<PathBuf, String> {
        match outcome {
            Outcome::Moved(p) | Outcome::Copied(p) | Outcome::Tagged(p) | Outcome::Restored(p) => {
                Ok(p)
            }
            Outcome::Review(message) => Err(message),
            other => panic!("unexpected transfer outcome {other:?}"),
        }
    }

    pub(crate) fn collect_checked(
        &mut self,
        src: &Path,
        tag: Option<&str>,
        copy: bool,
        subfolders: bool,
        expected: Option<&FileIdentity>,
    ) -> Result<Outcome, String> {
        if let Some(e) = self.load_error() {
            return Err(e.into());
        }
        let src = std::path::absolute(src).map_err(|e| e.to_string())?;
        let original = FileIdentity::read(&src).ok_or("无法确认收纳项目的身份")?;
        if expected.is_some_and(|expected| *expected != original) {
            return Err("项目已变化，请重新选择".into());
        }
        let meta = ordinary(&src).map_err(|e| e.to_string())?;
        let explicit = tag.filter(|s| !s.is_empty());
        let tag = explicit.map_or_else(|| self.classify(&src, meta.is_dir()), str::to_owned);
        let missing = !self.tags.iter().any(|t| t.name == tag);
        let add_pending = missing && explicit.is_none() && tag == "待处理";
        if missing && !add_pending {
            return Err("无效的标签".into());
        }
        if src.to_str().is_none() || src.file_name().is_none() || !self.root.is_absolute() {
            return Err("请选择有效的收纳路径".into());
        }
        let source = fs::canonicalize(&src).map_err(|e| e.to_string())?;
        let config = self.data_root();
        // A previous scan or a direct drop may predate a vault switch.
        if self.touches_inactive_vault(&src, &source, true) {
            return Err("不能收纳其他收纳目录、其内容或上级目录".into());
        }
        if same_or_child(&self.root, &src)
            || same_or_child(&config, &source)
            || self.protects_data(&source, &config)
            || source.parent() == Some(&config)
            || self.protects_data(&resolved_guard(&self.root), &config)
        {
            return Err("不能收纳保存目录、配置文件或它们的上级目录".into());
        }
        // Old versions accepted overlapping roots. Keep their indexes intact
        // and reject new transfers before creating a tag directory there.
        if self.touches_inactive_vault(&self.root, &resolved_guard(&self.root), true) {
            return Err("当前收纳箱与其他收纳箱重叠，请先切换到独立目录".into());
        }
        ensure_transfer_dir(&self.root, &mut self.files_may_have_changed)?;
        let root = fs::canonicalize(&self.root).map_err(|e| e.to_string())?;
        if self.protects_data(&root, &config) || same_or_child(&root, &source) {
            return Err("不能收纳到配置目录或文件夹自身".into());
        }
        let existing = same_or_child(&source, &root);
        if existing {
            self.edit(|lib| {
                if add_pending {
                    lib.tags.push(Tag::new_pending());
                }
                if let Some(item) = lib
                    .items
                    .iter_mut()
                    .find(|item| same_path(&item.path, &src))
                {
                    item.tag = tag;
                } else {
                    let mut item = Item {
                        path: src.clone(),
                        tag,
                        ..Item::default()
                    };
                    item.update(&meta);
                    lib.items.insert(0, item);
                }
            })?;
            return Ok(Outcome::Tagged(src));
        }
        if !copy && self.protects_mapping(&src, &source) {
            return Err("不能移动映射目录或其上级目录，请改用复制".into());
        }
        let mut dir = self.root.clone();
        if subfolders {
            validate_folder_name(&tag).map_err(|e| format!("请先重命名标签「{tag}」。{e}"))?;
            dir.push(&tag);
            if self.protects_data(&resolved_guard(&dir), &config) {
                return Err("不能将项目放入应用配置目录".into());
            }
            ensure_transfer_dir(&dir, &mut self.files_may_have_changed)?;
            ordinary(&dir).map_err(|e| e.to_string())?;
            if self.protects_data(&resolved_guard(&dir), &config) {
                return Err("不能将项目放入应用配置目录".into());
            }
        }
        let dest = self
            .unique(&dir, &src, meta.is_dir())
            .map_err(|e| e.to_string())?;
        self.run_transfer(
            src,
            dest,
            &original,
            TransferKind::Collect { tag, copy },
            None,
        )
    }

    fn run_transfer(
        &mut self,
        src: PathBuf,
        dest: PathBuf,
        original: &FileIdentity,
        kind: TransferKind,
        destination_id: Option<FileId>,
    ) -> Result<Outcome, String> {
        if let Some(message) = self.load_error() {
            return Err(message.to_owned());
        }
        let resolved = resolved_guard(&dest);
        if self.protects_data(&resolved, &self.data_root()) {
            return Err("不能将项目放入应用配置目录".into());
        }
        if self.touches_inactive_vault(&dest, &resolved, true) {
            return Err("目标位置与其他收纳箱重叠，请另选目录".into());
        }
        self.pending = Some(PendingTransfer {
            src,
            dest,
            kind,
            id: original.id,
            needs_review: false,
            directory: original.stamp.directory,
            size: original.stamp.len,
        });
        if let Err(e) = self.save() {
            self.pending = None;
            return Err(e);
        }
        // Check again after the index flush, immediately before the actual transfer.
        let plan = self.pending.take().unwrap();
        let result = if FileIdentity::read(&plan.src).as_ref() != Some(original) {
            Err("项目已变化或无法访问，请重新选择".into())
        } else if destination_id.is_some_and(|id| {
            plan.dest
                .parent()
                .and_then(|dir| FileIdentity::directory_id(dir).ok())
                != Some(id)
        }) {
            Err("目标目录已变化或无法访问，已取消移动".into())
        } else {
            self.files_may_have_changed = true;
            match transfer(&plan.src, &plan.dest, plan.is_copy()) {
                Ok(()) => Ok(self.finish_transfer(&plan)),
                Err(e) if !absent(&plan.dest) => Ok(plan.review(&e.to_string())),
                Err(e) => Err(format!("{e} · 目标位置 {}", plan.dest.display())),
            }
        };
        if let Ok(Outcome::Review(message)) = result {
            let wait = "本次传输需要核对，已暂停后续操作。请重启后核对原位置和目标位置";
            self.pending = Some(PendingTransfer {
                needs_review: true,
                ..plan
            });
            let status = match self.save() {
                Ok(()) => wait.to_owned(),
                Err(e) => format!("{wait}。无法写入核对状态。{e}"),
            };
            self.error = Some(status.clone());
            return Ok(Outcome::Review(format!("{message}。{status}")));
        }
        if let Err(e) = self.save() {
            // The last durable snapshot still has the pending record. Never
            // overwrite it with the next item or retry an unconfirmed move.
            let message = format!("无法确认传输结果，请重启核对。{e}");
            let review = plan.review(&message);
            self.error = Some(message);
            return Ok(review);
        }
        result
    }

    fn finish_transfer(&mut self, plan: &PendingTransfer) -> Outcome {
        let Some(id) = plan.destination_id() else {
            return plan.review("无法确认目标文件");
        };
        if !plan.is_copy() {
            if !absent(&plan.src) {
                return plan.review("无法确认原件已移除");
            }
            if plan.id.0 == id.0 && plan.id != id {
                return plan.review("目标文件身份已变化");
            }
        }
        self.record_transfer(plan, id);
        match plan.kind {
            TransferKind::Collect { copy: true, .. } => Outcome::Copied(plan.dest.clone()),
            TransferKind::Relocate {
                action: Relocation::Restore,
            } => Outcome::Restored(plan.dest.clone()),
            _ => Outcome::Moved(plan.dest.clone()),
        }
    }

    fn record_transfer(&mut self, plan: &PendingTransfer, id: FileId) {
        let PendingTransfer {
            src,
            dest,
            directory,
            ..
        } = plan;
        // A confirmed move invalidates any other vault's reference to this
        // old location. Copies leave the source, and its references, intact.
        if !plan.is_copy() && !self.vaults.is_empty() {
            let old = path_key(src);
            self.retain_inactive(|p| !path_key(p).starts_with(&old));
        }
        self.relocate_file_colors((!plan.is_copy()).then_some(src), dest);
        if *directory || crate::preview::app(src) {
            use crate::files::groups::Change;
            let change = match &plan.kind {
                TransferKind::Relocate {
                    action: Relocation::OutsideVault,
                } => Change::Remove(src.clone()),
                TransferKind::Relocate {
                    action: Relocation::Restore,
                } if !*directory => Change::Remove(src.clone()),
                TransferKind::Collect { copy: true, .. } if *directory => {
                    Change::Remove(dest.clone())
                }
                _ => Change::Move(src.clone(), dest.clone()),
            };
            self.group_changes.push(change);
        }
        let (tag, copy) = match &plan.kind {
            TransferKind::Collect { tag, copy } => (tag, *copy),
            TransferKind::Relocate { action } => {
                match action {
                    Relocation::WithinVault => {
                        self.relocate(src, Some(dest));
                        // A confirmed cross-volume move gives the file a new identity.
                        if id != plan.id {
                            if let Some(item) = self
                                .items
                                .iter_mut()
                                .find(|i| i.path == *dest && i.restore_id == Some(plan.id))
                            {
                                item.restore_id = Some(id);
                            }
                        }
                    }
                    Relocation::OutsideVault => self.relocate(src, None),
                    Relocation::Restore => {
                        self.forget_record(src);
                        if *directory {
                            self.relocate(src, Some(dest));
                        }
                    }
                }
                return;
            }
        };
        self.forget_record(src);
        let mut item = Item::from_path(dest);
        item.tag.clone_from(tag);
        if !copy {
            if *directory {
                self.relocate(src, Some(dest));
            }
            item.restore_id = Some(id);
            self.origins.insert(dest.clone(), src.clone());
        }
        if tag == "待处理" && !self.tags.iter().any(|t| t.name == *tag) {
            self.tags.push(Tag::new_pending());
        }
        self.items.insert(0, item);
    }

    // Recovery only updates metadata. Never move, retry or delete a file
    // based on a record found on disk. A partial copy needs a human check.
    fn recover_transfer(&mut self) {
        let Some(plan) = self.pending.take() else {
            return;
        };
        if !plan.needs_review
            && !plan.is_copy()
            && absent(&plan.src)
            && plan.destination_id() == Some(plan.id)
        {
            self.record_transfer(&plan, plan.id);
        } else if plan.needs_review
            || !absent(&plan.dest)
            || FileIdentity::read(&plan.src).is_none_or(|source| source.id != plan.id)
        {
            self.pending = Some(plan);
            self.error = Some("上次传输中断，请重启核对原件和目标位置".into());
            return;
        }
        if let Err(e) = self.save() {
            self.error = Some(format!("无法保存恢复结果，请重启重试。{e}"));
        }
    }

    pub(crate) fn review_interrupted(
        &mut self,
        confirm: impl FnOnce(String) -> bool,
    ) -> Result<bool, String> {
        if !self.shell_pending.is_empty() {
            return self.review_shell(confirm);
        }
        let Some(plan) = &self.pending else {
            return Ok(true);
        };
        if !confirm(format!(
            "上次传输中断，无法确认文件是否完整。请先核对两处内容。\n\n原位置：{}\n目标位置：{}\n\n确定：保留现有文件和传输前的索引，结束本次记录。\n取消：退出程序，下次启动时重新检查。",
            plan.src.display(), plan.dest.display()
        )) {
            return Ok(false);
        }
        let plan = self.pending.take();
        let error = self.error.take();
        if let Err(e) = self.save() {
            self.pending = plan;
            self.error = error;
            return Err(e);
        }
        Ok(true)
    }

    pub(crate) fn has_record(&self, path: &Path) -> bool {
        self.items.iter().any(|item| same_path(&item.path, path))
    }

    fn forget_record(&mut self, path: &Path) {
        let key = path_key(path);
        self.items.retain(|item| path_key(&item.path) != key);
        self.origins.retain(|p, _| path_key(p) != key);
    }

    fn origin(&self, path: &Path) -> Option<&PathBuf> {
        self.origins.get(path).or_else(|| {
            self.origins
                .iter()
                .find_map(|(p, origin)| same_path(p, path).then_some(origin))
        })
    }

    pub(crate) fn has_origin(&self, path: &Path) -> bool {
        self.origin(path).is_some()
    }

    // Pre-1.6.13 entries store only the original path. Bind them to the
    // current object only after the user has checked both paths.
    pub(crate) fn confirm_legacy_restore(
        &mut self,
        path: &Path,
        confirm: impl FnOnce(String) -> bool,
    ) -> Result<bool, String> {
        let Some(origin) = self.origin(path).cloned() else {
            return Ok(true);
        };
        let item = self
            .items
            .iter_mut()
            .find(|item| same_path(&item.path, path))
            .ok_or("找不到收纳记录")?;
        if item.restore_id.is_some() {
            return Ok(true);
        }
        let identity = FileIdentity::read(path).ok_or("无法核对旧版文件，请检查文件是否可用")?;
        if !confirm(format!("旧版记录没有保存文件身份。请确认当前项目就是原先收纳的项目。\n\n当前：{}\n原位置：{}\n\n继续还原？", path.display(), origin.display())) {
            return Ok(false);
        }
        item.restore_id = Some(identity.id);
        Ok(true)
    }

    pub(crate) fn restore_checked(
        &mut self,
        path: &Path,
        original: &FileIdentity,
    ) -> Result<Outcome, String> {
        let origin = self
            .origin(path)
            .cloned()
            .ok_or("仅移动收纳的文件可以还原")?;
        self.check_source(path)?;
        let expected = self
            .items
            .iter()
            .find(|i| same_path(&i.path, path))
            .and_then(|i| i.restore_id)
            .ok_or("缺少文件身份，请先核对旧版收纳记录")?;
        let parent = origin.parent().ok_or("原位置无效")?;
        if original.id != expected {
            return Err("文件身份已变化或无法确认，已取消还原。请检查同名文件".into());
        }
        let actual = resolved_guard(parent);
        if self.touches_inactive_vault(parent, &actual, false) {
            return Err("原位置已属于其他收纳箱，已取消还原".into());
        }
        if !origin.is_absolute()
            || same_or_child(parent, path)
            || self.protects_data(&actual, &self.data_root())
        {
            return Err("原位置无效".into());
        }
        ensure_transfer_dir(parent, &mut self.files_may_have_changed)?;
        let dest = self
            .unique(parent, &origin, original.stamp.directory)
            .map_err(|e| e.to_string())?;
        self.run_transfer(
            path.to_owned(),
            dest,
            original,
            TransferKind::Relocate {
                action: Relocation::Restore,
            },
            None,
        )
    }

    fn edit(&mut self, change: impl FnOnce(&mut Self)) -> Result<(), String> {
        let mut next = self.clone();
        change(&mut next);
        next.save()?;
        *self = next;
        Ok(())
    }

    pub(crate) fn save_group_changes(
        &mut self,
        changes: Vec<crate::files::groups::Change>,
    ) -> Result<(), String> {
        self.edit(|lib| lib.group_changes = changes)
    }

    pub(crate) fn add_mapping(&mut self, path: PathBuf) -> Result<(), String> {
        if self.mappings.iter().any(|p| same_path(p, &path)) {
            return Err("该文件夹已经映射".into());
        }
        self.edit(|lib| lib.mappings.push(path))
    }

    pub(crate) fn remove_mapping(&mut self, index: usize) -> Result<(), String> {
        if index >= self.mappings.len() {
            return Err("找不到映射目录".into());
        }
        self.edit(|lib| {
            lib.mappings.remove(index);
        })
    }

    pub(crate) fn reorder_tag(&mut self, from: usize, to: usize) -> Result<(), String> {
        if from >= self.tags.len() || to >= self.tags.len() {
            return Err("找不到标签".into());
        }
        self.edit(|lib| {
            let tag = lib.tags.remove(from);
            lib.tags.insert(to, tag);
        })
    }

    pub fn file_colors(&self) -> &HashMap<PathBuf, FileColor> {
        &self.file_colors
    }

    // Keep original spellings in JSON. Only build the case-insensitive
    // index when an exact lookup fails, never rescan all marks per card.
    pub(crate) fn file_color(&self, path: &Path) -> Option<FileColor> {
        if self.file_colors.is_empty() {
            return None;
        }
        self.file_colors.get(path).copied().or_else(|| {
            self.color_lookup
                .get_or_init(|| {
                    self.file_colors
                        .iter()
                        .map(|(p, &color)| (path_key(p), color))
                        .collect()
                })
                .get(&path_key(path))
                .copied()
        })
    }

    pub fn set_file_colors(
        &mut self,
        paths: &[PathBuf],
        color: Option<FileColor>,
    ) -> Result<usize, String> {
        if paths.is_empty() {
            return Err("请选择文件".into());
        }
        let selected: HashMap<_, _> = paths.iter().map(|p| (path_key(p), p)).collect();
        for path in selected.values() {
            self.check_source(path)
                .map_err(|error| format!("{} · {error}", path.display()))?;
        }
        let count = selected.len();
        if selected.values().all(|path| self.file_color(path) == color) {
            return Ok(count);
        }
        self.edit(|lib| {
            lib.color_lookup.take();
            lib.file_colors
                .retain(|p, _| !selected.contains_key(&path_key(p)));
            if let Some(color) = color {
                lib.file_colors
                    .extend(selected.into_values().map(|p| (p.clone(), color)));
            }
        })?;
        Ok(count)
    }

    fn relocate_file_colors(&mut self, src: Option<&Path>, dst: &Path) {
        self.color_lookup.take();
        let mut moved = Vec::new();
        self.file_colors.retain(|path, color| {
            if let Some(rest) = src.and_then(|src| relative_to(path, src)) {
                let target = if rest.as_os_str().is_empty() {
                    dst.to_owned()
                } else {
                    dst.join(rest)
                };
                moved.push((target, *color));
                false
            } else {
                // Any old mark at an otherwise unused destination had belonged to a different file.
                !same_or_child(path, dst)
            }
        });
        self.file_colors.extend(moved);
    }

    #[cfg(test)]
    pub fn tag_reference(&mut self, path: &Path, tag: &str) -> Result<(), String> {
        self.tag_references(&[path.to_owned()], tag)
    }

    // A multi-selection is one transaction. Validate every new reference before
    // publishing a single index; retaining a tag never transfers a file.
    pub fn tag_references(&mut self, paths: &[PathBuf], tag: &str) -> Result<(), String> {
        if !tag.is_empty() && !self.tags.iter().any(|t| t.name == tag) {
            return Err("找不到标签".into());
        }
        let selected: std::collections::HashSet<_> = paths.iter().map(|p| path_key(p)).collect();
        let mut missing = selected.clone();
        for item in &self.items {
            missing.remove(&path_key(&item.path));
        }
        if tag.is_empty() && !missing.is_empty() {
            return Err("请选择已有标签".into());
        }
        let mut added = Vec::with_capacity(missing.len());
        for path in paths {
            if missing.remove(&path_key(path)) {
                let meta = ordinary(path).map_err(|e| format!("{} · {e}", path.display()))?;
                let mut item = Item {
                    path: path.clone(),
                    tag: tag.into(),
                    ..Item::default()
                };
                item.update(&meta);
                added.push(item);
            }
        }
        self.edit(|lib| {
            for item in &mut lib.items {
                if selected.contains(&path_key(&item.path)) {
                    tag.clone_into(&mut item.tag);
                }
            }
            lib.items.splice(..0, added);
        })
    }

    fn protects_mapping(&self, path: &Path, resolved: &Path) -> bool {
        self.mappings.iter().any(|mapping| {
            same_or_child(mapping, path) || same_or_child(&resolved_guard(mapping), resolved)
        })
    }

    // Moving a parent would relocate a vault. Dropping beside a vault is safe.
    fn touches_inactive_vault(&self, path: &Path, resolved: &Path, include_parents: bool) -> bool {
        let touches = |p: &Path, root: &Path| {
            same_or_child(p, root) || include_parents && same_or_child(root, p)
        };
        self.vaults
            .keys()
            .any(|root| touches(path, root) || touches(resolved, &resolved_guard(root)))
    }

    pub fn check_source(&self, path: &Path) -> Result<(), String> {
        if let Some(msg) = self.load_error() {
            return Err(msg.into());
        }
        ordinary(path).map_err(|e| e.to_string())?;
        let src = fs::canonicalize(path).map_err(|e| e.to_string())?;
        let config = self.data_root();
        let vault = resolved_guard(&self.root);
        if !path.is_absolute()
            || path.file_name().is_none()
            || path.to_str().is_none()
            || same_or_child(&vault, &src)
            || same_or_child(&config, &src)
            || self.protects_data(&src, &config)
            || src.parent() == Some(&config)
            || std::env::current_exe().is_ok_and(|exe| same_or_child(&resolved_guard(&exe), &src))
            || self.protects_mapping(path, &src)
            || self.touches_inactive_vault(path, &src, true)
        {
            return Err(
                "不能操作收纳箱根目录、其他收纳箱的内容、映射根目录、程序或配置文件".into(),
            );
        }
        Ok(())
    }

    pub(crate) fn move_to_checked(
        &mut self,
        src: &Path,
        dir: &Path,
        original: &FileIdentity,
        destination_id: FileId,
    ) -> Result<Outcome, String> {
        self.check_source(src)?;
        if FileIdentity::directory_id(dir)? != destination_id {
            return Err("目标目录已变化，已取消移动".into());
        }
        let dest = fs::canonicalize(dir).map_err(|e| e.to_string())?;
        let source = fs::canonicalize(src).map_err(|e| e.to_string())?;
        if !dir.is_absolute() || !ordinary(dir).is_ok_and(|m| m.is_dir()) || dir.to_str().is_none()
        {
            return Err("目标目录不可用".into());
        }
        if self.touches_inactive_vault(dir, &dest, false) {
            return Err("请先切换到目标收纳箱，再移入文件".into());
        }
        if self.protects_data(&dest, &self.data_root()) {
            return Err("不能将项目放入应用配置目录".into());
        }
        if same_or_child(&dest, &source) {
            return Err("不能移入自身或子文件夹".into());
        }
        if source.parent() == Some(dest.as_path()) {
            return Err("已在此文件夹中".into());
        }
        let dst = self
            .unique(dir, src, original.stamp.directory)
            .map_err(|e| e.to_string())?;
        let action = if same_or_child(&dest, &resolved_guard(&self.root)) {
            Relocation::WithinVault
        } else {
            Relocation::OutsideVault
        };
        self.run_transfer(
            src.to_owned(),
            dst,
            original,
            TransferKind::Relocate { action },
            Some(destination_id),
        )
    }

    // Rebase whole subtrees, including independently tagged or restorable children.
    fn relocate(&mut self, src: &Path, dst: Option<&Path>) {
        self.items.retain_mut(|i| {
            let Some(rest) = relative_to(&i.path, src) else {
                return true;
            };
            let origin = self.origins.remove(&i.path);
            let Some(dst) = dst else { return false };
            i.path = if rest.as_os_str().is_empty() {
                dst.to_owned()
            } else {
                dst.join(rest)
            };
            if let Some(p) = origin {
                self.origins.insert(i.path.clone(), p);
            }
            true
        });
    }

    fn retain_inactive(&mut self, keep: impl Fn(&Path) -> bool) {
        for vault in self.vaults.values_mut() {
            vault.items.retain(|i| keep(&i.path));
            vault.origins.retain(|p, _| keep(p));
        }
    }

    // A shell drop may be cancelled, copied, moved, or only partially completed.
    #[cfg(test)]
    pub fn reconcile(&mut self, paths: &[PathBuf]) -> Result<usize, String> {
        let gone: Vec<_> = paths
            .iter()
            .filter(|p| fs::symlink_metadata(p).is_err_and(|e| e.kind() == io::ErrorKind::NotFound))
            .collect();
        self.forget_gone(&gone)
    }

    pub(super) fn forget_gone(&mut self, gone: &[&PathBuf]) -> Result<usize, String> {
        let removed: std::collections::HashSet<_> = gone.iter().map(|p| path_key(p)).collect();
        let keep = |p: &Path| {
            removed.is_empty() || !path_key(p).ancestors().any(|root| removed.contains(root))
        };
        if !self.shell_pending.is_empty()
            || self
                .items
                .iter()
                .chain(self.vaults.values().flat_map(|v| &v.items))
                .any(|i| !keep(&i.path))
            || self.file_colors.keys().any(|path| !keep(path))
        {
            self.edit(|lib| {
                lib.shell_pending.clear();
                lib.group_changes.extend(
                    gone.iter()
                        .map(|path| crate::files::groups::Change::Remove((**path).clone())),
                );
                lib.color_lookup.take();
                lib.retain_inactive(keep);
                lib.items.retain(|i| keep(&i.path));
                lib.origins.retain(|p, _| keep(p));
                lib.file_colors.retain(|path, _| keep(path));
            })?;
        }
        Ok(gone.len())
    }

    pub fn forget(&mut self, path: &Path) -> Result<(), String> {
        if !self.has_record(path) {
            return Err("找不到收纳记录".into());
        }
        self.edit(|lib| {
            lib.forget_record(path);
            if crate::preview::app(path) {
                lib.group_changes
                    .push(crate::files::groups::Change::Remove(path.to_owned()));
            }
        })
    }

    #[cfg(test)]
    pub fn retag(&mut self, path: &Path, tag: &str) -> Result<(), String> {
        if !tag.is_empty() && !self.tags.iter().any(|t| t.name == tag) {
            return Err("找不到标签".into());
        }
        let index = self
            .items
            .iter()
            .position(|i| i.path == path)
            .ok_or("找不到收纳记录")?;
        self.edit(|lib| lib.items[index].tag = tag.to_owned())
    }

    // The tag list is shared. Keep referenced local rules in their original
    // order after imported rules, and use one spelling in every vault.
    pub(crate) fn merge_import_tags(&mut self, mut tags: Vec<Tag>) {
        let used: std::collections::HashSet<_> = self
            .items
            .iter()
            .chain(self.vaults.values().flat_map(|v| &v.items))
            .map(|item| item.tag.as_str())
            .collect();
        let mut names: HashMap<_, _> = tags
            .iter()
            .map(|tag| (tag.name.to_lowercase(), tag.name.clone()))
            .collect();
        for tag in self
            .tags
            .drain(..)
            .filter(|t| used.contains(t.name.as_str()))
        {
            if let std::collections::hash_map::Entry::Vacant(entry) =
                names.entry(tag.name.to_lowercase())
            {
                entry.insert(tag.name.clone());
                tags.push(tag);
            }
        }
        for item in self
            .items
            .iter_mut()
            .chain(self.vaults.values_mut().flat_map(|v| &mut v.items))
        {
            if let Some(name) = names.get(&item.tag.to_lowercase()) {
                name.clone_into(&mut item.tag);
            }
        }
        self.tags = tags;
    }

    // Store the rule and its references in one commit, including inactive vaults.
    pub fn set_tag(
        &mut self,
        index: Option<usize>,
        mut replacement: Option<Tag>,
    ) -> Result<(), String> {
        if index.is_some_and(|i| i >= self.tags.len()) {
            return Err("找不到标签".into());
        }
        if let Some(tag) = &mut replacement {
            tag.origin = index.map_or(TagOrigin::Custom, |i| self.tags[i].origin);
            validate_folder_name(&tag.name).map_err(|e| format!("标签名无效。{e}"))?;
            let name = tag.name.to_lowercase();
            if self
                .tags
                .iter()
                .enumerate()
                .any(|(i, t)| Some(i) != index && t.name.to_lowercase() == name)
            {
                return Err("请使用合法且不重复的标签名".into());
            }
        }
        self.edit(|lib| {
            if let Some(i) = index {
                let new_name = replacement.as_ref().map_or("", |t| t.name.as_str());
                let old = &lib.tags[i].name;
                if old != new_name {
                    for item in lib
                        .items
                        .iter_mut()
                        .chain(lib.vaults.values_mut().flat_map(|v| &mut v.items))
                    {
                        if item.tag == *old {
                            new_name.clone_into(&mut item.tag);
                        }
                    }
                }
                if let Some(tag) = replacement {
                    lib.tags[i] = tag;
                } else {
                    lib.tags.remove(i);
                }
            } else if let Some(tag) = replacement {
                lib.tags.push(tag);
            }
        })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn stale_library_and_worker_never_overwrite_a_restored_move() {
        fixture(|base| {
            let cfg = base.join("cfg");
            let vault = base.join("vault");
            let mut lib = Library::load(&cfg, &vault);
            let a = base.join("first.txt");
            let b = base.join("second.txt");
            fs::write(&a, "first").unwrap();
            fs::write(&b, "second").unwrap();
            lib.tag_reference(&a, "重要工作").unwrap();
            let mut worker = lib.clone();
            let mut restored = Library::load(&cfg, &vault);
            let dest = restored.collect(&b, None, false, false).unwrap();
            let original = fs::read(&lib.config).unwrap();
            assert!(lib
                .tag_reference(&a, "待处理")
                .unwrap_err()
                .contains("外部修改"));
            assert_eq!(lib.items[0].tag, "重要工作");
            assert!(worker.collect(&a, None, false, false).is_err());
            assert!(a.is_file());
            assert_eq!(fs::read(&lib.config).unwrap(), original);
            assert_eq!(Library::load(&cfg, &vault).restore(&dest).unwrap(), b);
        });
    }

    #[test]
    fn concurrent_creation_same_size_edit_and_removal_block_writes() {
        fixture(|base| {
            let mut lib = Library::load(base, &base.join("vault"));
            let mut other = lib.clone();
            other.save().unwrap();
            assert!(lib.save().is_err());
            let mut stale = other.clone();
            other.mappings.push(base.join("left"));
            other.save().unwrap();
            assert!(stale.save().is_err());
            stale = other.clone();
            other.mappings[0] = base.join("east");
            other.save().unwrap();
            assert!(stale.save().is_err());
            let mut active = Library::load(base, &lib.root);
            assert_eq!(active.mappings, other.mappings);
            fs::remove_file(&active.config).unwrap();
            assert!(active.save().is_err());
            assert!(!active.config.exists());
        });
    }

    #[test]
    fn import_rollback_only_replaces_its_own_change() {
        fixture(|base| {
            let mut lib = Library::load(base, &base.join("vault"));
            lib.save().unwrap();
            for conflict in [false, true] {
                let mut after = lib.clone();
                after.add_mapping(base.join("imported")).unwrap();
                if conflict {
                    let mut other = Library::load(base, &lib.root);
                    other.add_mapping(base.join("restored")).unwrap();
                }
                assert_eq!(lib.rollback_import(after).is_err(), conflict);
                assert_eq!(lib.load_error().is_some(), conflict);
                let disk = Library::load(base, &lib.root);
                assert_eq!(disk.mappings.len(), if conflict { 2 } else { 0 });
            }
        });
    }

    /// A newly-created, uniquely named directory containing generated fixtures only.
    pub fn fixture(run: impl FnOnce(&Path)) {
        static ID: AtomicU64 = AtomicU64::new(0);
        let root = fs::canonicalize("target").unwrap();
        let dir = root.join(format!(
            "tuck-test-{}-{}",
            std::process::id(),
            ID.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&dir).unwrap();
        run(&dir);
        let actual = fs::canonicalize(&dir).unwrap();
        assert_eq!(actual.parent(), Some(root.as_path()));
        assert_eq!(actual, dir);
        fs::remove_dir_all(actual).unwrap();
    }

    #[test]
    fn vault_switch_rejects_parents_children_and_inactive_roots_before_creation() {
        fixture(|base| {
            let first = base.join("first");
            let child = first.join("nested");
            let second = base.join("second");
            let mut lib = Library::load(&base.join("cfg"), &first);
            assert!(lib.change_root(&child).is_err());
            assert!(lib.change_root(base).is_err());
            assert!(!child.exists() && lib.root == first);
            lib.change_root(&second).unwrap();
            assert!(lib.change_root(&child).is_err());
            assert!(!child.exists() && lib.root == second);
            lib.change_root(&first).unwrap();
            assert_eq!(lib.root, first);
        });
    }

    #[test]
    fn legacy_nested_indexes_remain_selectable_but_protected_after_switching_away() {
        fixture(|base| {
            let cfg = base.join("cfg");
            let a = base.join("A");
            let b = a.join("B");
            let c = base.join("C");
            fs::create_dir_all(&b).unwrap();
            let parent_file = a.join("parent.txt");
            let child_file = b.join("child.txt");
            let outside = base.join("outside.txt");
            for path in [&parent_file, &child_file, &outside] {
                fs::write(path, b"keep").unwrap();
            }
            let mut lib = Library::load(&cfg, &a);
            lib.items.push(Item::from_path(&parent_file));
            lib.vaults.insert(
                b.clone(),
                Vault {
                    items: vec![Item::from_path(&child_file)],
                    ..Vault::default()
                },
            );
            lib.change_root(&c).unwrap();
            let mut lib = Library::load(&cfg, &c);
            let new = b.join("unregistered");
            for (root, own, other) in [
                (&a, &parent_file, &child_file),
                (&b, &child_file, &parent_file),
            ] {
                lib.change_root(root).unwrap();
                assert_eq!(lib.items.len(), 1);
                assert_eq!(lib.items[0].path, *own);
                assert!(lib.check_source(other).is_err());
                assert!(lib.collect(&outside, None, false, false).is_err());
                assert!(lib.change_root(&new).is_err());
                assert_eq!(lib.root, *root);
                lib.change_root(&c).unwrap();
            }
            assert!(!new.exists());
            assert_eq!(fs::read(outside).unwrap(), b"keep");
        });
    }

    #[test]
    fn legacy_overlapping_vaults_never_receive_new_files() {
        for parent_active in [false, true] {
            fixture(|base| {
                let cfg = base.join("cfg");
                let parent = base.join("A");
                let child = parent.join("B");
                let (active, old) = if parent_active {
                    (parent, child)
                } else {
                    (child, parent)
                };
                let mut lib = Library::load(&cfg, &active);
                lib.vaults.insert(old, Vault::default());
                lib.save().unwrap();
                let mut lib = Library::load(&cfg, &active);
                let src = base.join("report.csv");
                fs::write(&src, b"keep").unwrap();
                for copy in [true, false] {
                    assert!(lib.collect(&src, None, copy, true).is_err());
                }
                assert!(!active.exists() && lib.items.is_empty());
                assert_eq!(fs::read(&src).unwrap(), b"keep");
                lib.change_root(&base.join("separate")).unwrap();
                let moved = lib.collect(&src, None, false, false).unwrap();
                assert_eq!(lib.restore(&moved).unwrap(), src);
            });
        }
    }

    #[test]
    fn inactive_vault_contents_are_protected_until_the_owner_is_active_again() {
        fixture(|base| {
            let cfg = base.join("cfg");
            let a = base.join("vault-A");
            let b = base.join("vault-B");
            let mut lib = Library::load(&cfg, &a);
            let original = base.join("report.txt");
            fs::write(&original, b"keep").unwrap();
            let stored = lib.collect(&original, None, false, true).unwrap();
            lib.change_root(&b).unwrap();
            let mut lib = Library::load(&cfg, &b);
            for path in [&a, stored.parent().unwrap(), &stored] {
                // Recycle and external drag use this same guard before calling the shell.
                assert!(lib.check_source(path).is_err());
                assert!(lib.move_to(path, &b).is_err());
            }
            let outside = b.join("new.txt");
            fs::write(&outside, b"new").unwrap();
            assert!(lib.move_to(&outside, &a).is_err());
            assert!(lib.move_to(&outside, stored.parent().unwrap()).is_err());
            let sibling = lib.move_to(&outside, base).unwrap();
            assert_eq!(sibling, base.join("new.txt"));
            assert_eq!(fs::read(sibling).unwrap(), b"new");
            assert_eq!(fs::read(&stored).unwrap(), b"keep");
            assert!(lib.items.is_empty());
            lib.change_root(&a).unwrap();
            lib.check_source(&stored).unwrap();
            assert_eq!(lib.restore(&stored).unwrap(), original);
            assert_eq!(fs::read(original).unwrap(), b"keep");
        });
    }

    #[test]
    fn mapped_roots_and_parents_are_copy_only_but_children_still_move() {
        fixture(|base| {
            let cfg = base.join("cfg");
            let mut lib = Library::load(&cfg, &base.join("vault"));
            let desktop = base.join("desktop");
            let parent = desktop.join("work");
            let mapped = parent.join("重要");
            fs::create_dir_all(&mapped).unwrap();
            let child = mapped.join("report.txt");
            fs::write(&child, b"keep").unwrap();
            lib.mappings.push(mapped.clone());
            for (dir, path) in [(&desktop, &parent), (&parent, &mapped)] {
                let rows = scan_desktop(dir, false, &lib, &cfg, None).unwrap();
                assert_eq!(rows.len(), 1);
                assert!(rows[0].copy_only);
                assert!(rows[0].reason.as_deref().unwrap().contains("映射"));
                assert!(lib.check_source(path).is_err());
                assert!(lib.collect(path, None, false, false).is_err());
                assert!(lib.items.is_empty());
            }
            let copy = lib.collect(&parent, None, true, false).unwrap();
            assert_eq!(fs::read(copy.join("重要/report.txt")).unwrap(), b"keep");
            assert_eq!(fs::read(&child).unwrap(), b"keep");
            lib.check_source(&child).unwrap();
            let stored = lib.collect(&child, None, false, false).unwrap();
            assert_eq!(lib.restore(&stored).unwrap(), child);
            assert_eq!(Library::load(&cfg, &lib.root).mappings, [mapped]);
        });
    }

    #[test]
    fn color_batch_counts_distinct_paths_and_rejects_protected_members_atomically() {
        fixture(|base| {
            let cfg = base.join("cfg");
            let root = base.join("vault");
            let mut lib = Library::load(&cfg, &root);
            let path = base.join("Book.pdf");
            fs::write(&path, b"keep").unwrap();
            let paths = [path.clone(), base.join("book.PDF"), path.clone()];
            for _ in 0..2 {
                assert_eq!(lib.set_file_colors(&paths, Some(FileColor::Blue)), Ok(1));
            }
            let index = fs::read(&lib.config).unwrap();
            let bad = [path.clone(), lib.config.clone()];
            assert!(lib.set_file_colors(&bad, None).is_err());
            assert_eq!(lib.file_color(&path), Some(FileColor::Blue));
            assert_eq!(fs::read(&lib.config).unwrap(), index);
            assert_eq!(lib.set_file_colors(&paths, None), Ok(1));
            assert_eq!(fs::read(path).unwrap(), b"keep");
        });
    }

    #[test]
    fn file_colors_persist_without_affecting_files_or_categories() {
        fixture(|base| {
            let config = base.join("cfg");
            let root = base.join("vault");
            let marked = base.join("mapped");
            fs::create_dir(&marked).unwrap();
            let first = marked.join("资料.txt");
            let second = marked.join("notes.md");
            fs::write(&first, b"first").unwrap();
            fs::write(&second, b"second").unwrap();
            let mut lib = Library::load(&config, &root);
            lib.mappings.push(marked);
            lib.tag_reference(&first, "重要工作").unwrap();
            let before: serde_json::Value =
                serde_json::from_slice(&fs::read(&lib.config).unwrap()).unwrap();
            assert!(before.get("file_colors").is_none());
            let mut lib = Library::load(&config, &root);
            let selection = [first.clone(), second.clone(), first.clone()];
            lib.set_file_colors(&selection, Some(FileColor::Red))
                .unwrap();

            let mut lib = Library::load(&config, &root);
            assert_eq!(lib.file_colors().len(), 2);
            assert_eq!(lib.file_colors()[&first], FileColor::Red);
            assert_eq!(lib.file_colors()[&second], FileColor::Red);
            assert_eq!(lib.items.len(), 1);
            assert_eq!(lib.items[0].tag, "重要工作");
            assert_eq!(lib.items[0].path, first);
            assert_eq!(fs::read(&first).unwrap(), b"first");
            assert_eq!(fs::read(&second).unwrap(), b"second");
            assert!(!root.exists());

            let persisted = fs::read(&lib.config).unwrap();
            assert!(lib
                .set_file_colors(
                    &[first.clone(), base.join("missing")],
                    Some(FileColor::Blue)
                )
                .is_err());
            assert_eq!(lib.file_colors()[&first], FileColor::Red);
            assert_eq!(fs::read(&lib.config).unwrap(), persisted);
            lib.set_file_colors(&selection, None).unwrap();
            assert!(Library::load(&config, &root).file_colors().is_empty());
        });
    }

    #[test]
    fn file_colors_follow_a_moved_directory_and_its_children() {
        fixture(|base| {
            let config = base.join("cfg");
            let root = base.join("vault");
            let original = base.join("origin");
            fs::create_dir(&original).unwrap();
            let child = original.join("报告.md");
            fs::write(&child, b"content").unwrap();
            let mut lib = Library::load(&config, &root);
            lib.set_file_colors(std::slice::from_ref(&original), Some(FileColor::Orange))
                .unwrap();
            lib.set_file_colors(std::slice::from_ref(&child), Some(FileColor::Blue))
                .unwrap();
            let collected = lib.collect(&original, None, false, false).unwrap();
            let nested = root.join("nested");
            fs::create_dir(&nested).unwrap();
            let moved = lib.move_to(&collected, &nested).unwrap();
            let mut lib = Library::load(&config, &root);
            assert!(!lib.file_colors().contains_key(&original));
            assert!(!lib.file_colors().contains_key(&collected));
            assert_eq!(lib.file_colors()[&moved], FileColor::Orange);
            assert_eq!(lib.file_colors()[&moved.join("报告.md")], FileColor::Blue);
            assert_eq!(lib.restore(&moved).unwrap(), original);
            let lib = Library::load(&config, &root);
            assert_eq!(lib.file_colors()[&original], FileColor::Orange);
            assert_eq!(lib.file_colors()[&child], FileColor::Blue);
            assert_eq!(lib.file_colors().len(), 2);
            assert_eq!(fs::read(&child).unwrap(), b"content");
        });
    }

    #[test]
    fn renamed_presets_keep_priority_across_upgrade_and_import() {
        fixture(|base| {
            let cfg = base.join("cfg");
            let vault = base.join("vault");
            let mut lib = Library::load(&cfg, &vault);
            lib.save().unwrap();
            // Old local indexes and portable exports had no origin marker.
            let mut legacy = serde_json::to_value(&lib).unwrap();
            for tag in legacy["tags"].as_array_mut().unwrap() {
                tag.as_object_mut().unwrap().remove("origin");
            }
            fs::write(&lib.config, serde_json::to_vec(&legacy).unwrap()).unwrap();
            let mut lib = Library::load(&cfg, &vault);
            let pdf = Path::new("report.PDF");
            let rule = |name: &str| Tag {
                name: name.into(),
                extensions: vec![".pdf".into()],
                ..Tag::default()
            };
            lib.set_tag(None, Some(rule("发票"))).unwrap();
            lib.set_tag(Some(1), Some(rule("办公资料"))).unwrap();
            assert_eq!(lib.classify(pdf, false), "发票");
            let mut saved = Library::load(&cfg, &vault);
            assert_eq!(saved.classify(pdf, false), "发票");
            let exported = serde_json::to_vec(&saved.tags).unwrap();
            saved.merge_import_tags(serde_json::from_slice(&exported).unwrap());
            assert_eq!(saved.classify(pdf, false), "发票");
            // Reusing a freed preset name must not turn a new rule into a preset.
            saved.set_tag(None, Some(rule("文档资料"))).unwrap();
            saved.tags.swap(8, 9);
            saved.save().unwrap();
            assert_eq!(Library::load(&cfg, &vault).classify(pdf, false), "文档资料");
        });
    }

    #[test]
    fn renamed_fallback_agrees_in_preview_collection_and_rescan() {
        fixture(|base| {
            let cfg = base.join("cfg");
            let vault = base.join("vault");
            let mut lib = Library::load(&cfg, &vault);
            let idx = lib.tags.iter().position(|t| t.name == "待处理").unwrap();
            lib.set_tag(
                Some(idx),
                Some(Tag {
                    name: "收件箱".into(),
                    ..Tag::default()
                }),
            )
            .unwrap();
            let mut lib = Library::load(&cfg, &vault);
            let src = base.join("unknown.xxx");
            fs::write(&src, b"keep").unwrap();
            assert_eq!(lib.classify(&src, false), "收件箱");
            let dest = lib.collect(&src, None, true, true).unwrap();
            assert_eq!(dest, vault.join("收件箱").join("unknown.xxx"));
            assert!(lib.scan_tags().changes.is_empty());
            lib.retag(&dest, "应用").unwrap();
            let scan = lib.scan_tags();
            assert!(scan.changes[0].unmatched);
            assert_eq!(scan.changes[0].to, "收件箱");
            lib.apply_scan(&scan).unwrap();
            assert!(!lib.tags.iter().any(|t| t.name == "待处理"));
            assert_eq!(lib.items[0].tag, "收件箱");
            assert_eq!(fs::read(src).unwrap(), b"keep");
        });
    }

    #[test]
    fn missing_pending_is_recreated_only_on_successful_collection() {
        fixture(|base| {
            let cfg = base.join("cfg");
            let vault = base.join("vault");
            let mut lib = Library::load(&cfg, &vault);
            let idx = lib.tags.iter().position(|t| t.name == "待处理").unwrap();
            lib.set_tag(Some(idx), None).unwrap();
            let src = base.join("README");
            fs::write(&src, b"keep").unwrap();
            assert_eq!(lib.classify(&src, false), "待处理");
            assert!(!lib.tags.iter().any(|t| t.name == "待处理"));
            assert!(lib.collect(&src, Some("待处理"), false, true).is_err());
            let blocked = base.join("blocked");
            fs::write(&blocked, b"read-only parent").unwrap();
            let config = std::mem::replace(&mut lib.config, blocked.join("library.json"));
            assert!(lib.collect(&src, None, false, false).is_err());
            lib.config = config;
            assert!(lib.items.is_empty() && src.exists());
            assert!(!lib.tags.iter().any(|t| t.name == "待处理"));
            let dest = lib.collect(&src, None, true, true).unwrap();
            assert_eq!(dest, vault.join("待处理").join("README"));
            let lib = Library::load(&cfg, &vault);
            assert_eq!(lib.tags.iter().filter(|t| t.name == "待处理").count(), 1);
            assert_eq!(lib.items[0].tag, "待处理");
            assert!(lib.scan_tags().changes.is_empty());
        });
    }

    #[test]
    fn legacy_hidden_tag_never_creates_a_hidden_folder() {
        fixture(|base| {
            let cfg = base.join("cfg");
            let vault = base.join("vault");
            let mut lib = Library::load(&cfg, &vault);
            for name in ["~$Draft", "Thumbs.DB", "COM1.txt", "NUL", &"x".repeat(256)] {
                assert!(
                    lib.set_tag(
                        None,
                        Some(Tag {
                            name: name.into(),
                            ..Tag::default()
                        })
                    )
                    .is_err(),
                    "{name}"
                );
            }
            lib.tags.push(Tag {
                name: "~$Draft".into(),
                extensions: vec![".legacy".into()],
                ..Tag::default()
            });
            lib.save().unwrap();
            let mut lib = Library::load(&cfg, &vault);
            let src = base.join("private.legacy");
            fs::write(&src, b"keep").unwrap();
            assert!(lib.collect(&src, None, false, true).is_err());
            assert!(!vault.join("~$Draft").exists());
            assert_eq!(fs::read(&src).unwrap(), b"keep");
            assert!(lib.items.is_empty());
            lib.tag_reference(&src, "~$Draft").unwrap();
            let index = lib.tags.len() - 1;
            lib.set_tag(
                Some(index),
                Some(Tag {
                    name: "Draft".into(),
                    ..lib.tags[index].clone()
                }),
            )
            .unwrap();
            assert_eq!(lib.items[0].tag, "Draft");
        });
    }

    #[test]
    fn moved_subtree_never_lends_inactive_tags_to_replacements() {
        fixture(|dir| {
            let cfg = dir.join("cfg");
            let a = dir.join("vaultA");
            let b = dir.join("vaultB");
            let root = dir.join("mapped");
            let child = root.join("sub/old.txt");
            let sibling = dir.join("mapped-other.txt");
            fs::create_dir_all(child.parent().unwrap()).unwrap();
            fs::create_dir_all(&a).unwrap();
            fs::write(&child, "old").unwrap();
            fs::write(&sibling, "other").unwrap();
            let mut lib = Library::load(&cfg, &a);
            lib.tag_references(&[root.clone(), child.clone(), sibling.clone()], "重要工作")
                .unwrap();
            lib.change_root(&b).unwrap();
            lib.collect(&root, None, true, false).unwrap();
            assert_eq!(lib.vaults[&a].items.len(), 3);
            let dst = lib.move_to(&root, &b).unwrap();
            assert_eq!(fs::read(dst.join("sub/old.txt")).unwrap(), b"old");
            fs::create_dir_all(child.parent().unwrap()).unwrap();
            fs::write(&child, "new").unwrap();
            let mut saved = Library::load(&cfg, &b);
            saved.change_root(&a).unwrap();
            assert_eq!(saved.items.len(), 1);
            assert!(saved.has_record(&sibling));
            assert!(!saved.has_record(&root) && !saved.has_record(&child));
        });
    }

    #[test]
    fn rescan_uses_saved_rules_and_preserves_originals_and_other_vaults() {
        fixture(|base| {
            let data = base.join("cfg");
            let root = base.join("first");
            let mut lib = Library::load(&data, &root);
            let old = base.join("inactive.txt");
            fs::write(&old, b"old").unwrap();
            lib.tag_reference(&old, "重要工作").unwrap();
            lib.change_root(&base.join("current")).unwrap();
            let file = base.join("sample.TXT");
            fs::write(&file, b"hello").unwrap();
            let collected = lib.collect(&file, Some("图片素材"), false, true).unwrap();
            let folder = base.join("folder.txt");
            fs::create_dir(&folder).unwrap();
            lib.tag_reference(&folder, "图片素材").unwrap();
            for name in ["稿件", "笔记"] {
                lib.set_tag(
                    None,
                    Some(Tag {
                        name: name.into(),
                        extensions: vec!["*.txt".into()],
                        ..Tag::default()
                    }),
                )
                .unwrap();
            }
            let disk = fs::read(&lib.config).unwrap();
            let plan = lib.scan_tags();
            assert_eq!(plan.files, 1);
            assert_eq!(plan.changes.len(), 1);
            assert_eq!(plan.changes[0].to, "稿件");
            assert_eq!(lib.classify(&file, false), "稿件");
            assert_eq!(fs::read(&lib.config).unwrap(), disk);
            lib.tags.swap(8, 9);
            assert!(lib.apply_scan(&plan).is_err());
            assert_eq!(fs::read(&lib.config).unwrap(), disk);
            assert_eq!(lib.scan_tags().changes[0].to, "笔记");
            assert_eq!(lib.apply_scan(&lib.scan_tags()).unwrap(), 1);
            let mut lib = Library::load(&data, &root);
            assert!(lib.scan_tags().changes.is_empty());
            assert_eq!(
                lib.items.iter().find(|i| i.path == folder).unwrap().tag,
                "图片素材"
            );
            assert_eq!(fs::read(&collected).unwrap(), b"hello");
            assert_eq!(lib.restore(&collected).unwrap(), file);
            assert_eq!(fs::read(&file).unwrap(), b"hello");
            lib.change_root(&root).unwrap();
            assert_eq!(lib.items[0].tag, "重要工作");
            assert_eq!(fs::read(&old).unwrap(), b"old");
        })
    }

    #[test]
    fn rescan_all_subsets_including_unmatched_and_manual_labels() {
        fixture(|base| {
            let mut source = Library::load(&base.join("cfg"), &base.join("vault"));
            source.tags.retain(|t| t.name != "待处理");
            for name in ["a.pdf", "b.unknown", "README", "d.PnG"] {
                let path = base.join(name);
                fs::write(&path, b"keep").unwrap();
                source.tag_reference(&path, "重要工作").unwrap();
            }
            source.items[0].tag.clear();
            for mask in 0u8..16 {
                let mut lib = Library::load(&base.join("cfg"), &base.join("vault"));
                lib.tags.clone_from(&source.tags);
                lib.items.clone_from(&source.items);
                lib.save().unwrap();
                let mut plan = lib.scan_tags();
                assert_eq!(plan.changes.len(), 4);
                for (i, c) in plan.changes.iter_mut().enumerate() {
                    c.selected = mask & (1 << i) != 0;
                }
                assert_eq!(lib.apply_scan(&plan).unwrap(), mask.count_ones() as usize);
                let saved = Library::load(&base.join("cfg"), &base.join("vault"));
                assert_eq!(
                    saved.tags.iter().filter(|t| t.name == "待处理").count(),
                    usize::from(mask & 6 != 0)
                );
                for (i, item) in saved.items.iter().enumerate() {
                    let expected = if mask & (1 << i) != 0 {
                        match item.path.file_name().unwrap().to_str().unwrap() {
                            "a.pdf" => "文档资料",
                            "d.PnG" => "图片素材",
                            "b.unknown" | "README" => "待处理",
                            _ => panic!("unexpected sample"),
                        }
                    } else {
                        &source.items[i].tag
                    };
                    assert_eq!(item.tag, expected);
                    assert_eq!(fs::read(&item.path).unwrap(), b"keep");
                }
                assert_eq!(saved.scan_tags().changes.len(), 4 - plan.selected());
            }
        })
    }

    #[test]
    fn rescan_rolls_back_on_failed_save_or_changed_rows() {
        fixture(|base| {
            let mut lib = Library::load(&base.join("cfg"), &base.join("vault"));
            let file = base.join("a.txt");
            fs::write(&file, b"keep").unwrap();
            lib.tag_reference(&file, "应用").unwrap();
            let scan = lib.scan_tags();
            lib.retag(&file, "重要工作").unwrap();
            assert!(lib.apply_scan(&scan).is_err());
            let scan = lib.scan_tags();
            let saved = fs::read(&lib.config).unwrap();
            let real = lib.config.clone();
            lib.config = file.join("not-a-directory");
            assert!(lib.apply_scan(&scan).is_err());
            assert_eq!(lib.items[0].tag, "重要工作");
            assert_eq!(fs::read(real).unwrap(), saved);
            assert_eq!(fs::read(file).unwrap(), b"keep");
        })
    }

    #[test]
    fn tag_is_virtual_move_is_physical_and_shell_cancellation_is_safe() {
        fixture(|base| {
            let vault = base.join("vault");
            let mut lib = Library::load(&base.join("cfg"), &vault);
            let dir = base.join("重要");
            fs::create_dir(&dir).unwrap();
            lib.mappings.push(dir.clone());
            let file = base.join("test.txt");
            fs::write(&file, "123").unwrap();
            lib.tag_reference(&file, &lib.tags[0].name.clone()).unwrap();
            assert!(file.exists() && !vault.exists());
            assert_eq!(lib.reconcile(std::slice::from_ref(&file)).unwrap(), 0);
            assert_eq!(lib.items.len(), 1);
            fs::write(dir.join("test.txt"), "old").unwrap();
            let new = lib.move_to(&file, &dir).unwrap();
            assert_eq!(new, dir.join("test (1).txt"));
            assert_eq!(fs::read(new).unwrap(), b"123");
            assert!(!file.exists() && lib.items.is_empty());
            assert!(lib.check_source(&dir).is_err());
        })
    }
    #[test]
    fn inside_move_preserves_restore_and_outside_drop_reconciles() {
        fixture(|base| {
            let vault = base.join("vault");
            let mut lib = Library::load(&base.join("cfg"), &vault);
            let file = base.join("a.txt");
            fs::write(&file, "123").unwrap();
            let src = lib.collect(&file, None, false, false).unwrap();
            let sub = vault.join("sub");
            fs::create_dir(&sub).unwrap();
            assert!(lib.move_to(&sub, &sub).is_err());
            assert!(lib.move_to(&src, &vault).is_err());
            let moved = lib.move_to(&src, &sub).unwrap();
            assert_eq!(lib.restore(&moved).unwrap(), file);
            let src = lib.collect(&file, None, false, false).unwrap();
            fs::rename(&src, &file).unwrap();
            assert_eq!(lib.reconcile(&[src]).unwrap(), 1);
            assert!(lib.items.is_empty() && lib.origins.is_empty());
        })
    }
    #[test]
    fn move_reload_restore_never_overwrites() {
        fixture(|base| {
            let (settings, vault) = (base.join("cfg"), base.join("vault"));
            let mut lib = Library::load(&settings, &vault);
            fs::create_dir(&vault).unwrap();
            let src = base.join("钱谱.PDF");
            let old = vault.join("钱谱.PDF");
            fs::write(&old, b"vault").unwrap();
            fs::write(&src, b"original").unwrap();
            let dest = lib.collect(&src, None, false, false).unwrap();
            assert!(!src.exists());
            assert_eq!(lib.items[0].tag, "文档资料");
            assert_eq!(fs::read(&old).unwrap(), b"vault");
            assert_eq!(fs::read(&dest).unwrap(), b"original");
            lib.retag(&dest, "待处理").unwrap();
            let index = lib.tags.iter().position(|t| t.name == "待处理").unwrap();
            lib.set_tag(
                Some(index),
                Some(Tag {
                    name: "稍后".into(),
                    ..lib.tags[index].clone()
                }),
            )
            .unwrap();
            let mut lib = Library::load(&settings, &vault);
            assert_eq!(lib.items[0].tag, "稍后");
            fs::write(&src, b"outside").unwrap();
            let restored = lib.restore(&dest).unwrap();
            assert_eq!(fs::read(&src).unwrap(), b"outside");
            assert_eq!(fs::read(&restored).unwrap(), b"original");
            assert!(!dest.exists());
            assert!(Library::load(&settings, &vault).items.is_empty());
        });
    }

    #[test]
    fn cancelled_listing_stops_without_returning_partial_entries() {
        use std::cell::Cell;
        let read = Cell::new(0);
        let entries = (0..100).map(|_| {
            read.set(read.get() + 1);
            Err(io::ErrorKind::PermissionDenied.into())
        });
        let result = read_entries(entries, || read.get() >= 3);
        assert!(matches!(result, Err(e) if e.kind() == io::ErrorKind::Interrupted));
        assert_eq!(read.get(), 3);
        fixture(|base| {
            let path = base.join("not-created");
            assert!(matches!(
                list_dir(&path, || true),
                Err(e) if e.kind() == io::ErrorKind::Interrupted
            ));
        });
    }

    #[test]
    fn directory_listing_distinguishes_missing_empty_and_partial_results() {
        fixture(|base| {
            let path = base.join("mapped");
            assert!(
                matches!(list_dir(&path, || false), Err(e) if e.kind() == io::ErrorKind::NotFound)
            );
            fs::create_dir(&path).unwrap();
            let hidden = path.join("desktop.ini");
            fs::write(&hidden, "ignore").unwrap();
            let empty = list_dir(&path, || false).unwrap();
            assert!(empty.items.is_empty() && empty.skipped == 0);
            let readable = path.join("readable.txt");
            fs::write(&readable, b"ok").unwrap();
            let partial = read_entries(
                [
                    Ok(hidden),
                    Err(io::ErrorKind::PermissionDenied.into()),
                    Ok(readable.clone()),
                    Ok(path.join("gone")),
                ],
                || false,
            )
            .unwrap();
            assert_eq!(partial.skipped, 2);
            assert_eq!(partial.items.len(), 1);
            assert_eq!(partial.items[0].path, readable);
            assert_eq!(partial.items[0].size, 2);
        });
    }

    #[test]
    fn folder_copy_move_tags_and_mappings() {
        fixture(|base| {
            let (settings, vault) = (base.join("cfg"), base.join("vault"));
            let mut lib = Library::load(&settings, &vault);
            let src = base.join("样本");
            fs::create_dir(&src).unwrap();
            let child = src.join("test.jpg");
            fs::write(&child, b"content").unwrap();
            lib.tags.push(Tag {
                name: "自定义".into(),
                extensions: vec!["*.JPG".into()],
                color: [1, 2, 3],
                ..Tag::default()
            });
            lib.mappings.push(src.clone());
            let copied = lib.collect(&child, None, true, true).unwrap();
            assert_eq!(copied, vault.join("自定义").join("test.jpg"));
            assert!(lib.restore(&copied).is_err());
            lib.forget(&copied).unwrap();
            assert!(copied.is_file() && child.is_file());
            let linked = Library::load(&settings, &vault);
            assert_eq!(
                list_dir(&linked.mappings[0], || false).unwrap().items[0].path,
                child
            );
            assert!(lib.collect(&vault, None, false, false).is_err());
            assert!(lib.collect(base, None, false, false).is_err());
            assert!(lib
                .set_tag(
                    Some(lib.tags.len() - 1),
                    Some(Tag {
                        name: "..".into(),
                        ..Default::default()
                    })
                )
                .is_err());
            let folder = lib.collect(&src, None, true, true).unwrap();
            assert_eq!(fs::read(folder.join("test.jpg")).unwrap(), b"content");
            assert_eq!(lib.items[0].tag, "归档备份");
            assert!(lib.collect(&src, None, false, true).is_err());
            lib.mappings.clear();
            let moved = lib.collect(&src, None, false, true).unwrap();
            assert!(!src.exists());
            assert_eq!(lib.restore(&moved).unwrap(), src);
            assert!(child.exists());
        });
    }

    fn find_desktop_entry<'a>(entries: &'a [DesktopEntry], name: &str) -> &'a DesktopEntry {
        entries
            .iter()
            .find(|item| item.path.ends_with(name))
            .unwrap()
    }

    #[test]
    fn desktop_scans_keep_identical_names_separate_and_explain_skips() {
        fixture(|base| {
            let lib = Library::load(base, &base.join("vault"));
            let personal = base.join("personal");
            let shared = base.join("shared");
            for dir in [&personal, &shared] {
                fs::create_dir(dir).unwrap();
                fs::write(dir.join("shared.LNK"), b"example").unwrap();
            }
            fs::create_dir(personal.join("folder")).unwrap();
            for name in [".hidden", "~$foo.docx", "file.crdownload", "desktop.ini"] {
                fs::write(personal.join(name), b"sample").unwrap();
            }
            let entries = scan_desktop(&personal, false, &lib, base, None).unwrap();
            assert_eq!(entries.len(), 5);
            let folder = find_desktop_entry(&entries, "folder");
            assert!(folder.is_dir && folder.reason.is_none());
            let shortcut = find_desktop_entry(&entries, "shared.LNK");
            assert!(!shortcut.is_dir && shortcut.reason.is_none());
            assert_eq!(shortcut.path, personal.join("shared.LNK"));
            for name in [".hidden", "~$foo.docx", "file.crdownload"] {
                assert!(find_desktop_entry(&entries, name).reason.is_some());
            }
            let public = scan_desktop(&shared, false, &lib, base, None).unwrap();
            assert_eq!(public.len(), 1);
            assert_eq!(public[0].path, shared.join("shared.LNK"));
            assert!(public[0].reason.is_none());
            let filtered = scan_desktop(&shared, true, &lib, base, None).unwrap();
            assert!(filtered[0].reason.as_deref().unwrap().contains("快捷方式"));
            assert_eq!(
                desktop_candidates(&personal, true),
                vec![folder.path.clone()]
            );
        });
    }

    #[test]
    fn desktop_protects_vault_app_and_their_ancestors() {
        fixture(|base| {
            let desktop = base.join("desk");
            fs::create_dir(&desktop).unwrap();
            for name in ["bin", "state", "vault", "vault-sibling"] {
                fs::create_dir(desktop.join(name)).unwrap();
            }
            let root = desktop.join("vault").join("pending");
            let data = desktop.join("state").join("data");
            let exe = desktop.join("bin").join("sample.exe");
            fs::create_dir(&data).unwrap();
            fs::write(&exe, b"example").unwrap();
            let mut lib = Library::load(&data, &root);
            let entries = scan_desktop(&desktop, false, &lib, &data, Some(&exe)).unwrap();
            for name in ["bin", "state", "vault"] {
                assert!(find_desktop_entry(&entries, name).reason.is_some());
            }
            assert!(find_desktop_entry(&entries, "vault-sibling")
                .reason
                .is_none());
            let bin = scan_desktop(&desktop.join("bin"), false, &lib, &data, Some(&exe)).unwrap();
            assert!(find_desktop_entry(&bin, "sample.exe").reason.is_some());
            lib.root = desktop.clone();
            let inside = scan_desktop(&desktop, false, &lib, &data, None).unwrap();
            assert!(inside.iter().all(|item| item.reason.is_some()));
            assert!(!root.exists());
        });
    }

    #[test]
    fn desktop_reports_directory_and_metadata_errors() {
        fixture(|base| {
            let missing = base.join("missing");
            let file = base.join("file");
            fs::write(&file, b"sample").unwrap();
            let lib = Library::load(base, base);
            for path in [&missing, &file] {
                let error = scan_desktop(path, false, &lib, base, None).unwrap_err();
                assert!(error.contains(&path.display().to_string()));
            }
            let item =
                desktop_entry(missing.clone(), missing.symlink_metadata(), false, None).unwrap();
            assert_eq!(item.path, missing);
            assert!(item.reason.as_deref().unwrap().contains("属性"));
        });
    }

    #[cfg(windows)]
    #[test]
    fn desktop_explains_windows_hidden_attributes() {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_HIDDEN;
        fixture(|base| {
            let dir = base.join("desk");
            fs::create_dir(&dir).unwrap();
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .attributes(FILE_ATTRIBUTE_HIDDEN)
                .open(dir.join("hidden.txt"))
                .unwrap();
            let lib = Library::load(base, &base.join("vault"));
            let entries = scan_desktop(&dir, false, &lib, base, None).unwrap();
            assert_eq!(entries[0].reason.as_deref(), Some("隐藏项目"));
            assert!(desktop_candidates(&dir, false).is_empty());
        });
    }

    #[test]
    fn desktop_filters_and_switch_preserve_origins() {
        fixture(|base| {
            let desktop = base.join("fake-desktop");
            fs::create_dir(&desktop).unwrap();
            for name in [
                "test.lnk",
                "test.jpg",
                "~$a.txt",
                "file.tmp",
                "desktop.ini",
                ".test",
            ] {
                fs::write(desktop.join(name), b"demo").unwrap();
            }
            let src = desktop.join("test.jpg");
            assert_eq!(desktop_candidates(&desktop, true), vec![src.clone()]);
            assert_eq!(desktop_candidates(&desktop, false).len(), 2);
            let (settings, vault) = (base.join("cfg"), base.join("first"));
            let mut lib = Library::load(&settings, &vault);
            let dest = lib.collect(&src, None, false, false).unwrap();
            lib.change_root(&base.join("second")).unwrap();
            assert!(dest.exists() && lib.items.is_empty());
            let mut lib = Library::load(&settings, &vault);
            lib.change_root(&vault).unwrap();
            assert_eq!(lib.items[0].path, dest);
            assert_eq!(lib.restore(&dest).unwrap(), src);
        });
    }

    // All 32 combinations of 5 independent choices, with an exact replay case.
    #[test]
    fn generated_reference_collect_reload_restore() {
        for case in 0_u8..32 {
            fixture(|base| {
                let (copy, folders, reference, collision, tree) = (
                    case & 1 != 0,
                    case & 2 != 0,
                    case & 4 != 0,
                    case & 8 != 0,
                    case & 16 != 0,
                );
                let cfg = base.join("cfg");
                let vault = base.join("vault");
                let mut lib = Library::load(&cfg, &vault);
                let src = base.join("稿件.v2.txt");
                let data = |p: &Path| if tree { p.join("子项") } else { p.to_owned() };
                if tree {
                    fs::create_dir(&src).unwrap();
                }
                fs::write(data(&src), [case]).unwrap();
                if tree {
                    lib.tag_reference(&data(&src), "重要工作").unwrap();
                }
                if reference {
                    lib.tag_reference(&src, "待处理").unwrap();
                }
                let dir = if folders {
                    vault.join("文档资料")
                } else {
                    vault.clone()
                };
                let old = dir.join(src.file_name().unwrap());
                if collision {
                    fs::create_dir_all(&dir).unwrap();
                    fs::write(&old, b"old").unwrap();
                }
                let dst = lib.collect(&src, Some("文档资料"), copy, folders).unwrap();
                assert_eq!(dst.parent(), Some(dir.as_path()), "case {case}");
                assert_eq!(fs::read(data(&dst)).unwrap(), [case]);
                assert_eq!(src.exists(), copy, "case {case}");
                if collision {
                    assert_eq!(fs::read(old).unwrap(), b"old");
                }
                let mut lib = Library::load(&cfg, &vault);
                assert_eq!(lib.items.len(), 1 + usize::from(tree));
                assert!(lib.items.iter().all(|i| i.path.exists()));
                assert_eq!(lib.origins.len(), usize::from(!copy));
                if copy {
                    assert!(lib.restore(&dst).is_err());
                    assert_eq!(fs::read(data(&src)).unwrap(), [case]);
                } else {
                    if collision {
                        fs::write(&src, b"new").unwrap();
                    }
                    let restored = lib.restore(&dst).unwrap();
                    if collision {
                        assert_eq!(fs::read(&src).unwrap(), b"new");
                    }
                    assert_eq!(fs::read(data(&restored)).unwrap(), [case]);
                    let lib = Library::load(&cfg, &vault);
                    assert!(lib.origins.is_empty());
                    assert_eq!(lib.items.len(), usize::from(tree));
                    if tree {
                        assert_eq!(lib.items[0].path, data(&restored));
                    }
                }
            });
        }
    }

    #[test]
    fn failed_mapping_and_tag_order_commits_preserve_protection_and_priority() {
        fixture(|base| {
            let cfg = base.join("cfg");
            let vault = base.join("vault");
            let mut lib = Library::load(&cfg, &vault);
            let folder = base.join("mapped");
            fs::create_dir(&folder).unwrap();
            lib.add_mapping(folder.clone()).unwrap();
            let first = lib.tags[0].name.clone();
            let saved = lib.config.clone();
            lib.config = cfg.join("blocked");
            fs::create_dir(&lib.config).unwrap();
            assert!(lib.remove_mapping(0).is_err());
            assert!(lib.add_mapping(base.join("another")).is_err());
            assert!(lib.reorder_tag(0, 1).is_err());
            assert_eq!(lib.tags[0].name, first);
            assert_eq!(lib.mappings, std::slice::from_ref(&folder));
            assert!(lib.check_source(&folder).is_err());
            lib.config = saved;
            lib.remove_mapping(0).unwrap();
            lib.reorder_tag(0, 1).unwrap();
            let saved = Library::load(&cfg, &vault);
            assert_eq!(saved.tags[1].name, first);
            assert!(saved.mappings.is_empty() && saved.check_source(&folder).is_ok());
        });
    }

    #[test]
    fn tag_edits_use_the_same_unicode_case_rule_as_export() {
        fixture(|base| {
            let cfg = base.join("cfg");
            let vault = base.join("vault");
            let mut lib = Library::load(&cfg, &vault);
            let named = |name: &str| {
                Some(Tag {
                    name: name.into(),
                    ..Tag::default()
                })
            };
            let i = lib.tags.len();
            lib.set_tag(None, named("École")).unwrap();
            assert!(lib.set_tag(None, named("école")).is_err());
            assert!(lib.set_tag(Some(0), named("ÉCOLE")).is_err());
            lib.set_tag(Some(i), named("école")).unwrap();
            let saved = Library::load(&cfg, &vault);
            assert_eq!(saved.tags.len(), i + 1);
            assert_eq!(saved.tags[i].name, "école");
        });
    }

    #[test]
    fn failed_index_commit_rolls_back_tagged_trees() {
        fixture(|base| {
            let cfg = base.join("cfg");
            let vault = base.join("vault");
            let mut lib = Library::load(&cfg, &vault);
            let src = base.join("source");
            let child = src.join("a");
            fs::create_dir(&src).unwrap();
            fs::write(&child, b"keep").unwrap();
            for p in [&src, &child] {
                lib.tag_reference(p, "待处理").unwrap();
            }
            // A directory cannot be replaced with the atomic metadata file.
            lib.config = cfg.join("blocked");
            fs::create_dir(&lib.config).unwrap();
            let before = serde_json::to_vec(&lib).unwrap();
            for copy in [false, true] {
                assert!(lib.collect(&src, None, copy, false).is_err());
                assert_eq!(serde_json::to_vec(&lib).unwrap(), before);
                assert_eq!(fs::read(&child).unwrap(), b"keep");
                assert!(!vault.join("source").exists());
            }
        });
    }

    #[test]
    fn config_files_are_neither_sources_nor_destinations() {
        fixture(|base| {
            let cfg = base.join("cfg");
            fs::create_dir(&cfg).unwrap();
            let mut lib = Library::load(&cfg, &base.join("vault"));
            lib.save().unwrap();
            assert!(lib.change_root(&cfg).is_err());
            for name in [
                "settings.json",
                "calendar.json",
                "groups.json",
                "search-v1.json",
            ] {
                let source = base.join(name);
                let config = cfg.join(name);
                fs::write(&source, b"user").unwrap();
                assert!(lib.move_to(&source, &cfg).is_err());
                assert!(!config.exists());
                fs::write(&config, b"config").unwrap();
                for copy in [true, false] {
                    assert!(lib.collect(&config, None, copy, false).is_err());
                }
                assert_eq!(fs::read(config).unwrap(), b"config");
                assert_eq!(fs::read(source).unwrap(), b"user");
            }
        });
    }

    #[test]
    fn import_keeps_used_rules_in_order_and_unifies_case_across_vaults() {
        fixture(|base| {
            let cfg = base.join("cfg");
            let first = base.join("first");
            let mut lib = Library::load(&cfg, &first);
            let tag = |name: &str| Tag {
                name: name.into(),
                color: [20, 50, 70],
                extensions: vec![".pdf".into()],
                ..Tag::default()
            };
            for name in ["Work", "旧资料", "unused", "新资料"] {
                lib.set_tag(None, Some(tag(name))).unwrap();
            }
            let src = base.join("note.pdf");
            fs::write(&src, b"keep").unwrap();
            let moved = lib.collect(&src, Some("Work"), false, false).unwrap();
            let other = base.join("other.pdf");
            fs::write(&other, b"other").unwrap();
            lib.tag_reference(&other, "旧资料").unwrap();
            lib.change_root(&base.join("second")).unwrap();
            lib.tag_reference(&other, "新资料").unwrap();
            let mut incoming = tag("work");
            incoming.extensions = vec![".log".into()];
            lib.merge_import_tags(vec![incoming]);
            assert!(lib
                .tags
                .iter()
                .map(|t| t.name.as_str())
                .eq(["work", "旧资料", "新资料"]));
            assert_eq!(lib.classify(&other, false), "旧资料");
            assert_eq!(lib.items[0].tag, "新资料");
            lib.save().unwrap();
            let mut lib = Library::load(&cfg, &first);
            lib.change_root(&first).unwrap();
            assert!(lib.items.iter().any(|i| i.path == moved && i.tag == "work"));
            assert!(lib
                .items
                .iter()
                .any(|i| i.path == other && i.tag == "旧资料"));
            assert_eq!(lib.restore(&moved).unwrap(), src);
            assert_eq!(fs::read(src).unwrap(), b"keep");
        });
    }

    #[test]
    fn tag_changes_are_atomic_across_vaults() {
        fixture(|dir| {
            let cfg = dir.join("cfg");
            let roots = [dir.join("first"), dir.join("second")];
            let mut lib = Library::load(&cfg, &roots[0]);
            for root in &roots {
                fs::create_dir(root).unwrap();
                lib.change_root(root).unwrap();
                let path = root.join("sample");
                fs::write(&path, b"keep").unwrap();
                lib.tag_reference(&path, "待处理").unwrap();
            }
            let idx = lib.tags.iter().position(|t| t.name == "待处理").unwrap();
            for invalid in ["..", "文件/夹", "重要工作", "", " x "] {
                let before = fs::read(&lib.config).unwrap();
                assert!(lib
                    .set_tag(
                        Some(idx),
                        Some(Tag {
                            name: invalid.into(),
                            ..Tag::default()
                        })
                    )
                    .is_err());
                assert_eq!(fs::read(&lib.config).unwrap(), before);
            }
            for new_name in ["重新分类", ""] {
                let rule = (!new_name.is_empty()).then(|| Tag {
                    name: new_name.into(),
                    ..Tag::default()
                });
                lib.set_tag(Some(idx), rule).unwrap();
                for root in &roots {
                    lib.change_root(root).unwrap();
                    assert_eq!(lib.items[0].tag, new_name);
                    assert_eq!(fs::read(&lib.items[0].path).unwrap(), b"keep");
                }
            }
        })
    }

    #[test]
    fn atomic_tag_batches_preserve_paths_and_reject_partial_input() {
        fixture(|base| {
            let cfg = base.join("cfg");
            let vault = base.join("vault");
            let mut lib = Library::load(&cfg, &vault);
            let paths: Vec<_> = (0..6).map(|n| base.join(format!("{n}.txt"))).collect();
            for path in &paths {
                fs::write(path, b"original").unwrap();
            }
            for mask in 1u32..64 {
                let mut batch: Vec<_> = paths
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| mask & (1 << i) != 0)
                    .map(|(_, p)| p.clone())
                    .collect();
                batch.push(batch[0].clone());
                lib.tag_references(&batch, "重要工作").unwrap();
                assert_eq!(
                    lib.items.iter().filter(|it| it.tag == "重要工作").count(),
                    mask.count_ones() as usize
                );
                lib.tag_references(&batch, "待处理").unwrap();
                let before = fs::read(&lib.config).unwrap();
                batch.push(base.join("missing"));
                assert!(lib.tag_references(&batch, "重要工作").is_err());
                assert_eq!(before, fs::read(&lib.config).unwrap());
                assert!(lib
                    .items
                    .iter()
                    .all(|it| it.tag == "待处理" && it.path.is_file()));
            }
            assert_eq!(lib.items.len(), paths.len());
            assert!(lib.origins.is_empty() && !vault.exists());
        })
    }

    #[test]
    #[ignore = "compares persisted per-item edits with one batch"]
    fn bench_tags() {
        fixture(|base| {
            let mut lib = Library::load(&base.join("cfg"), &base.join("vault"));
            let paths: Vec<_> = (0..300)
                .map(|n| base.join(format!("sample-{n:03}.txt")))
                .collect();
            for path in &paths {
                fs::write(path, []).unwrap();
            }
            lib.tag_references(&paths, "待处理").unwrap();
            for _ in 0..5 {
                let start = std::time::Instant::now();
                for path in &paths {
                    lib.retag(path, "重要工作").unwrap();
                }
                let sequential = start.elapsed();
                let reference = fs::read(&lib.config).unwrap();
                lib.tag_references(&paths, "待处理").unwrap();
                let start = std::time::Instant::now();
                lib.tag_references(&paths, "重要工作").unwrap();
                let batch = start.elapsed();
                assert_eq!(lib.items.len(), 300);
                assert_eq!(fs::read(&lib.config).unwrap(), reference);
                lib.tag_references(&paths, "待处理").unwrap();
                println!(
                    "tags count=300 old_ns={} new_ns={}",
                    sequential.as_nanos(),
                    batch.as_nanos()
                );
            }
        })
    }

    fn staged(base: &Path, copy: bool) -> (Library, PendingTransfer) {
        let mut lib = Library::load(&base.join("cfg"), &base.join("vault"));
        fs::create_dir(&lib.root).unwrap();
        let src = base.join("report.csv");
        fs::write(&src, b"original").unwrap();
        lib.tag_reference(&src, "应用").unwrap();
        lib.set_file_colors(std::slice::from_ref(&src), Some(FileColor::Red))
            .unwrap();
        let plan = PendingTransfer {
            id: FileIdentity::read(&src).unwrap().id,
            needs_review: false,
            src,
            dest: lib.root.join("report.csv"),
            directory: false,
            size: 8,
            kind: TransferKind::Collect {
                tag: "文档资料".into(),
                copy,
            },
        };
        lib.pending = Some(plan.clone());
        lib.save().unwrap();
        (lib, plan)
    }

    #[test]
    fn a_partial_copy_stays_blocked_until_reviewed_even_after_the_worker_returned() {
        use std::os::windows::fs::OpenOptionsExt;
        fixture(|base| {
            let cfg = base.join("cfg");
            let vault = base.join("vault");
            let mut lib = Library::load(&cfg, &vault);
            let src = base.join("docs");
            fs::create_dir(&src).unwrap();
            let blocked = src.join("locked.txt");
            fs::write(&blocked, b"keep").unwrap();
            let lock = File::options()
                .read(true)
                .share_mode(0)
                .open(&blocked)
                .unwrap();
            let outcome = lib.collect_checked(&src, None, true, false, None).unwrap();
            drop(lock);
            assert!(matches!(outcome, Outcome::Review(_)));
            let partial = vault.join("docs");
            assert!(partial.is_dir() && !partial.join("locked.txt").exists());
            let snapshot = fs::read(&lib.config).unwrap();
            let second = base.join("second.txt");
            fs::write(&second, b"second").unwrap();
            assert!(lib.collect(&second, None, false, false).is_err());
            assert!(second.is_file());
            assert_eq!(snapshot, fs::read(&lib.config).unwrap());
            let mut lib = Library::load(&cfg, &vault);
            assert!(lib.pending.as_ref().is_some_and(|p| p.needs_review));
            assert!(!lib.review_interrupted(|_| false).unwrap());
            let mut lib = Library::load(&cfg, &vault);
            let lock = File::options()
                .read(true)
                .share_mode(1)
                .open(&lib.config)
                .unwrap();
            assert!(lib.review_interrupted(|_| true).is_err());
            assert!(lib.pending.is_some() && lib.load_error().is_some());
            drop(lock);
            assert!(lib.review_interrupted(|_| true).unwrap());
            let lib = Library::load(&cfg, &vault);
            assert!(lib.pending.is_none() && lib.items.is_empty());
            assert!(partial.is_dir() && !partial.join("locked.txt").exists());
            assert_eq!(fs::read(blocked).unwrap(), b"keep");
        });
    }

    #[test]
    fn explicit_review_never_auto_commits_after_a_late_rename() {
        fixture(|base| {
            let (mut lib, plan) = staged(base, false);
            lib.pending.as_mut().unwrap().needs_review = true;
            lib.save().unwrap();
            fs::rename(&plan.src, &plan.dest).unwrap();
            let saved = Library::load(&base.join("cfg"), &lib.root);
            assert!(saved.pending.is_some() && saved.load_error().is_some());
            assert!(saved.has_record(&plan.src) && !saved.has_record(&plan.dest));
        });
    }

    #[test]
    fn offline_windows_names_reserve_files_and_folders_including_case_variants() {
        fixture(|base| {
            let cfg = base.join("cfg");
            let vault = base.join("vault");
            let mut lib = Library::load(&cfg, &vault);
            let src = base.join("Report.pdf");
            fs::write(&src, b"old").unwrap();
            let old = lib.collect(&src, None, false, false).unwrap();
            fs::rename(&old, base.join("elsewhere")).unwrap();
            let src = base.join("report.pdf");
            fs::write(&src, b"new").unwrap();
            let new = lib.collect(&src, None, false, false).unwrap();
            assert_eq!(new, vault.join("report (1).pdf"));
            assert!(!old.exists() && lib.has_origin(&old));
            assert_eq!(fs::read(&new).unwrap(), b"new");
            lib.items
                .push(Item::from_path(&vault.join("Project/Design.txt")));
            assert_eq!(
                lib.unique(&vault, &base.join("project"), true).unwrap(),
                vault.join("project (1)")
            );
            assert!(same_path(
                Path::new(r"\\?\C:\Design\idea"),
                Path::new("c:/design/IDEA")
            ));
            assert!(same_path(
                Path::new(r"\\?\UNC\Server\Files\Report"),
                Path::new(r"\\server\files\report")
            ));
        });
    }

    #[test]
    fn case_variants_share_one_tag_color_origin_and_removed_subtree() {
        fixture(|base| {
            let vault = base.join("vault");
            let mut lib = Library::load(&base.join("cfg"), &vault);
            let src = base.join("Project");
            fs::create_dir(&src).unwrap();
            let nested = src.join("Artwork.PNG");
            let variant = base.join("project/artwork.png");
            fs::write(&nested, b"image").unwrap();
            lib.tag_references(&[nested.clone(), variant.clone()], "应用")
                .unwrap();
            lib.tag_reference(&variant, "待处理").unwrap();
            assert_eq!(lib.items.len(), 1);
            assert_eq!(lib.items[0].tag, "待处理");
            lib.set_file_colors(std::slice::from_ref(&nested), Some(FileColor::Red))
                .unwrap();
            assert_eq!(lib.file_color(&variant), Some(FileColor::Red));
            lib.set_file_colors(std::slice::from_ref(&variant), Some(FileColor::Blue))
                .unwrap();
            assert_eq!(lib.file_colors.len(), 1);
            assert_eq!(lib.file_color(&nested), Some(FileColor::Blue));
            let moved = lib
                .collect(&base.join("project"), None, false, false)
                .unwrap();
            assert!(lib.has_origin(&vault.join("PROJECT")));
            assert!(lib
                .items
                .iter()
                .any(|i| i.path == moved.join("Artwork.PNG")));
            assert_eq!(
                lib.file_color(&moved.join("ARTWORK.png")),
                Some(FileColor::Blue)
            );
            let dest = lib.restore(&vault.join("PROJECT")).unwrap();
            assert_eq!(lib.items.len(), 1);
            assert!(lib.has_record(&variant) && lib.origins.is_empty());
            fs::rename(dest, base.join("Elsewhere")).unwrap();
            assert_eq!(lib.reconcile(&[base.join("PROJECT")]).unwrap(), 1);
            assert!(lib.items.is_empty() && lib.file_colors.is_empty());
            assert_eq!(lib.file_color(&variant), None);
        });
    }

    #[test]
    fn production_data_subtrees_block_move_collect_restore_and_root_changes() {
        fixture(|base| {
            let cfg = base.join("cfg");
            let vault = base.join("vault");
            let cache = cfg.join("preview-cache-v1");
            fs::create_dir_all(&cache).unwrap();
            let src = base.join("memo.txt");
            fs::write(&src, b"keep").unwrap();
            let mut lib = Library::load(&cfg, &vault);
            assert!(lib.move_to(&src, &cache).is_err());
            assert!(lib.change_root(&cache).is_err());
            assert!(lib.change_root(&cfg.join("Other/new")).is_err());
            assert!(!cfg.join("Other").exists());
            lib.root = cache.clone();
            assert!(lib.collect(&src, None, false, true).is_err());
            assert_eq!(fs::read(&src).unwrap(), b"keep");
            lib.root = vault.clone();
            let stored = lib.collect(&src, None, false, false).unwrap();
            lib.origins
                .insert(stored.clone(), cfg.join("backup/new/memo.txt"));
            assert!(lib.restore(&stored).is_err());
            assert!(!cfg.join("backup").exists());
            assert_eq!(fs::read(&stored).unwrap(), b"keep");
            let mut sandbox = Library::load_in(&cfg, &vault, true);
            assert!(sandbox.change_root(&cache).is_err());
            sandbox.change_root(&cfg.join("Demo")).unwrap();
            assert!(!Library::load(&cfg, &vault).sandbox);
        });
    }

    #[test]
    fn unwritable_index_stops_both_move_and_restore_before_transfer() {
        fixture(|base| {
            let cfg = base.join("cfg");
            let vault = base.join("vault");
            let mut lib = Library::load(&cfg, &vault);
            let src = base.join("original.txt");
            fs::write(&src, b"keep").unwrap();
            let stored = lib.collect(&src, None, false, false).unwrap();
            let sub = vault.join("sub");
            fs::create_dir(&sub).unwrap();
            let before = fs::read(&lib.config).unwrap();
            let lock = {
                use std::os::windows::fs::OpenOptionsExt;
                File::options()
                    .read(true)
                    .share_mode(1)
                    .open(&lib.config)
                    .unwrap()
            };
            assert!(lib.move_to(&stored, &sub).is_err());
            assert!(lib.restore(&stored).is_err());
            drop(lock);
            assert_eq!(fs::read(&lib.config).unwrap(), before);
            assert_eq!(fs::read(&stored).unwrap(), b"keep");
            assert!(!sub.join("original.txt").exists() && !src.exists());
            assert!(lib.pending.is_none());
            let moved = lib.move_to(&stored, &sub).unwrap();
            assert_eq!(lib.restore(&moved).unwrap(), src);
        });
    }

    #[test]
    fn interrupted_direct_transfers_recover_index_color_and_exact_destination_once() {
        for action in [
            Relocation::WithinVault,
            Relocation::OutsideVault,
            Relocation::Restore,
        ] {
            fixture(|base| {
                let cfg = base.join("cfg");
                let vault = base.join("vault");
                let mut lib = Library::load(&cfg, &vault);
                let src = base.join("original.txt");
                fs::write(&src, b"keep").unwrap();
                let stored = lib.collect(&src, None, false, false).unwrap();
                lib.set_file_colors(std::slice::from_ref(&stored), Some(FileColor::Blue))
                    .unwrap();
                let folder = match action {
                    Relocation::WithinVault => vault.join("sub"),
                    Relocation::OutsideVault => base.join("mapped"),
                    Relocation::Restore => base.to_owned(),
                };
                fs::create_dir_all(&folder).unwrap();
                let existing = folder.join("original.txt");
                fs::write(&existing, b"other").unwrap();
                let dest = lib.unique(&folder, &src, false).unwrap();
                assert_eq!(dest, folder.join("original (1).txt"));
                let file = FileIdentity::read(&stored).unwrap();
                lib.pending = Some(PendingTransfer {
                    id: file.id,
                    needs_review: false,
                    size: file.stamp.len,
                    directory: false,
                    src: stored.clone(),
                    dest: dest.clone(),
                    kind: TransferKind::Relocate { action },
                });
                lib.save().unwrap();
                // Simulate a completed rename followed by process termination before commit.
                fs::rename(&stored, &dest).unwrap();
                for _ in 0..2 {
                    let saved = Library::load(&cfg, &vault);
                    assert!(saved.load_error().is_none() && saved.pending.is_none());
                    assert!(!saved.has_record(&stored) && !saved.has_origin(&stored));
                    assert_eq!(saved.file_colors.len(), 1);
                    assert_eq!(saved.file_colors[&dest], FileColor::Blue);
                    if matches!(action, Relocation::WithinVault) {
                        assert_eq!(saved.items.len(), 1);
                        assert_eq!(saved.items[0].path, dest);
                        assert_eq!(saved.origins[&dest], src);
                        assert_eq!(saved.items[0].restore_id, Some(file.id));
                    } else {
                        assert!(saved.items.is_empty() && saved.origins.is_empty());
                    }
                    assert_eq!(fs::read(&dest).unwrap(), b"keep");
                    assert_eq!(fs::read(&existing).unwrap(), b"other");
                }
            });
        }
    }

    #[test]
    fn interrupted_relocation_with_another_identity_requires_review() {
        fixture(|base| {
            let (mut lib, mut plan) = staged(base, false);
            plan.kind = TransferKind::Relocate {
                action: Relocation::OutsideVault,
            };
            lib.pending = Some(plan.clone());
            lib.save().unwrap();
            let original = base.join("kept");
            fs::rename(&plan.src, &original).unwrap();
            fs::write(&plan.dest, b"new file").unwrap();
            let mut saved = Library::load(&base.join("cfg"), &lib.root);
            assert!(saved.load_error().is_some() && saved.pending.is_some());
            assert!(saved.review_interrupted(|_| true).unwrap());
            assert!(saved.has_record(&plan.src));
            assert_eq!(fs::read(original).unwrap(), b"original");
            assert_eq!(fs::read(&plan.dest).unwrap(), b"new file");
        });
    }

    #[test]
    fn interrupted_before_transfer_keeps_the_original_index() {
        for copy in [false, true] {
            fixture(|base| {
                let (lib, plan) = staged(base, copy);
                let cfg = base.join("cfg");
                for _ in 0..2 {
                    let saved = Library::load(&cfg, &lib.root);
                    assert!(saved.pending.is_none() && saved.load_error().is_none());
                    assert_eq!(saved.items.len(), 1);
                    assert_eq!(saved.items[0].path, plan.src);
                    assert_eq!(saved.items[0].tag, "应用");
                    assert_eq!(saved.file_colors[&plan.src], FileColor::Red);
                    assert!(saved.origins.is_empty() && !plan.dest.exists());
                    assert_eq!(fs::read(&plan.src).unwrap(), b"original");
                }
            });
        }
    }

    #[test]
    fn interrupted_move_recovers_once_and_preserves_color_and_restore() {
        fixture(|base| {
            let (lib, plan) = staged(base, false);
            fs::rename(&plan.src, &plan.dest).unwrap();
            let cfg = base.join("cfg");
            for _ in 0..2 {
                let saved = Library::load(&cfg, &lib.root);
                assert!(saved.pending.is_none() && saved.load_error().is_none());
                assert_eq!(saved.items.len(), 1);
                assert_eq!(saved.items[0].path, plan.dest);
                assert_eq!(saved.items[0].tag, "文档资料");
                assert_eq!(saved.origins[&plan.dest], plan.src);
                assert_eq!(saved.file_colors[&plan.dest], FileColor::Red);
                assert_eq!(saved.items[0].restore_id, Some(plan.id));
            }
            let mut saved = Library::load(&cfg, &lib.root);
            assert_eq!(saved.restore(&plan.dest).unwrap(), plan.src);
            assert_eq!(fs::read(&plan.src).unwrap(), b"original");
        });
    }

    #[test]
    fn interrupted_copy_or_uncertain_move_requires_review_without_touching_files() {
        for case in 0..5 {
            fixture(|base| {
                let (lib, plan) = staged(base, case < 2);
                let cfg = base.join("cfg");
                match case {
                    0 => fs::write(&plan.dest, b"part").unwrap(),
                    1 | 2 => {
                        fs::copy(&plan.src, &plan.dest).unwrap();
                    }
                    3 | 4 => {
                        fs::rename(&plan.src, base.join("elsewhere")).unwrap();
                        if case == 3 {
                            fs::write(&plan.dest, b"replaced").unwrap();
                        }
                    }
                    _ => unreachable!(),
                }
                let before = fs::read(&lib.config).unwrap();
                let contents = || (fs::read(&plan.src).ok(), fs::read(&plan.dest).ok());
                let files = contents();
                let mut saved = Library::load(&cfg, &lib.root);
                assert!(saved.load_error().is_some() && saved.save().is_err());
                assert!(!saved
                    .review_interrupted(|message| {
                        assert!(message.contains("report.csv") && message.contains("vault"));
                        false
                    })
                    .unwrap());
                assert_eq!(before, fs::read(&lib.config).unwrap());
                let mut saved = Library::load(&cfg, &lib.root);
                assert!(saved.review_interrupted(|_| true).unwrap());
                let saved = Library::load(&cfg, &lib.root);
                assert!(saved.pending.is_none() && saved.load_error().is_none());
                assert_eq!(saved.items.len(), 1);
                assert_eq!(saved.items[0].path, plan.src);
                assert!(saved.origins.is_empty());
                assert_eq!(files, contents());
            });
        }
    }

    #[test]
    fn partial_directory_copy_never_becomes_a_completed_collection() {
        fixture(|base| {
            let (mut lib, mut plan) = staged(base, true);
            plan.src = base.join("folder");
            plan.dest = lib.root.join("folder");
            fs::create_dir(&plan.src).unwrap();
            for leaf in ["a", "b"] {
                fs::write(plan.src.join(leaf), leaf).unwrap();
            }
            plan.directory = true;
            plan.id = FileIdentity::read(&plan.src).unwrap().id;
            lib.pending = Some(plan.clone());
            lib.save().unwrap();
            fs::create_dir(&plan.dest).unwrap();
            fs::copy(plan.src.join("a"), plan.dest.join("a")).unwrap();
            let mut saved = Library::load(&base.join("cfg"), &lib.root);
            assert!(saved.pending.is_some() && saved.load_error().is_some());
            saved.review_interrupted(|_| true).unwrap();
            assert!(saved.items.iter().all(|item| item.path != plan.dest));
            assert_eq!(fs::read(plan.dest.join("a")).unwrap(), b"a");
            assert!(!plan.dest.join("b").exists() && plan.src.join("b").exists());
        });
    }

    #[test]
    fn move_with_original_left_behind_is_review_only() {
        fixture(|base| {
            let (mut lib, plan) = staged(base, false);
            fs::copy(&plan.src, &plan.dest).unwrap();
            let Outcome::Review(text) = lib.finish_transfer(&plan) else {
                panic!("false move result")
            };
            assert!(
                text.contains(&plan.src.to_string_lossy()[..])
                    && text.contains(&plan.dest.to_string_lossy()[..])
            );
            assert_eq!(lib.items[0].path, plan.src);
            assert!(lib.origins.is_empty() && plan.src.exists() && plan.dest.exists());
        });
    }

    #[test]
    fn restore_refuses_replacement_after_switch_back_and_accepts_edits_in_place() {
        fixture(|base| {
            let cfg = base.join("cfg");
            let vault = base.join("vault");
            let mut lib = Library::load(&cfg, &vault);
            let src = base.join("file.txt");
            fs::write(&src, "version1").unwrap();
            let dest = lib.collect(&src, None, false, false).unwrap();
            lib.change_root(&base.join("other")).unwrap();
            let hold = vault.join("kept.txt");
            fs::rename(&dest, &hold).unwrap();
            fs::write(&dest, "version2").unwrap();
            let mut lib = Library::load(&cfg, &vault);
            lib.change_root(&vault).unwrap();
            assert!(lib.restore(&dest).is_err());
            assert!(!src.exists());
            assert_eq!(fs::read(&dest).unwrap(), b"version2");
            fs::rename(&dest, vault.join("new.txt")).unwrap();
            fs::rename(&hold, &dest).unwrap();
            fs::write(&dest, "edited").unwrap();
            assert_eq!(lib.restore(&dest).unwrap(), src);
            assert_eq!(fs::read(&src).unwrap(), b"edited");
        });
    }

    #[test]
    fn restore_skips_a_parent_that_became_an_inactive_vault() {
        fixture(|base| {
            let vault = base.join("vault");
            let mut lib = Library::load(&base.join("cfg"), &vault);
            let other = base.join("other");
            fs::create_dir(&other).unwrap();
            let src = other.join("file.txt");
            fs::write(&src, "keep").unwrap();
            let dest = lib.collect(&src, None, false, false).unwrap();
            lib.change_root(&other).unwrap();
            lib.change_root(&vault).unwrap();
            assert!(lib.restore(&dest).unwrap_err().contains("其他收纳箱"));
            assert!(!src.exists());
            assert_eq!(fs::read(&dest).unwrap(), b"keep");
            assert_eq!(lib.origins[&dest], src);
        });
    }

    #[test]
    fn old_restore_requires_consent_and_rechecks_after_confirmation() {
        fixture(|base| {
            let cfg = base.join("cfg");
            let vault = base.join("vault");
            let mut lib = Library::load(&cfg, &vault);
            let src = base.join("old.txt");
            fs::write(&src, "legacy").unwrap();
            let dest = lib.collect(&src, None, false, false).unwrap();
            lib.items[0].restore_id = None;
            lib.save().unwrap();
            let mut lib = Library::load(&cfg, &vault);
            assert!(!lib.confirm_legacy_restore(&dest, |_| false).unwrap());
            assert!(lib.restore(&dest).is_err() && !src.exists());
            assert!(lib
                .confirm_legacy_restore(&dest, |message| {
                    assert!(message.contains("old.txt") && message.contains("vault"));
                    fs::rename(&dest, vault.join("original")).unwrap();
                    fs::write(&dest, "new").unwrap();
                    true
                })
                .unwrap());
            assert!(lib.restore(&dest).is_err());
            assert!(!src.exists() && dest.exists());
            fs::rename(&dest, vault.join("replacement")).unwrap();
            fs::rename(vault.join("original"), &dest).unwrap();
            assert_eq!(lib.restore(&dest).unwrap(), src);
            assert_eq!(fs::read(src).unwrap(), b"legacy");
        });
    }

    #[test]
    fn broken_metadata_blocks_transfers() {
        fixture(|base| {
            let (settings, vault) = (base.join("cfg"), base.join("vault"));
            fs::create_dir(&settings).unwrap();
            let saved = settings.join("library.json");
            fs::write(&saved, b"broken").unwrap();
            let mut lib = Library::load(&settings, &vault);
            let src = base.join("sample");
            fs::write(&src, b"keep").unwrap();
            assert!(lib.load_error().is_some());
            assert!(lib.save().is_err());
            assert!(lib.collect(&src, None, false, false).is_err());
            assert_eq!(fs::read(&saved).unwrap(), b"broken");
            assert!(src.exists());
        });
    }
}
