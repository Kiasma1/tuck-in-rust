//! Desktop intake and portable preferences. Neither the vault nor its origin
//! records are part of an exported preferences file.
use super::*;
use library::{path_key, DesktopRules};
use organize::{FileIdentity, Outcome};
use std::{
    collections::HashSet,
    io::Write,
    sync::{mpsc, Arc},
};

const MAX_ATTEMPTS: u8 = 4;

type Arrivals = Vec<(PathBuf, FileIdentity)>;
type Known = HashMap<PathBuf, Option<(FileIdentity, u8)>>;

#[derive(Default, Clone)]
struct Observations {
    // A settled name stays excluded until it disappears. For active candidates
    // the identity must remain unchanged over three consecutive polls.
    known: Arc<Known>,
    ready: bool,
    desktop: Option<(PathBuf, library::FileId)>,
}

fn desktop_path(dir: &Path, sandbox: bool) -> Option<PathBuf> {
    if sandbox {
        Some(dir.join("Desktop"))
    } else {
        dirs::desktop_dir()
    }
}

#[derive(PartialEq)]
struct Scope {
    dir: PathBuf,
    sandbox: bool,
    skip: bool,
    rules: DesktopRules,
}

impl Scope {
    fn new(dir: &Path, sandbox: bool, skip: bool, lib: &Library) -> Self {
        Self {
            dir: dir.to_owned(),
            sandbox,
            skip,
            rules: DesktopRules::new(lib),
        }
    }

    // Resolve both locations on the worker. A redirected or replaced desktop
    // needs a fresh baseline, even when it still has the old display name.
    fn scan(&self, mut state: Observations) -> Option<(Observations, Arrivals)> {
        let base = desktop_path(&self.dir, self.sandbox)?;
        let shared = if self.sandbox {
            self.dir.join("PublicDesktop")
        } else {
            library::public_desktop()?
        };
        let real = fs::canonicalize(&base).ok()?;
        let public = fs::canonicalize(&shared).ok()?;
        if library::same_or_child(&real, &public) {
            return None;
        }
        let id = FileIdentity::directory_id(&real).ok()?;
        let desktop = (real, id);
        if state.desktop.as_ref() != Some(&desktop) {
            state = Observations {
                desktop: Some(desktop),
                ..Default::default()
            };
        }
        // Reject partial listings. After an error the next success establishes
        // a new baseline instead of collecting an entire reconnected drive.
        let paths = fs::read_dir(&base)
            .ok()?
            .map(|entry| entry.map(|e| e.path()))
            .collect::<std::io::Result<_>>()
            .ok()?;
        let mut arrivals = state.poll(paths, FileIdentity::read);
        if !arrivals.is_empty() {
            let allowed: HashSet<_> = self
                .rules
                .scan(
                    &base,
                    self.skip,
                    &self.dir,
                    std::env::current_exe().ok().as_deref(),
                )
                .ok()?
                .into_iter()
                .filter(|r| r.reason.is_none() && !r.is_dir)
                .map(|r| r.path)
                .collect();
            arrivals.retain(|(path, _)| allowed.contains(path));
        }
        let current = fs::canonicalize(&base).ok()?;
        if FileIdentity::directory_id(&current).ok()? != id
            || library::same_or_child(&current, &fs::canonicalize(shared).ok()?)
        {
            return None;
        }
        Some((state, arrivals))
    }
}

struct RunningScan {
    rx: mpsc::Receiver<(Scope, Observations, Arrivals)>,
    stale: bool,
}

#[derive(Default)]
pub(super) struct Watch {
    state: Observations,
    running: Option<RunningScan>,
}

impl Watch {
    fn invalidate(&mut self) {
        if let Some(task) = &mut self.running {
            task.stale = true;
        }
    }

    // Retain the receiver until even a very slow scan returns. Toggling
    // settings repeatedly cannot start several scans of an offline drive.
    pub(super) fn reset(&mut self) {
        self.invalidate();
        if self.state.ready || !self.state.known.is_empty() {
            self.state = Observations::default();
        }
    }

    // Take the initial baseline while Settings is open. Later observations
    // wait for the drawer to resume.
    fn schedule(&mut self, paused: bool, scope: impl FnOnce() -> Scope) {
        if self.running.is_some() || (paused && self.state.ready) {
            return;
        }
        let scope = scope();
        let previous = self.state.clone();
        let (tx, rx) = mpsc::channel();
        self.running = Some(RunningScan { rx, stale: false });
        std::thread::spawn(move || {
            let (next, arrivals) = scope.scan(previous).unwrap_or_default();
            let _ = tx.send((scope, next, arrivals));
        });
    }

    fn receive(&mut self, paused: bool, scope: impl FnOnce() -> Scope) -> Arrivals {
        let Some(task) = &mut self.running else {
            return vec![];
        };
        // A paused drawer may finish the initial baseline but must neither
        // consume a retry nor dispatch a batch observed before the pause.
        task.stale |= paused && self.state.ready;
        let reply = task.rx.try_recv();
        if matches!(reply, Err(mpsc::TryRecvError::Empty)) {
            return vec![];
        }
        let stale = task.stale;
        self.running = None;
        if stale {
            return vec![];
        }
        let Ok((original, next, arrivals)) = reply else {
            self.reset();
            return vec![];
        };
        if original != scope() {
            return vec![];
        }
        self.state = next;
        arrivals
    }

