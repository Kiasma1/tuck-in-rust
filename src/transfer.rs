//! Desktop intake and portable preferences. Neither the vault nor its origin
//! records are part of an exported preferences file.
use super::*;
use std::{collections::HashSet, io::Write, time::UNIX_EPOCH};

const SETTLED: u8 = u8::MAX;
const MAX_ATTEMPTS: u8 = 4;

fn key(path: &Path) -> PathBuf {
    PathBuf::from(path.to_string_lossy().replace('/', "\\").to_lowercase())
}

impl Watch {
    fn settle(&mut self, path: &Path) {
        self.known.insert(key(path), (0, 0, SETTLED));
    }

    fn observe(&mut self, current: Vec<(PathBuf, u64, u64)>) -> Vec<PathBuf> {
        let mut fresh = Vec::new();
        let mut next = HashMap::with_capacity(current.len());
        for (path, size, changed) in current {
            let name = key(&path);
            let state = match self.known.get(&name).copied() {
                _ if !self.ready => SETTLED,
                Some((_, _, SETTLED)) => SETTLED,
                // 0 is the first sighting. After two matching polls we can
                // try a transfer. Only success settles the name; failures
                // use at most four attempts per unchanged file version.
                Some((n, t, polls)) if (n, t) == (size, changed) => {
                    if (1..=MAX_ATTEMPTS).contains(&polls) {
                        fresh.push(path);
                    }
                    (polls + 1).min(MAX_ATTEMPTS + 1)
                }
                _ => 0,
            };
            next.insert(name, (size, changed, state));
        }
        self.known = next;
        self.ready = true;
        fresh
    }
}

#[derive(Serialize, Deserialize)]
struct Portable {
    version: u32,
    prefs: Prefs,
    tags: Vec<Tag>,
    mappings: Vec<PathBuf>,
}

impl Portable {
    fn capture(prefs: &Prefs, lib: &Library) -> Self {
        Self {
            version: 1,
            prefs: prefs.clone(),
            tags: lib.tags.clone(),
            mappings: lib.mappings.clone(),
        }
    }

    fn read(path: &Path, local: &Prefs) -> Result<Self, String> {
        let bytes = fs::read(path).map_err(|e| e.to_string())?;
        let mut data: Self =
            serde_json::from_slice(&bytes).map_err(|e| format!("配置格式错误，{e}"))?;
        if data.version != 1 {
            return Err("不支持此版本的配置文件".into());
        }
        let mut seen = HashSet::new();
        for tag in &data.tags {
            let name = &tag.name;
            if !library::valid_tag(name) || !seen.insert(name.to_lowercase()) {
                return Err("配置中的标签名无效或重复".into());
            }
        }
        let mut paths = HashSet::new();
        if data.mappings.iter().any(|path| {
            !path.is_absolute() || path.to_string_lossy().contains('\0') || !paths.insert(key(path))
        }) {
            return Err("映射目录需要使用不重复的绝对路径".into());
        }
        // Importing a config cannot opt into automatic filesystem changes,
        // startup registration or a system-wide keyboard shortcut.
        data.prefs.validate();
        data.prefs.login = local.login;
        data.prefs.shortcut = local.shortcut;
        data.prefs.watch = false;
        Ok(data)
    }

    fn create(&self, path: &Path) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        let mut out =
            fs::File::create_new(path).map_err(|e| format!("请使用新的配置文件名，{e}"))?;
        out.write_all(&bytes)
            .and_then(|_| out.sync_all())
            .map_err(|e| e.to_string())
    }
}

fn apply_import(
    dir: &Path,
    lib: &mut Library,
    prefs: &mut Prefs,
    data: Portable,
) -> Result<PathBuf, String> {
    let backup = dir.join(format!(
        "before-import-{}.json",
        chrono::Local::now().format("%Y%m%d-%H%M%S-%f")
    ));
    Portable::capture(prefs, lib).create(&backup)?;
    let mut after = lib.clone();
    after.merge_import_tags(data.tags);
    after.mappings = data.mappings;
    after.save()?;
    let result = data.prefs.write(dir);
    if let Err(err) = result {
        lib.save().map_err(|undo| {
            format!(
                "保存失败，{err}。恢复失败，{undo}。备份位于 {}",
                backup.display()
            )
        })?;
        return Err(format!("导入失败，已恢复原设置。{err}"));
    }
    *lib = after;
    *prefs = data.prefs;
    Ok(backup)
}

