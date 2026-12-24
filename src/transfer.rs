//! Desktop intake and portable preferences. Neither the vault nor its origin
//! records are part of an exported preferences file.
use super::*;
use library::path_key;
use organize::{FileIdentity, Outcome};
use std::{collections::HashSet, io::Write};

const MAX_ATTEMPTS: u8 = 4;

#[derive(Default)]
pub(super) struct Watch {
    // A settled name stays excluded until it disappears. For active candidates
    // the identity must remain unchanged over three consecutive polls.
    known: HashMap<PathBuf, Option<(FileIdentity, u8)>>,
    ready: bool,
}

impl Watch {
    fn settle(&mut self, path: &Path) {
        self.known.insert(path_key(path), None);
    }

    pub(super) fn completed(&mut self, path: &Path, result: &Outcome) {
        match result {
            Outcome::Moved(dest) => {
                // The worker verified removal. A same-name arrival before the
                // next poll is a new candidate even if we never saw a gap.
                self.known.remove(&path_key(path));
                self.settle(dest);
            }
            Outcome::Restored(dest) => self.settle(dest),
            Outcome::Copied(_) | Outcome::Tagged(_) | Outcome::Review(_) => self.settle(path),
            _ => {}
        }
    }

    // Enabling the watcher establishes the baseline immediately, even with
    // Settings open. Existing files are never candidates. A busy UI delays
    // all further observations until collection is allowed again.
    fn sample(&mut self, base: &Path, paused: bool) -> Vec<(PathBuf, FileIdentity)> {
        if paused && self.ready {
            return Vec::new();
        }
        let paths = fs::read_dir(base)
            .and_then(|entries| entries.map(|entry| entry.map(|e| e.path())).collect());
        match paths {
            Ok(snapshot) => self.poll(snapshot, FileIdentity::read),
            Err(_) => {
                // Never treat existing files on a reconnected drive as new.
                *self = Self::default();
                Vec::new()
            }
        }
    }

    fn poll(
        &mut self,
        paths: Vec<PathBuf>,
        identify: impl Fn(&Path) -> Option<FileIdentity>,
    ) -> Vec<(PathBuf, FileIdentity)> {
        let mut fresh = Vec::new();
        let mut next = HashMap::with_capacity(paths.len());
        for path in paths {
            let name = path_key(&path);
            let previous = self.known.get(&name);
            if !self.ready || matches!(previous, Some(None)) {
                next.insert(name, None);
                continue;
            }
            let Some(identity) = identify(&path).filter(|i| !i.stamp.directory) else {
                continue;
            };
            let polls = match previous {
                Some(Some((old, polls))) if *old == identity => {
                    if (1..=MAX_ATTEMPTS).contains(polls) {
                        fresh.push((path, identity.clone()));
                    }
                    (polls + 1).min(MAX_ATTEMPTS + 1)
                }
                _ => 0,
            };
            next.insert(name, Some((identity, polls)));
        }
        self.known = next;
        self.ready = true;
        fresh
    }
}

#[derive(Serialize, Deserialize)]
struct Portable {
    version: u32,
    #[serde(deserialize_with = "SavedPrefs::read")]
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

    fn decode(bytes: &[u8]) -> Result<Self, String> {
        let data: Self = serde_json::from_slice(bytes).map_err(|e| format!("配置格式错误，{e}"))?;
        if data.version != 1 {
            return Err("不支持此版本的配置文件".into());
        }
        let mut seen = HashSet::new();
        for tag in &data.tags {
            let name = &tag.name;
            if !library::valid_tag(name) {
                return Err(format!("「{name}」不是有效的标签名，请先重命名"));
            }
            if !seen.insert(name.to_lowercase()) {
                return Err(format!("配置中的标签「{name}」重复，请先重命名"));
            }
        }
        let mut paths = HashSet::new();
        if data.mappings.iter().any(|path| {
            !path.is_absolute()
                || path.to_string_lossy().contains('\0')
                || !paths.insert(path_key(path))
        }) {
            return Err("映射目录需要使用不重复的绝对路径".into());
        }
        Ok(data)
    }

