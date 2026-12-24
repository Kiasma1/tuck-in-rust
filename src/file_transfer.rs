//! File picker, desktop watcher and direct drops share the desktop batch worker.
//! Only the worker writes the library until the UI consumes its final snapshot.
use super::*;
use std::collections::HashMap;

pub(crate) enum Operation {
    Collect {
        tag: Option<String>,
        copy: bool,
        subfolders: bool,
        // Watch jobs and confirmation dialogs carry the versions seen before dispatch.
        expected: Option<Vec<FileIdentity>>,
    },
    Move(PathBuf, library::FileId),
    Restore,
}

impl Operation {
    pub(crate) fn moving(dir: PathBuf) -> Result<Self, String> {
        let id = FileIdentity::directory_id(&dir)?;
        Ok(Self::Move(dir, id))
    }

    // The same selection can arrive in either order from a grid, search or
    // Explorer. Decide containment before touching any source. Preserve the
    // original spelling for moves, index updates, and shell drag payloads.
    pub(crate) fn roots(paths: &[PathBuf]) -> Result<Vec<usize>, String> {
        if paths.len() < 2 {
            return Ok(vec![0; paths.len()]);
        }
        let keys = paths
            .iter()
            .map(|path| {
                fs::canonicalize(path)
                    .map(|real| library::path_key(&real))
                    .map_err(|e| format!("无法核对所选路径 {} · {e}", path.display()))
            })
            .collect::<Result<Vec<_>, _>>()?;
        // Keep the first spelling of each path and assign every explicit
        // child to its outermost selected ancestor, independent of order.
        let indices: HashMap<&Path, usize> = keys
            .iter()
            .enumerate()
            .rev()
            .map(|(i, key)| (key.as_path(), i))
            .collect();
        Ok(keys
            .iter()
            .enumerate()
            .map(|(i, key)| {
                key.ancestors()
                    .filter_map(|a| indices.get(a).copied())
                    .last()
                    .unwrap_or(i)
            })
            .collect())
    }

    pub(crate) fn top_level(paths: Vec<PathBuf>) -> Result<Vec<PathBuf>, String> {
        let roots = Self::roots(&paths)?;
        Ok(paths
            .into_iter()
            .enumerate()
            .filter_map(|(i, path)| (i == roots[i]).then_some(path))
            .collect())
    }