impl App {
    pub(super) fn desktop_path(&self) -> Option<PathBuf> {
        if self.sandbox {
            Some(self.dir.join("Desktop"))
        } else {
            dirs::desktop_dir()
        }
    }

    fn desktop_selection(&self, desktop: &Path) -> Vec<PathBuf> {
        // The manual and automatic flows share exclusions, but automatic
        // collection must never inherit shared-desktop consent.
        let shared = if self.sandbox {
            Some(self.dir.join("PublicDesktop"))
        } else {
            library::public_desktop()
        };
        let Some(shared) = shared else {
            return Vec::new();
        };
        let resolved = |p: &Path| key(&fs::canonicalize(p).unwrap_or_else(|_| p.to_owned()));
        if resolved(desktop).starts_with(resolved(&shared)) {
            return Vec::new();
        }
        library::scan_desktop(
            desktop,
            self.prefs.skip,
            &self.library,
            &self.dir,
            std::env::current_exe().ok().as_deref(),
        )
        .unwrap_or_default()
        .into_iter()
        .filter(|r| r.reason.is_none() && !r.is_dir)
        .map(|r| r.path)
        .collect()
    }

    pub(super) fn watch_restored(&mut self, p: &Path) {
        if self.prefs.watch {
            self.watch.settle(p);
        }
    }

    pub(super) fn watch_tick(&mut self) {
        if self.organize.is_some()
            || self.transfer.is_some()
            || self.new_folder.is_some()
            || self.recycling.is_some()
            || self.editor.is_some()
            || self.tag_scan.is_some()
            || self.settings
            || self.files.active()
        {
            return;
        }
        if !self.prefs.watch || self.shot.is_some() || self.library.load_error().is_some() {
            self.watch = Watch::default();
            return;
        }
        let Some(base) = self.desktop_path() else {
            self.watch = Watch::default();
            return;
        };
        // If the desktop is offline or unreadable, start a fresh baseline on
        // reconnection. Existing files must not become new arrivals.
        let Ok(entries) = fs::read_dir(&base) else {
            self.watch = Watch::default();
            return;
        };
        let mut snapshot = Vec::new();
        for entry in entries {
            let Ok(entry) = entry else {
                self.watch = Watch::default();
                return;
            };
            let Ok(meta) = entry.metadata() else {
                self.watch = Watch::default();
                return;
            };
            let changed = meta
                .modified()
                .ok()
                .and_then(|m| m.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |m| m.as_nanos() as u64);
            snapshot.push((entry.path(), meta.len(), changed));
        }
        let mut ready = self.watch.observe(snapshot);
        if ready.is_empty() {
            return;
        }
        let allowed: HashSet<_> = self.desktop_selection(&base).into_iter().collect();
        ready.retain(|p| {
            allowed.contains(p)
                && fs::symlink_metadata(p).is_ok_and(|m| m.is_file() && !library::is_link(&m))
        });
        if !ready.is_empty() {
            self.collect_paths(ready, None);
        }
    }

    pub(super) fn export_settings(&mut self) {
        let Some(path) = rfd::FileDialog::new()
            .set_parent(self)
            .set_title(t("btnExportCfg"))
            .set_file_name("Tuck-In.json")
            .add_filter("JSON", &["json"])
            .save_file()
        else {
            return;
        };
        let result = Portable::capture(&self.prefs, &self.library).create(&path);
        match result {
            Ok(()) => self.notify(format!("配置已导出到 {}", path.display())),
            Err(e) => self.notify(e),
        }
    }