    fn settle(&mut self, path: &Path) {
        self.invalidate();
        Arc::make_mut(&mut self.state.known).insert(path_key(path), None);
    }

    pub(super) fn completed(&mut self, path: &Path, result: &Outcome) {
        match result {
            Outcome::Moved(dest) => {
                // The worker verified removal. A same-name arrival before the
                // next poll is a new candidate even if we never saw a gap.
                Arc::make_mut(&mut self.state.known).remove(&path_key(path));
                self.settle(dest);
            }
            Outcome::Restored(dest) => self.settle(dest),
            Outcome::Copied(_) | Outcome::Tagged(_) | Outcome::Review(_) => self.settle(path),
            _ => {}
        }
    }
}

impl Observations {
    fn poll(
        &mut self,
        paths: Vec<PathBuf>,
        identify: impl Fn(&Path) -> Option<FileIdentity>,
    ) -> Arrivals {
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
        self.known = Arc::new(next);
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
        desktop_path(&self.dir, self.sandbox)
    }

    pub(super) fn watch_restored(&mut self, p: &Path) {
        if self.prefs.watch {
            self.watch.settle(p);
        }
    }

    fn watch_enabled(&self) -> bool {
        self.prefs.watch
            && !self.prefs_save.failed()
            && self.shot.is_none()
            && self.library.load_error().is_none()
    }

    fn watch_paused(&self) -> bool {
        self.organize.is_some()
            || self.transfer.is_some()
            || self.new_folder.is_some()
            || self.recycling.is_some()
            || self.editor.is_some()
            || self.tag_scan.is_some()
            || self.settings
            || self.files.active()
    }

    pub(super) fn watch_tick(&mut self) {
        if !self.watch_enabled() {
            self.watch.reset();
            return;
        }
        self.watch.schedule(self.watch_paused(), || {
            Scope::new(&self.dir, self.sandbox, self.prefs.skip, &self.library)
        });
    }