    pub(crate) fn confirmed_drop(
        paths: &[PathBuf],
        tag: Option<String>,
        subfolders: bool,
        confirm: impl FnOnce() -> bool,
    ) -> Result<Option<Self>, String> {
        let expected = paths
            .iter()
            .map(|p| {
                FileIdentity::read(p)
                    .ok_or_else(|| format!("无法确认文件身份，已取消移动 · {}", p.display()))
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(confirm().then_some(Self::Collect {
            tag,
            copy: false,
            subfolders,
            expected: Some(expected),
        }))
    }

    fn label(&self) -> &'static str {
        match self {
            Self::Collect { copy: true, .. } => "复制收纳",
            Self::Collect { .. } => "移动收纳",
            Self::Move(..) => "移动",
            Self::Restore => "还原",
        }
    }

    fn run(
        &self,
        lib: &mut Library,
        paths: &[PathBuf],
        stop: &AtomicBool,
        mut report: impl FnMut(usize, Outcome),
    ) {
        // Manual jobs snapshot the batch on this worker before moving its first
        // item. Never replace the watcher or dialog snapshot with a later version.
        let mut originals = Vec::with_capacity(paths.len());
        for (i, path) in paths.iter().enumerate() {
            if stop.load(Ordering::Acquire) {
                return;
            }
            let original = match self {
                Self::Collect {
                    expected: Some(versions),
                    ..
                } => versions.get(i).cloned(),
                _ => FileIdentity::read(path),
            };
            if matches!(self, Self::Move(..)) {
                if let Err(e) = lib.check_source(path) {
                    report(i, Outcome::Failed(e));
                    return;
                }
                if original.is_none() {
                    report(i, Outcome::Failed("无法确认文件身份，已取消移动".into()));
                    return;
                }
            }
            originals.push(original);
        }
        let collapse = matches!(self, Self::Move(..))
            || matches!(
                self,
                Self::Collect {
                    expected: Some(_),
                    ..
                }
            ) && originals.iter().flatten().any(|item| item.stamp.directory);
        let mut covered = HashMap::<usize, Vec<usize>>::new();
        let roots = if collapse && paths.len() > 1 {
            match Self::roots(paths) {
                Ok(roots) => {
                    for (i, &root) in roots.iter().enumerate() {
                        if i != root {
                            if originals[i].is_none()
                                || FileIdentity::read(&paths[i]) != originals[i]
                            {
                                report(i, Outcome::Failed("所选子项已变化，已取消移动".into()));
                                return;
                            }
                            covered.entry(root).or_default().push(i);
                        }
                    }
                    Some(roots)
                }
                Err(e) => {
                    report(0, Outcome::Failed(e));
                    return;
                }
            }
        } else {
            None
        };
        for (i, (path, original)) in paths.iter().zip(&originals).enumerate() {
            if stop.load(Ordering::Acquire) {
                break;
            }
            if roots.as_ref().is_some_and(|roots| roots[i] != i) {
                // Account for an alias or a child without moving it separately.
                report(i, Outcome::Pending);
                continue;
            }
            let Some(original) = original else {
                report(i, Outcome::Failed("项目已变化或无法访问，已跳过".into()));
                continue;
            };
            if covered.get(&i).is_some_and(|children| {
                children
                    .iter()
                    .any(|&child| FileIdentity::read(&paths[child]) != originals[child])
            }) {
                report(i, Outcome::Failed("所选子项已变化，已取消移动".into()));
                return;
            }
            if !matches!(self, Self::Collect { .. })
                && Some(original) != FileIdentity::read(path).as_ref()
            {
                report(i, Outcome::Failed("项目已变化或无法访问，已跳过".into()));
                continue;
            }
            let result = match self {
                Self::Collect {
                    tag,
                    copy,
                    subfolders,
                    ..
                } => lib.collect_checked(path, tag.as_deref(), *copy, *subfolders, Some(original)),
                Self::Move(dir, id) => lib.move_to_checked(path, dir, original, *id),
                Self::Restore => lib.restore_checked(path, original),
            };
            let outcome = result.unwrap_or_else(Outcome::Failed);
            let suspended = matches!(outcome, Outcome::Review(_)) && lib.load_error().is_some();
            report(i, outcome);
            if suspended {
                break;
            }
        }
    }
}

pub(crate) struct Transfer {
    worker: Worker,
    paths: Arc<[PathBuf]>,
    action: &'static str,
    collecting: bool,
    started: Instant,
    stats: Stats,
    error: Option<String>,
    reviews: Vec<String>,
    destination: Option<PathBuf>,
}

impl Transfer {
    fn new(lib: &Library, paths: Vec<PathBuf>, op: Operation) -> Self {
        let paths: Arc<[PathBuf]> = paths.into();
        let work = paths.clone();
        let action = op.label();
        let collecting = matches!(op, Operation::Collect { .. });
        let task = if matches!(op, Operation::Restore) {
            Task::Restore
        } else {
            Task::Collect
        };
        let worker = Worker::spawn(task, lib, paths.len(), move |lib, stop, tx| {
            op.run(lib, &work, stop, |index, result| {
                if tx.send(Update::Item(index, result, None)).is_err() {
                    stop.store(true, Ordering::Release);
                }
            });
        });
        Self {
            worker,
            paths,
            action,
            collecting,
            started: Instant::now(),
            stats: Stats::default(),
            error: None,
            reviews: Vec::new(),
            destination: None,
        }
    }

    pub(crate) fn stop(&self) {
        self.worker.stop();
    }

    fn summary(&self) -> String {
        let w = &self.worker;
        let mut status = self.stats.summary();
        if self.stats.kept > 0 {
            status.push_str(&format!(" · 合并重复或子项 {} 项", self.stats.kept));
        }
        if w.done < w.total {
            if !status.is_empty() {
                status.push_str(" · ");
            }
            status.push_str(&format!("已停止，{} 项未处理", w.total - w.done));
        }
        if let Some(error) = &self.error {
            status.push_str(&format!(" · {error}"));
        } else if let Some(dest) = &self.destination {
            status.push_str(&format!(" · {}", dest.display()));
        }
        status
    }