    pub(super) fn import_settings(&mut self) {
        let Some(path) = rfd::FileDialog::new()
            .set_parent(self)
            .set_title(t("btnImportCfg"))
            .add_filter("JSON", &["json"])
            .pick_file()
        else {
            return;
        };
        let result = Portable::read(&path, &self.prefs).and_then(|data| {
            if self.sandbox && data.mappings.iter().any(|p| !p.starts_with(&self.dir)) {
                return Err("演示模式只接受演示目录内的映射".into());
            }
            apply_import(&self.dir, &mut self.library, &mut self.prefs, data)
        });
        match result {
            Ok(backup) => {
                self.search.invalidate();
                self.watch = Watch::default();
                self.close_panel();
                set_lang(self.prefs.lang);
                self.refresh();
                self.notify(format!(
                    "已导入，自动收纳已关闭。原配置备份在 {}",
                    backup.display()
                ));
            }
            Err(e) => self.notify(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watcher_excludes_existing_and_restored_while_waiting_for_stability() {
        let mut watch = Watch::default();
        let old = PathBuf::from("old.txt");
        let restored = PathBuf::from("restored.txt");
        let new = PathBuf::from("new.txt");
        assert!(watch.observe(vec![(old.clone(), 0, 0)]).is_empty());
        watch.settle(&restored);
        for n in 0..5 {
            let arrivals = watch.observe(vec![
                (old.clone(), n, n),
                (restored.clone(), n, n),
                (new.clone(), n.min(1), 1),
            ]);
            if n == 3 {
                assert_eq!(arrivals, vec![new.clone()]);
                watch.settle(&new);
            } else {
                assert!(arrivals.is_empty());
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn watcher_retries_a_locked_file_and_stops_after_success() {
        use std::os::windows::fs::OpenOptionsExt;
        library::tests::fixture(|base| {
            let mut lib = Library::load(&base.join("cfg"), &base.join("vault"));
            let mut watch = Watch::default();
            assert!(watch.observe(vec![]).is_empty());
            let file = base.join("locked.txt");
            fs::write(&file, b"test").unwrap();
            let snapshot = || vec![(file.clone(), 4, 1)];
            let lock = fs::File::options()
                .read(true)
                .share_mode(1)
                .open(&file)
                .unwrap();
            for _ in 0..2 {
                assert!(watch.observe(snapshot()).is_empty());
            }
            assert_eq!(watch.observe(snapshot()), std::slice::from_ref(&file));
            assert!(lib.collect(&file, None, false, false).is_err());
            assert!(lib.items.is_empty() && file.exists());
            drop(lock);
            assert_eq!(watch.observe(snapshot()), std::slice::from_ref(&file));
            let dest = lib.collect(&file, None, false, false).unwrap();
            watch.settle(&file);
            assert_eq!(fs::read(dest).unwrap(), b"test");
            assert_eq!(lib.items.len(), 1);
            assert!(!file.exists());
        });
    }

    #[test]
    fn watcher_bounds_failures_per_version_without_repeating_successful_copies() {
        let mut watch = Watch::default();
        watch.observe(vec![]);
        let copied = PathBuf::from("copied.txt");
        let busy = PathBuf::from("busy.txt");
        let snapshot = |time| vec![(copied.clone(), 10, 1), (busy.clone(), 10, time)];
        for _ in 0..2 {
            assert!(watch.observe(snapshot(1)).is_empty());
        }
        assert_eq!(watch.observe(snapshot(1)), [copied.clone(), busy.clone()]);
        watch.settle(&copied);
        for _ in 1..MAX_ATTEMPTS {
            assert_eq!(watch.observe(snapshot(1)), std::slice::from_ref(&busy));
        }
        for _ in 0..10 {
            assert!(watch.observe(snapshot(1)).is_empty());
        }
        // A changed file must stabilize again before receiving a new attempt budget.
        for _ in 0..2 {
            assert!(watch.observe(snapshot(2)).is_empty());
        }
        assert_eq!(watch.observe(snapshot(2)), std::slice::from_ref(&busy));
        watch.settle(&busy);
        assert!(watch.observe(snapshot(2)).is_empty());
    }

    #[test]
    fn watcher_matches_all_seven_poll_traces() {
        // 0 absent, 1/2 present with different fingerprints, 3 manually restored.
        let file = PathBuf::from("sample.txt");
        for mut code in 0..4_u32.pow(7) {
            let mut watch = Watch::default();
            let mut history = Vec::new();
            let mut settled = false;
            for tick in 0..7 {
                let step = code % 4;
                code /= 4;
                let stamp = u64::from(step);
                if step == 0 {
                    settled = false;
                    history.clear();
                } else {
                    if tick == 0 || step == 3 {
                        settled = true;
                    }
                    if step == 3 {
                        watch.settle(&file);
                    }
                    history.push(stamp);
                }
                let should_emit = !settled && history.ends_with(&[stamp; 3]);
                let observed = watch.observe(if step == 0 {
                    vec![]
                } else {
                    vec![(file.clone(), stamp, stamp)]
                });
                assert_eq!(observed.len(), usize::from(should_emit));
                if should_emit {
                    watch.settle(&file);
                }
                settled |= should_emit;
            }
        }
    }
    #[test]
    fn imported_settings_roundtrip_keeps_inactive_labels_and_restore_paths() {
        library::tests::fixture(|base| {
            let first = base.join("first");
            let second = base.join("second");
            let config = base.join("cfg");
            let mut prefs = Prefs::default();
            let mut lib = Library::load(&config, &first);
            let mut portable = Portable::capture(&prefs, &lib);
            for name in ["Work", "Notes"] {
                lib.set_tag(
                    None,
                    Some(Tag {
                        name: name.into(),
                        ..Tag::default()
                    }),
                )
                .unwrap();
            }
            let original = base.join("document.pdf");
            fs::write(&original, b"keep").unwrap();
            let dest = lib.collect(&original, Some("Work"), false, false).unwrap();
            let note = base.join("note.txt");
            fs::write(&note, b"keep").unwrap();
            lib.tag_reference(&note, "Notes").unwrap();
            lib.change_root(&second).unwrap();
            portable.tags.push(Tag {
                name: "notes".into(),
                ..Tag::default()
            });
            let export = base.join("incoming.json");
            portable.create(&export).unwrap();
            let incoming = Portable::read(&export, &prefs).unwrap();
            let backup = apply_import(&config, &mut lib, &mut prefs, incoming).unwrap();
            assert!(backup.is_file() && lib.items.is_empty());
            let mut lib = Library::load(&config, &second);
            lib.change_root(&first).unwrap();
            assert!(lib.tags.iter().any(|t| t.name == "Work"));
            assert!(lib.items.iter().any(|i| i.path == dest && i.tag == "Work"));
            assert!(lib.items.iter().any(|i| i.path == note && i.tag == "notes"));
            let exported = base.join("roundtrip.json");
            Portable::capture(&prefs, &lib).create(&exported).unwrap();
            Portable::read(&exported, &prefs).unwrap();
            assert_eq!(lib.restore(&dest).unwrap(), original);
            assert_eq!(fs::read(original).unwrap(), b"keep");
        });
    }

    #[test]
    fn import_backs_up_without_activating_automation_or_replacing_data() {
        library::tests::fixture(|base| {
            let mut lib = Library::load(base, &base.join("vault"));
            let mut prefs = Prefs {
                shortcut: false,
                ..Default::default()
            };
            let previous = prefs.clone();
            let mut export = Portable::capture(&prefs, &lib);
            export.prefs.login = true;
            export.prefs.watch = true;
            export.prefs.shortcut = true;
            export.prefs.edge = 2;
            export.mappings.push(base.join("samples"));
            let source = base.join("preferences.json");
            export.create(&source).unwrap();
            assert!(export.create(&source).is_err());
            let incoming = Portable::read(&source, &prefs).unwrap();
            let backup = apply_import(base, &mut lib, &mut prefs, incoming).unwrap();
            let before: Portable = serde_json::from_slice(&fs::read(backup).unwrap()).unwrap();
            assert_eq!(before.prefs, previous);
            assert!(!prefs.login && !prefs.watch && !prefs.shortcut);
            assert_eq!(prefs.edge, 2);
            assert_eq!(lib.mappings, export.mappings);
            let invalid = base.join("invalid.json");
            export.tags[0].name = "..".into();
            export.create(&invalid).unwrap();
            assert!(Portable::read(&invalid, &prefs).is_err());
        });
    }
}