    fn read(path: &Path, local: &Prefs) -> Result<Self, String> {
        let mut data = Self::decode(&fs::read(path).map_err(|e| e.to_string())?)?;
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
        // Validate the actual bytes before creating a manual or rollback backup.
        Self::decode(&bytes)?;
        let mut out =
            fs::File::create_new(path).map_err(|e| format!("请使用新的配置文件名，{e}"))?;
        out.write_all(&bytes)
            .and_then(|_| out.sync_all())
            .map_err(|e| e.to_string())
    }
}

fn pause_import_watch(dir: &Path, prefs: &mut Prefs) -> Result<(), String> {
    // The last saved setting can differ from the current in-memory switch.
    let mut paused = prefs.clone();
    paused.watch = false;
    paused
        .write(dir)
        .map_err(|e| format!("无法安全暂停自动收纳，已取消导入。{e}"))?;
    *prefs = paused;
    Ok(())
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
    Portable::capture(prefs, lib)
        .create(&backup)
        .map_err(|e| format!("原配置备份失败，已取消导入。{e}"))?;
    // Fail closed even if the process exits between the two atomic file writes.
    pause_import_watch(dir, prefs)?;
    let mut after = lib.clone();
    after.merge_import_tags(data.tags);
    after.mappings = data.mappings;
    after
        .save()
        .map_err(|e| format!("{e}。自动收纳已关闭。备份位于 {}", backup.display()))?;
    let mut imported = data.prefs;
    imported.watch = false;
    let result = imported.write(dir);
    if let Err(err) = result {
        lib.rollback_import(after).map_err(|undo| {
            format!(
                "保存失败，{err}。恢复失败，{undo}。备份位于 {}",
                backup.display()
            )
        })?;
        return Err(format!("导入失败，已恢复原规则，自动收纳已关闭。{err}"));
    }
    *lib = after;
    *prefs = imported;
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
        let (Ok(personal), Ok(public)) = (fs::canonicalize(desktop), fs::canonicalize(shared))
        else {
            return Vec::new();
        };
        if library::same_or_child(&personal, &public) {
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
        if !self.prefs.watch
            || self.prefs_save.failed()
            || self.shot.is_some()
            || self.library.load_error().is_some()
        {
            self.watch = Watch::default();
            return;
        }
        let Some(base) = self.desktop_path() else {
            self.watch = Watch::default();
            return;
        };
        let paused = self.organize.is_some()
            || self.transfer.is_some()
            || self.new_folder.is_some()
            || self.recycling.is_some()
            || self.editor.is_some()
            || self.tag_scan.is_some()
            || self.settings
            || self.files.active();
        let mut ready = self.watch.sample(&base, paused);
        if ready.is_empty() {
            return;
        }
        let allowed: HashSet<_> = self.desktop_selection(&base).into_iter().collect();
        ready.retain(|(path, _)| allowed.contains(path));
        if !ready.is_empty() {
            let (paths, expected) = ready.into_iter().unzip();
            self.start_transfer(
                paths,
                organize::Operation::Collect {
                    tag: None,
                    copy: self.prefs.copy,
                    subfolders: self.prefs.subfolders,
                    expected: Some(expected),
                },
            );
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

    impl Watch {
        fn observe(&mut self, current: Vec<(PathBuf, u64, u64)>) -> Vec<PathBuf> {
            let paths = current.iter().map(|(p, _, _)| p.clone()).collect();
            self.poll(paths, |path| {
                let (_, len, changed) = current.iter().find(|(p, _, _)| p == path)?;
                Some(FileIdentity {
                    id: (1, [1; 16]),
                    stamp: organize::Stamp {
                        created: None,
                        modified: Some(std::time::UNIX_EPOCH + Duration::from_secs(*changed)),
                        len: *len,
                        directory: false,
                    },
                })
            })
            .into_iter()
            .map(|(p, _)| p)
            .collect()
        }
    }

    #[test]
    fn imported_mappings_reject_aliases_just_like_manual_mapping() {
        library::tests::fixture(|base| {
            let mut lib = Library::load(&base.join("cfg"), &base.join("vault"));
            lib.add_mapping(PathBuf::from(r"D:\docs")).unwrap();
            let alias = PathBuf::from(r"\\?\D:\DOCS");
            assert!(lib.add_mapping(alias.clone()).is_err());
            let mut export = Portable::capture(&Prefs::default(), &lib);
            export.mappings.push(alias);
            assert!(Portable::decode(&serde_json::to_vec(&export).unwrap()).is_err());
        });
    }

    #[test]
    fn enabling_in_settings_captures_existing_files_but_waits_to_collect() {
        library::tests::fixture(|desktop| {
            let old = desktop.join("old.txt");
            let new = desktop.join("new.txt");
            fs::write(&old, b"old").unwrap();
            let mut watch = Watch::default();
            assert!(watch.sample(desktop, true).is_empty());
            fs::write(&new, b"new").unwrap();
            for _ in 0..5 {
                assert!(watch.sample(desktop, true).is_empty());
            }
            for _ in 0..2 {
                assert!(watch.sample(desktop, false).is_empty());
            }
            let id = FileIdentity::read(&new).unwrap();
            assert_eq!(watch.sample(desktop, false), [(new.clone(), id)]);
            assert!(old.exists() && new.exists());
            assert!(watch.sample(&desktop.join("missing"), false).is_empty());
            assert!(!watch.ready);
            for _ in 0..5 {
                assert!(watch.sample(desktop, false).is_empty());
            }
        });
    }

    #[test]
    fn watcher_restarts_stability_when_only_file_id_changes() {
        library::tests::fixture(|base| {
            let path = base.join("report.csv");
            fs::write(&path, b"data").unwrap();
            let first = FileIdentity::read(&path).unwrap();
            fs::rename(&path, base.join("first")).unwrap();
            fs::write(&path, b"data").unwrap();
            let mut second = FileIdentity::read(&path).unwrap();
            assert_ne!(first.id, second.id);
            // The replacement may have inherited all the original timestamps.
            second.stamp = first.stamp.clone();
            let mut watch = Watch::default();
            watch.poll(vec![], FileIdentity::read);
            let mut poll =
                |version: &FileIdentity| watch.poll(vec![path.clone()], |_| Some(version.clone()));
            for version in [&first, &first, &second, &second] {
                assert!(poll(version).is_empty());
            }
            assert_eq!(poll(&second), [(path, second)]);
        });
    }

    #[test]
    fn verified_moves_release_same_name_but_copy_restore_and_review_stay_settled() {
        let file = PathBuf::from("report.csv");
        let dest = PathBuf::from("vault/report.csv");
        let mut watch = Watch::default();
        let snapshot = || vec![(file.clone(), 8, 22)];
        watch.observe(snapshot());
        watch.completed(&file, &Outcome::Moved(dest.clone()));
        for _ in 0..2 {
            assert!(watch.observe(snapshot()).is_empty());
        }
        assert_eq!(watch.observe(snapshot()), std::slice::from_ref(&file));
        for outcome in [
            Outcome::Copied(dest.clone()),
            Outcome::Restored(file.clone()),
            Outcome::Review("请核对".into()),
        ] {
            watch.completed(&file, &outcome);
            for _ in 0..5 {
                assert!(watch.observe(snapshot()).is_empty());
            }
            watch.observe(vec![]);
            for _ in 0..2 {
                assert!(watch.observe(snapshot()).is_empty());
            }
            assert_eq!(watch.observe(snapshot()), std::slice::from_ref(&file));
        }
    }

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
        });
    }

    #[test]
    fn legacy_virtual_tags_survive_export_and_rollback_but_cannot_create_folders() {
        library::tests::fixture(|base| {
            let cfg = base.join("cfg");
            let root = base.join("vault");
            let mut lib = Library::load(&cfg, &root);
            let mut prefs = Prefs::default();
            let incoming = Portable::capture(&prefs, &lib);
            lib.tags.push(Tag {
                name: "~$Draft".into(),
                extensions: vec![".legacy".into()],
                ..Tag::default()
            });
            lib.mappings.push(base.join("mapped"));
            lib.save().unwrap();
            let export = base.join("export.json");
            Portable::capture(&prefs, &lib).create(&export).unwrap();
            let backup = apply_import(&cfg, &mut lib, &mut prefs, incoming).unwrap();
            assert!(!lib.tags.iter().any(|t| t.name == "~$Draft"));
            for path in [&export, &backup] {
                let decoded = Portable::read(path, &prefs).unwrap();
                assert_eq!(decoded.mappings, [base.join("mapped")]);
                let tag = decoded.tags.last().unwrap();
                assert_eq!(tag.name, "~$Draft");
                assert_eq!(tag.extensions, [".legacy"]);
            }
            let restore = Portable::read(&backup, &prefs).unwrap();
            apply_import(&cfg, &mut lib, &mut prefs, restore).unwrap();
            let file = base.join("test.legacy");
            fs::write(&file, b"keep").unwrap();
            assert!(lib.collect(&file, None, false, true).is_err());
            assert!(!root.join("~$Draft").exists());
            lib.tag_reference(&file, "~$Draft").unwrap();
            assert_eq!(fs::read(file).unwrap(), b"keep");
        });
    }

    #[test]
    fn interrupted_import_always_restarts_with_automation_off() {
        library::tests::fixture(|dir| {
            let mut p = Prefs {
                watch: true,
                copy: false,
                ..Default::default()
            };
            p.write(dir).unwrap();
            let mut lib = Library::load(dir, &dir.join("vault"));
            pause_import_watch(dir, &mut p).unwrap();
            lib.mappings.push(dir.join("imported"));
            lib.save().unwrap();
            // Stop at the crash boundary, before final preference publication.
            let restarted = Prefs::load(dir, |_| false).unwrap().unwrap();
            assert!(!p.watch && !restarted.watch && !restarted.copy);
            assert_eq!(Library::load(dir, &lib.root).mappings, lib.mappings);
        });
    }

    #[cfg(windows)]
    #[test]
    fn cannot_import_new_rules_when_watch_pause_fails() {
        use std::os::windows::fs::OpenOptionsExt;
        library::tests::fixture(|dir| {
            let mut lib = Library::load(dir, &dir.join("vault"));
            lib.save().unwrap();
            let mut p = Prefs {
                watch: true,
                ..Default::default()
            };
            p.write(dir).unwrap();
            let mut data = Portable::capture(&p, &lib);
            data.mappings.push(dir.join("new"));
            let _lock = fs::File::options()
                .read(true)
                .share_mode(1)
                .open(dir.join("settings.json"))
                .unwrap();
            assert!(apply_import(dir, &mut lib, &mut p, data).is_err());
            assert!(p.watch && lib.mappings.is_empty());
            assert!(Library::load(dir, &lib.root).mappings.is_empty());
        });
    }

    #[test]
    fn tag_editor_and_export_agree_on_unicode_names() {
        library::tests::fixture(|dir| {
            let mut lib = Library::load(dir, &dir.join("vault"));
            let tag = |s: &str| {
                Some(Tag {
                    name: s.into(),
                    ..Default::default()
                })
            };
            lib.set_tag(None, tag("École")).unwrap();
            assert!(lib.set_tag(None, tag("école")).is_err());
            let path = dir.join("saved.json");
            Portable::capture(&Prefs::default(), &lib)
                .create(&path)
                .unwrap();
            assert!(Portable::read(&path, &Prefs::default()).is_ok());
        });
    }

    #[test]
    fn invalid_imports_and_unreadable_backups_fail_before_replacing_settings() {
        library::tests::fixture(|base| {
            let mut lib = Library::load(base, &base.join("vault"));
            let mut prefs = Prefs::default();
            let incoming = Portable::capture(&prefs, &lib);
            let invalid = base.join("invalid.json");
            let mut json = serde_json::to_value(&incoming).unwrap();
            json["prefs"].as_object_mut().unwrap().remove("copy");
            fs::write(&invalid, serde_json::to_vec(&json).unwrap()).unwrap();
            assert!(Portable::read(&invalid, &prefs).is_err());
            for name in ["..", "~$Draft/escape", "NUL", "a:b"] {
                let mut export = Portable::capture(&prefs, &lib);
                export.tags[0].name = name.into();
                assert!(export.create(&base.join("out.json")).is_err());
                assert!(!base.join("out.json").exists());
                fs::write(&invalid, serde_json::to_vec(&export).unwrap()).unwrap();
                assert!(Portable::read(&invalid, &prefs).is_err());
            }
            lib.tags[0].name = lib.tags[1].name.to_lowercase();
            lib.save().unwrap();
            prefs.write(base).unwrap();
            let before = fs::read(base.join("library.json")).unwrap();
            let settings = fs::read(base.join("settings.json")).unwrap();
            assert!(apply_import(base, &mut lib, &mut prefs, incoming).is_err());
            assert_eq!(fs::read(base.join("library.json")).unwrap(), before);
            assert_eq!(fs::read(base.join("settings.json")).unwrap(), settings);
        });
    }
}