    pub(crate) fn show(&self, ui: &mut Ui, screen: Rect, pointer: Pos2) -> bool {
        ui.ctx().request_repaint_after(Duration::from_millis(50));
        if self.started.elapsed() < Duration::from_millis(180) {
            return false;
        }
        let w = &self.worker;
        let width = (screen.width() - 24.).clamp(220., 416.);
        let r = rect(
            screen.center().x - width / 2.,
            screen.bottom() - 118.,
            width,
            78.,
        );
        let p = ui.painter().clone();
        panel(&p, r, 14, gray(35), 65);
        let x = r.left() + 16.;
        let y = r.top();
        let text_w = width - 110.;
        let stopping = w.cancel.load(Ordering::Acquire);
        let caption = if stopping {
            "正在完成当前项目…".into()
        } else {
            format!("正在{}   {} / {} 项", self.action, w.done, w.total)
        };
        clip_text(
            &p,
            rect(x, y + 10., text_w, 18.),
            &caption,
            13.,
            true,
            gray(240),
        );
        if let Some(path) = self.paths.get(w.done) {
            clip_text(
                &p,
                rect(x, y + 32., text_w, 16.),
                &leaf(path),
                11.5,
                false,
                gray(185),
            );
        }
        let track = rect(x, y + 59., width - 32., 5.);
        p.rect_filled(track, 3, gray(64));
        p.rect_filled(
            rect(
                x,
                track.top(),
                track.width() * w.done as f32 / w.total as f32,
                5.,
            ),
            3,
            BLUE,
        );
        if !stopping
            && button(
                ui,
                rect(r.right() - 78., y + 15., 62., 30.),
                "transfer-stop",
                "停止",
                false,
            )
        {
            self.stop();
        }
        r.expand(4.).contains(pointer)
    }
}

impl App {
    pub(crate) fn start_transfer(&mut self, paths: Vec<PathBuf>, op: Operation) {
        if paths.is_empty() || self.transfer.is_some() || self.organize.is_some() {
            return;
        }
        if self.sandbox
            && !matches!(op, Operation::Collect { copy: true, .. })
            && (paths.iter().any(|p| !self.allowed_path(p))
                || matches!(&op, Operation::Move(dir, _) if !self.allowed_path(dir)))
        {
            self.notify("测试模式仅允许复制外部文件");
            return;
        }
        self.transfer = Some(Transfer::new(&self.library, paths, op));
    }