    pub(super) fn poll_watch(&mut self) {
        if self.watch.running.is_none() {
            return;
        }
        let enabled = self.watch_enabled();
        if !enabled {
            self.watch.reset();
        }
        let waiting = enabled && !self.watch.state.ready;
        let restart = waiting && self.watch.running.as_ref().is_some_and(|job| job.stale);
        let ready = self.watch.receive(self.watch_paused(), || {
            Scope::new(&self.dir, self.sandbox, self.prefs.skip, &self.library)
        });
        if restart && self.watch.running.is_none() {
            // A reset invalidated the previous scan. Rebaseline immediately
            // after it retires, but never spin on a real directory failure.
            self.watch_tick();
        } else if waiting && self.watch.state.ready && self.settings {
            self.notify("自动收纳已就绪，将检查之后新增的文件");
        }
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
                self.watch.reset();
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
        fn await_scan(&mut self, paused: bool, scope: impl Fn() -> Scope) -> Arrivals {
            let start = Instant::now();
            loop {
                let arrivals = self.receive(paused, &scope);
                if self.running.is_none() {
                    return arrivals;
                }
                assert!(start.elapsed() < Duration::from_secs(15));
                std::thread::sleep(Duration::from_millis(1));
            }
        }

        fn observe(&mut self, current: Vec<(PathBuf, u64, u64)>) -> Vec<PathBuf> {
            let paths = current.iter().map(|(p, _, _)| p.clone()).collect();
            self.state
                .poll(paths, |path| {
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
        library::tests::fixture(|dir| {
            let desktop = dir.join("Desktop");
            fs::create_dir(&desktop).unwrap();
            fs::create_dir(dir.join("PublicDesktop")).unwrap();
            let lib = Library::load(dir, &dir.join("vault"));
            let scope = || Scope::new(dir, true, false, &lib);
            let sample = |watch: &mut Watch, paused| {
                watch.schedule(paused, scope);
                watch.await_scan(paused, scope)
            };
            let old = desktop.join("old.txt");
            let new = desktop.join("new.txt");
            fs::write(&old, b"old").unwrap();
            let mut watch = Watch::default();
            assert!(sample(&mut watch, true).is_empty());
            assert!(watch.state.ready);
            fs::write(&new, b"new").unwrap();
            for _ in 0..5 {
                assert!(sample(&mut watch, true).is_empty());
            }
            for _ in 0..2 {
                assert!(sample(&mut watch, false).is_empty());
            }
            let id = FileIdentity::read(&new).unwrap();
            assert_eq!(sample(&mut watch, false), [(new.clone(), id)]);
            assert!(old.exists() && new.exists());
            let offline = dir.join("offline");
            fs::rename(&desktop, &offline).unwrap();
            assert!(sample(&mut watch, false).is_empty());
            assert!(!watch.state.ready);
            fs::rename(&offline, &desktop).unwrap();
            for _ in 0..5 {
                assert!(sample(&mut watch, false).is_empty());
            }
        });
    }

    #[test]
    fn delayed_scan_never_reverts_a_pause_reset_completion_or_rule_change() {
        library::tests::fixture(|dir| {
            let path = dir.join("incoming.txt");
            fs::write(&path, b"sample").unwrap();
            let version = FileIdentity::read(&path).unwrap();
            let lib = Library::load(dir, &dir.join("vault"));
            let scope = || Scope::new(dir, true, false, &lib);
            for action in 0..5 {
                let mut watch = Watch::default();
                watch.state.ready = true;
                let (tx, rx) = mpsc::channel();
                watch.running = Some(RunningScan { rx, stale: false });
                match action {
                    0 => watch.reset(),
                    1 => watch.completed(&path, &Outcome::Copied(dir.join("copy"))),
                    2 => assert!(watch.receive(true, scope).is_empty()),
                    3 => watch.settle(&path),
                    _ => {}
                }
                watch.schedule(false, || panic!("scan was still in flight"));
                let arrivals = vec![(path.clone(), version.clone())];
                tx.send((scope(), Observations::default(), arrivals))
                    .unwrap();
                let reply = watch.receive(false, || Scope::new(dir, true, action == 4, &lib));
                assert!(reply.is_empty());
                assert!(watch.running.is_none());
                assert_eq!(watch.state.ready, action != 0);
                assert_eq!(
                    watch.state.known.contains_key(&path_key(&path)),
                    matches!(action, 1 | 3)
                );
            }
        });
    }

    #[test]
    fn background_scan_respects_exclusions_and_rebaselines_after_redirection() {
        library::tests::fixture(|dir| {
            let desktop = dir.join("Desktop");
            let public = dir.join("PublicDesktop");
            fs::create_dir(&desktop).unwrap();
            fs::create_dir(&public).unwrap();
            let lib = Library::load(dir, &dir.join("vault"));
            let scope = Scope::new(dir, true, true, &lib);
            let (mut state, _) = scope.scan(Observations::default()).unwrap();
            for file in ["ok.txt", "blocked.lnk", ".hidden", "temp.part"] {
                fs::write(desktop.join(file), b"test").unwrap();
            }
            fs::write(public.join("shared.txt"), b"shared").unwrap();
            for poll in 0..3 {
                let (next, arrivals) = scope.scan(state).unwrap();
                assert_eq!(arrivals.len(), usize::from(poll == 2));
                if poll == 2 {
                    assert_eq!(arrivals[0].0, desktop.join("ok.txt"));
                }
                state = next;
            }
            fs::rename(&desktop, dir.join("old")).unwrap();
            fs::create_dir(&desktop).unwrap();
            fs::write(desktop.join("existing.txt"), b"existing").unwrap();
            for _ in 0..5 {
                let (next, arrivals) = scope.scan(state).unwrap();
                assert!(arrivals.is_empty());
                state = next;
            }
            fs::rename(public, dir.join("unknown")).unwrap();
            assert!(scope.scan(state).is_none());
        });
    }

    #[test]
    #[ignore = "desktop scan versus UI dispatch and result handling, in temporary fixtures"]
    fn bench_watch() {
        for count in [30, 300] {
            library::tests::fixture(|dir| {
                let desktop = dir.join("Desktop");
                fs::create_dir(&desktop).unwrap();
                fs::create_dir(dir.join("PublicDesktop")).unwrap();
                let lib = Library::load(dir, &dir.join("vault"));
                let scope = || Scope::new(dir, true, false, &lib);
                let write = |n| fs::write(desktop.join(format!("f{n}.txt")), b"test").unwrap();
                (count..300).for_each(write);
                let (mut state, _) = scope().scan(Observations::default()).unwrap();
                (0..count).for_each(write);
                for _ in 0..2 {
                    (state, _) = scope().scan(state).unwrap();
                }
                let mut ui = Vec::new();
                let mut sync = Vec::new();
                for _ in 0..7 {
                    let start = Instant::now();
                    let (_, rows) = scope().scan(state.clone()).unwrap();
                    sync.push(start.elapsed());
                    assert_eq!(rows.len(), count);
                    let mut watch = Watch {
                        state: state.clone(),
                        ..Default::default()
                    };
                    // The UI normally drops the last copy of the old map on receipt.
                    watch.state.known = Arc::new((*state.known).clone());
                    let start = Instant::now();
                    watch.schedule(false, scope);
                    let mut busy = start.elapsed();
                    loop {
                        let tick = Instant::now();
                        let rows = watch.receive(false, scope);
                        if watch.running.is_none() {
                            let (paths, ids): (Vec<_>, Vec<_>) = rows.into_iter().unzip();
                            busy += tick.elapsed();
                            assert_eq!((paths.len(), ids.len()), (count, count));
                            break;
                        }
                        busy += tick.elapsed();
                        assert!(start.elapsed() < Duration::from_secs(15));
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    ui.push(busy);
                }
                ui.sort();
                sync.sort();
                println!(
                    "watch count={count} sync_ns={} ui_ns={}",
                    sync[3].as_nanos(),
                    ui[3].as_nanos()
                );
            });
        }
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
            let mut watch = Observations::default();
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
