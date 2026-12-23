//! Desktop intake and portable preferences. Neither the vault nor its origin
//! records are part of an exported preferences file.
use super::*;
use std::{collections::HashSet, io::Write, time::UNIX_EPOCH};

const SETTLED: u8 = u8::MAX;

fn key(path: &Path) -> PathBuf {
    PathBuf::from(path.to_string_lossy().replace('/', "\\").to_lowercase())
}

impl Watch {
    fn observe(&mut self, current: Vec<(PathBuf, u64, u64)>) -> Vec<PathBuf> {
        let mut fresh = Vec::new();
        let mut next = HashMap::with_capacity(current.len());
        for (path, size, changed) in current {
            let name = key(&path);
            let state = match self.known.get(&name).copied() {
                _ if !self.ready => SETTLED,
                Some((_, _, SETTLED)) => SETTLED,
                Some((n, t, attempts)) if (n, t) == (size, changed) => {
                    if attempts >= 1 {
                        fresh.push(path);
                        SETTLED
                    } else {
                        attempts + 1
                    }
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
    after.tags = data.tags;
    after.mappings = data.mappings;
    // Keep a local tag if removing it would orphan already collected files.
    for tag in &lib.tags {
        if lib.items.iter().any(|i| i.tag == tag.name)
            && !after.tags.iter().any(|t| t.name == tag.name)
        {
            after.tags.push(tag.clone());
        }
    }
    after.save()?;
    let result = library::atomic_write(&dir.join("settings.json"), |out| {
        Ok(serde_json::to_writer_pretty(out, &data.prefs)?)
    });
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
            &self.library.root,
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
            self.watch.known.insert(key(p), (0, 0, SETTLED));
        }
    }

    pub(super) fn watch_tick(&mut self) {
        if self.organize.is_some() {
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
        watch.known.insert(key(&restored), (0, 0, SETTLED));
        for n in 0..5 {
            let arrivals = watch.observe(vec![
                (old.clone(), n, n),
                (restored.clone(), n, n),
                (new.clone(), n.min(1), 1),
            ]);
            if n == 3 {
                assert_eq!(arrivals, vec![new.clone()]);
            } else {
                assert!(arrivals.is_empty());
            }
        }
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
                        watch.known.insert(key(&file), (0, 0, SETTLED));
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
                settled |= should_emit;
            }
        }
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