    pub(crate) fn poll_transfer(&mut self) {
        let Some(mut job) = self.transfer.take() else {
            return;
        };
        loop {
            match job.worker.rx.try_recv() {
                Ok(Update::Item(i, outcome, _)) => {
                    job.worker.done += 1;
                    let path = &job.paths[i];
                    if self.prefs.watch {
                        self.watch.completed(path, &outcome);
                    }
                    job.stats.record(&outcome);
                    match outcome {
                        Outcome::Moved(dest) | Outcome::Copied(dest) | Outcome::Restored(dest) => {
                            if !job.collecting {
                                job.destination = Some(if job.worker.task == Task::Restore {
                                    dest
                                } else {
                                    dest.parent().unwrap_or(&dest).to_owned()
                                });
                            }
                        }
                        Outcome::Tagged(_) | Outcome::Pending => {}
                        Outcome::Review(e) => job.reviews.push(e),
                        Outcome::Failed(e) => {
                            job.error
                                .get_or_insert_with(|| format!("{} · {e}", leaf(path)));
                        }
                        _ => unreachable!(),
                    }
                }
                Ok(Update::Finished(lib)) => {
                    self.library = *lib;
                    if job.worker.cancel.load(Ordering::Acquire) {
                        // A stopped watch batch must not silently restart next poll.
                        for p in &job.paths[job.worker.done..] {
                            self.watch_restored(p);
                        }
                    }
                    self.reload_files(self.library.files_may_have_changed);
                    // A watcher job can finish with the drawer closed. Let the
                    // user read both paths before dismissing an uncertain result.
                    if !job.reviews.is_empty() {
                        rfd::MessageDialog::new()
                            .set_parent(self)
                            .set_title("Tuck In · 请核对传输结果")
                            .set_level(rfd::MessageLevel::Warning)
                            .set_description(job.reviews.join("\n\n"))
                            .show();
                    }
                    self.notify(job.summary());
                    return;
                }
                Err(TryRecvError::Empty) => {
                    self.transfer = Some(job);
                    return;
                }
                Err(TryRecvError::Disconnected) => {
                    self.library = Library::load_in(&self.dir, &self.library.root, self.sandbox);
                    self.reload_files(true);
                    self.notify("传输中断，已重新读取索引，请核对原位置和目标目录");
                    return;
                }
                Ok(Update::Scanned(_)) => unreachable!(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::tests::fixture;

    fn collect(copy: bool) -> Operation {
        Operation::Collect {
            tag: None,
            copy,
            subfolders: false,
            expected: None,
        }
    }

    fn finish(job: &Transfer) -> (Vec<(usize, Outcome)>, Library) {
        let mut events = vec![];
        loop {
            match job.worker.rx.recv_timeout(Duration::from_secs(10)).unwrap() {
                Update::Item(i, outcome, _) => events.push((i, outcome)),
                Update::Finished(library) => return (events, *library),
                Update::Scanned(_) => panic!("unexpected scan"),
            }
        }
    }

    #[test]
    fn folder_and_descendants_move_together_in_both_selection_orders() {
        for parent_first in [true, false] {
            fixture(|base| {
                let lib = Library::load(&base.join("cfg"), &base.join("vault"));
                let project = base.join("project");
                let sub = project.join("sub");
                let dest = base.join("mapped");
                let sibling = base.join("project2");
                fs::create_dir_all(&sub).unwrap();
                fs::create_dir(&dest).unwrap();
                fs::write(&sibling, b"other").unwrap();
                let child = sub.join("child.txt");
                fs::write(&child, b"inside").unwrap();
                let mut paths = vec![project.clone(), child.clone(), sub, child, sibling.clone()];
                if !parent_first {
                    paths.reverse();
                }
                let roots = Operation::top_level(paths.clone()).unwrap();
                assert_eq!(roots.len(), 2);
                assert!(roots.contains(&project) && roots.contains(&sibling));
                let job = Transfer::new(&lib, paths, Operation::moving(dest.clone()).unwrap());
                let (events, _) = finish(&job);
                assert_eq!(
                    events
                        .iter()
                        .filter(|(_, o)| matches!(o, Outcome::Moved(_)))
                        .count(),
                    2
                );
                assert_eq!(
                    events
                        .iter()
                        .filter(|(_, o)| matches!(o, Outcome::Pending))
                        .count(),
                    3
                );
                assert_eq!(
                    fs::read(dest.join("project/sub/child.txt")).unwrap(),
                    b"inside"
                );
                assert_eq!(fs::read(dest.join("project2")).unwrap(), b"other");
                assert!(!project.exists() && !dest.join("child.txt").exists());
            });
        }
    }

    #[test]
    fn confirmed_nested_selection_keeps_every_explicit_version() {
        fixture(|base| {
            let lib = Library::load(&base.join("cfg"), &base.join("vault"));
            let parent = base.join("project");
            let child = parent.join("sub/file.txt");
            fs::create_dir_all(child.parent().unwrap()).unwrap();
            fs::write(&child, b"old").unwrap();
            let paths = vec![child.clone(), parent.clone()];
            let op = Operation::confirmed_drop(&paths, None, false, || {
                fs::write(&child, b"modified").unwrap();
                true
            })
            .unwrap()
            .unwrap();
            let (events, saved) = finish(&Transfer::new(&lib, paths.clone(), op));
            assert!(matches!(&events[..], [(0, Outcome::Failed(_))]));
            assert!(parent.is_dir() && !saved.files_may_have_changed);
            let op = Operation::confirmed_drop(&paths, None, false, || true)
                .unwrap()
                .unwrap();
            let (events, _) = finish(&Transfer::new(&lib, paths, op));
            assert!(matches!(
                &events[..],
                [(0, Outcome::Pending), (1, Outcome::Moved(_))]
            ));
            assert_eq!(
                fs::read(lib.root.join("project/sub/file.txt")).unwrap(),
                b"modified"
            );
        });
    }

    #[test]
    fn move_target_is_pinned_from_drop_through_the_last_item() {
        fixture(|base| {
            let mut lib = Library::load(&base.join("cfg"), &base.join("vault"));
            let target = base.join("mapped");
            let previous = base.join("old");
            fs::create_dir(&target).unwrap();
            let paths = ["a.txt", "b.txt", "c.txt"].map(|name| base.join(name));
            for path in &paths {
                fs::write(path, b"keep").unwrap();
            }
            let op = Operation::moving(target.clone()).unwrap();
            let mut events = Vec::new();
            op.run(&mut lib, &paths, &AtomicBool::new(false), |i, result| {
                events.push(result);
                if i == 0 {
                    fs::rename(&target, &previous).unwrap();
                    fs::create_dir(&target).unwrap();
                }
            });
            assert!(matches!(events[0], Outcome::Moved(_)));
            assert!(events[1..].iter().all(|r| matches!(r, Outcome::Failed(_))));
            assert!(previous.join("a.txt").is_file() && paths[1].is_file() && paths[2].is_file());
            assert_eq!(target.read_dir().unwrap().count(), 0);
            op.run(
                &mut lib,
                &paths[1..],
                &AtomicBool::new(false),
                |_, result| {
                    assert!(matches!(result, Outcome::Failed(_)));
                },
            );
            assert!(paths[1].is_file() && paths[2].is_file());
        });
    }

    #[test]
    fn external_drop_authorizes_only_the_file_seen_before_confirmation() {
        fixture(|base| {
            let lib = Library::load(&base.join("cfg"), &base.join("vault"));
            let path = base.join("draft.pdf");
            let previous = base.join("first.pdf");
            let paths = vec![path.clone()];
            assert!(Operation::confirmed_drop(&paths, None, false, || panic!(
                "prompted for missing path"
            ))
            .is_err());
            fs::write(&path, b"old").unwrap();
            assert!(Operation::confirmed_drop(&paths, None, false, || false)
                .unwrap()
                .is_none());
            let op = Operation::confirmed_drop(&paths, None, false, || {
                fs::rename(&path, &previous).unwrap();
                fs::write(&path, b"new").unwrap();
                true
            })
            .unwrap()
            .unwrap();
            let (events, saved) = finish(&Transfer::new(&lib, paths, op));
            assert!(matches!(&events[..], [(0, Outcome::Failed(_))]));
            assert_eq!(fs::read(previous).unwrap(), b"old");
            assert_eq!(fs::read(path).unwrap(), b"new");
            assert!(saved.items.is_empty() && !saved.files_may_have_changed);
        });
    }

    #[test]
    fn a_review_required_by_a_partial_copy_stops_the_batch() {
        use std::os::windows::fs::OpenOptionsExt;
        fixture(|base| {
            let lib = Library::load(&base.join("cfg"), &base.join("vault"));
            let dir = base.join("draft");
            fs::create_dir(&dir).unwrap();
            let source = dir.join("locked");
            let next = base.join("second.txt");
            fs::write(&source, b"locked").unwrap();
            fs::write(&next, b"next").unwrap();
            let _locked = fs::File::options()
                .read(true)
                .share_mode(0)
                .open(&source)
                .unwrap();
            let (events, after) =
                finish(&Transfer::new(&lib, vec![dir, next.clone()], collect(true)));
            assert!(matches!(&events[..], [(0, Outcome::Review(_))]));
            assert!(after.load_error().is_some());
            assert!(next.is_file() && !lib.root.join("second.txt").exists());
        });
    }

    #[test]
    fn watched_batch_skips_changes_before_dispatch_and_between_items() {
        fixture(|base| {
            let mut lib = Library::load(&base.join("cfg"), &base.join("vault"));
            let paths = ["first", "same-name", "folder", "edited", "already-changed"]
                .map(|name| base.join(name));
            for p in &paths {
                fs::write(p, "data").unwrap();
            }
            let expected = paths
                .iter()
                .map(|p| FileIdentity::read(p).unwrap())
                .collect();
            fs::write(&paths[4], "edited during dispatch").unwrap();
            let op = Operation::Collect {
                copy: false,
                tag: None,
                subfolders: false,
                expected: Some(expected),
            };
            let mut seen = 0;
            op.run(&mut lib, &paths, &AtomicBool::new(false), |i, result| {
                seen += 1;
                if i == 0 {
                    assert!(matches!(result, Outcome::Moved(_)));
                    fs::rename(&paths[1], base.join("original")).unwrap();
                    fs::write(&paths[1], "data").unwrap();
                    fs::rename(&paths[2], base.join("original-2")).unwrap();
                    fs::create_dir(&paths[2]).unwrap();
                    fs::write(paths[2].join("child"), "keep").unwrap();
                    fs::write(&paths[3], "still downloading").unwrap();
                } else {
                    assert!(matches!(result, Outcome::Failed(_)), "{i}: {result:?}");
                }
            });
            assert_eq!(seen, paths.len());
            assert_eq!(lib.items.len(), 1);
            assert_eq!(fs::read(&paths[1]).unwrap(), b"data");
            assert_eq!(fs::read(paths[2].join("child")).unwrap(), b"keep");
            assert_eq!(fs::read(&paths[3]).unwrap(), b"still downloading");
            assert_eq!(fs::read(&paths[4]).unwrap(), b"edited during dispatch");
        });
    }

    #[test]
    fn worker_distinguishes_retagging_from_physical_transfers() {
        fixture(|base| {
            let vault = base.join("vault");
            fs::create_dir(&vault).unwrap();
            let lib = Library::load(&base.join("cfg"), &vault);
            let inside = vault.join("existing.txt");
            let outside = base.join("new.txt");
            fs::write(&inside, "original").unwrap();
            fs::write(&outside, "new").unwrap();
            let job = Transfer::new(&lib, vec![inside.clone(), outside], collect(false));
            let (events, after) = finish(&job);
            assert!(matches!(&events[..],
                [(0, Outcome::Tagged(p)), (1, Outcome::Moved(_))] if *p == inside));
            let mut stats = Stats::default();
            for (_, result) in &events {
                stats.record(result);
            }
            stats.record(&Outcome::Review("check both files".into()));
            assert_eq!(
                stats.summary(),
                "已移动 1 项 · 已更新标签 1 项 · 需要核对 1 项"
            );
            assert_eq!(after.items.len(), 2);
            assert!(after.files_may_have_changed, "a mixed batch moved a file");
            assert_eq!(fs::read(&inside).unwrap(), b"original");
            let job = Transfer::new(&after, vec![inside], collect(true));
            let (events, after) = finish(&job);
            assert!(matches!(&events[..], [(0, Outcome::Tagged(_))]));
            assert_eq!(after.items.len(), 2);
            assert!(
                !after.files_may_have_changed,
                "retagging inherits no prior writes"
            );
        });
    }

    #[test]
    fn worker_reports_failures_and_returns_the_saved_library() {
        fixture(|base| {
            let cfg = base.join("cfg");
            let vault = base.join("vault");
            let lib = Library::load(&cfg, &vault);
            let file = base.join("copy.txt");
            fs::write(&file, "first").unwrap();
            let job = Transfer::new(
                &lib,
                vec![base.join("missing"), file.clone()],
                collect(true),
            );
            let (events, after) = finish(&job);
            assert!(matches!(
                &events[..],
                [(0, Outcome::Failed(_)), (1, Outcome::Copied(_))]
            ));
            assert!(lib.items.is_empty());
            assert_eq!(after.items.len(), 1);
            assert_eq!(
                Library::load(&cfg, &vault).items[0].path,
                after.items[0].path
            );
            assert_eq!(fs::read(&after.items[0].path).unwrap(), b"first");
            assert!(file.exists());
        });
    }

    #[test]
    fn stop_between_items_preserves_finished_work_and_restore_records() {
        fixture(|base| {
            let cfg = base.join("cfg");
            let vault = base.join("vault");
            let mut lib = Library::load(&cfg, &vault);
            let paths = [base.join("done.txt"), base.join("next.txt")];
            for p in &paths {
                fs::write(p, "data").unwrap();
            }
            let stop = AtomicBool::new(false);
            collect(false).run(&mut lib, &paths, &stop, |index, outcome| {
                assert_eq!(index, 0);
                assert!(matches!(outcome, Outcome::Moved(_)));
                stop.store(true, Ordering::Release);
            });
            assert!(!paths[0].exists() && paths[1].exists());
            let saved = Library::load(&cfg, &vault);
            assert_eq!(saved.items.len(), 1);
            let job = Transfer::new(
                &saved,
                vec![saved.items[0].path.clone()],
                Operation::Restore,
            );
            let (events, after) = finish(&job);
            assert!(matches!(&events[..], [(0, Outcome::Restored(p))] if p == &paths[0]));
            assert!(after.items.is_empty());
            assert_eq!(fs::read(&paths[0]).unwrap(), b"data");
        });
    }

    #[test]
    fn failed_move_checks_preserve_search_but_partial_success_requires_a_scan() {
        fixture(|base| {
            let cfg = base.join("cfg");
            let lib = Library::load(&cfg, &base.join("vault"));
            let here = base.join("here");
            fs::create_dir(&here).unwrap();
            let file = here.join("here.txt");
            fs::write(&file, "keep").unwrap();
            let job = Transfer::new(
                &lib,
                vec![file.clone()],
                Operation::moving(here.clone()).unwrap(),
            );
            let (events, after) = finish(&job);
            assert!(matches!(&events[..], [(0, Outcome::Failed(_))]));
            assert!(!after.files_may_have_changed);
            let other = base.join("other.txt");
            fs::write(&other, "move").unwrap();
            let job = Transfer::new(&after, vec![other, file], Operation::moving(here).unwrap());
            let (events, after) = finish(&job);
            assert!(matches!(
                &events[..],
                [(0, Outcome::Moved(_)), (1, Outcome::Failed(_))]
            ));
            assert!(after.files_may_have_changed);
        });
    }

    #[test]
    fn queued_drop_preflights_every_source_before_moving_and_handles_collisions() {
        fixture(|base| {
            let lib = Library::load(&base.join("cfg"), &base.join("vault"));
            let file = base.join("note.txt");
            let dest = base.join("mapped");
            fs::create_dir(&dest).unwrap();
            fs::write(&file, "new").unwrap();
            fs::write(dest.join("note.txt"), "keep").unwrap();
            let job = Transfer::new(
                &lib,
                vec![file.clone(), base.join("missing")],
                Operation::moving(dest.clone()).unwrap(),
            );
            let (events, after) = finish(&job);
            assert!(matches!(&events[..], [(1, Outcome::Failed(_))]));
            assert!(!after.files_may_have_changed);
            assert!(file.exists());
            let job = Transfer::new(
                &lib,
                vec![file.clone()],
                Operation::moving(dest.clone()).unwrap(),
            );
            let (events, _) = finish(&job);
            assert!(
                matches!(&events[..], [(0, Outcome::Moved(p))] if p.parent()==Some(dest.as_path()) && fs::read(p).unwrap()==b"new")
            );
            assert_eq!(fs::read(dest.join("note.txt")).unwrap(), b"keep");
            assert!(!file.exists());
        });
    }

    #[test]
    fn renderer_can_cancel_while_the_worker_is_waiting() {
        fixture(|base| {
            let lib = Library::load(&base.join("cfg"), &base.join("vault"));
            let (go, resume) = mpsc::channel();
            let file = base.join("queued.txt");
            fs::write(&file, "keep").unwrap();
            let source = file.clone();
            let worker = Worker::spawn(Task::Collect, &lib, 1, move |lib, stop, _| {
                resume.recv_timeout(Duration::from_secs(5)).unwrap();
                collect(false).run(lib, &[source], stop, |_, _| panic!("cancelled job ran"));
            });
            assert!(matches!(worker.rx.try_recv(), Err(TryRecvError::Empty)));
            let job = Transfer {
                worker,
                paths: vec![file.clone()].into(),
                action: "移动收纳",
                collecting: true,
                started: Instant::now() - Duration::from_secs(1),
                stats: Stats::default(),
                error: None,
                reviews: Vec::new(),
                destination: None,
            };
            let ctx = Context::default();
            let mut fonts = FontDefinitions::default();
            fonts.families.insert(
                FontFamily::Name("bold".into()),
                fonts.families[&FontFamily::Proportional].clone(),
            );
            ctx.set_fonts(fonts);
            let bounds = rect(0., 0., 800., 600.);
            let cursor = pos2(561., 512.);
            let frame = |events| {
                let _ = ctx.run(
                    RawInput {
                        screen_rect: Some(bounds),
                        events,
                        ..Default::default()
                    },
                    |ctx| {
                        CentralPanel::default().frame(Frame::NONE).show(ctx, |ui| {
                            assert!(job.show(ui, bounds, cursor));
                        });
                    },
                );
            };
            frame(vec![Event::PointerMoved(cursor)]);
            for pressed in [true, false] {
                frame(vec![Event::PointerButton {
                    pos: cursor,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                }]);
            }
            assert!(job.worker.cancel.load(Ordering::Acquire));
            go.send(()).unwrap();
            let (events, saved) = finish(&job);
            assert!(events.is_empty() && saved.items.is_empty());
            assert!(!saved.files_may_have_changed);
            assert!(file.exists());
        });
    }
}
