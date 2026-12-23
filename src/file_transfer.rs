//! File picker, desktop watcher and direct drops share the desktop batch worker.
//! Only the worker writes the library until the UI consumes its final snapshot.
use super::*;

pub(crate) enum Operation {
    Collect {
        tag: Option<String>,
        copy: bool,
        subfolders: bool,
        // Watch jobs carry the exact versions that passed all three polls.
        expected: Option<Vec<FileIdentity>>,
    },
    Move(PathBuf),
    Restore,
}

impl Operation {
    fn label(&self) -> &'static str {
        match self {
            Self::Collect { copy: true, .. } => "复制收纳",
            Self::Collect { .. } => "移动收纳",
            Self::Move(_) => "移动",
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
        // item. Never replace a watcher snapshot with a later version.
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
            if matches!(self, Self::Move(_)) {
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
        for (i, (path, original)) in paths.iter().zip(originals).enumerate() {
            if stop.load(Ordering::Acquire) {
                break;
            }
            let Some(original) = original else {
                report(i, Outcome::Failed("项目已变化或无法访问，已跳过".into()));
                continue;
            };
            if !matches!(self, Self::Collect { .. })
                && Some(&original) != FileIdentity::read(path).as_ref()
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
                } => lib.collect_checked(path, tag.as_deref(), *copy, *subfolders, Some(&original)),
                Self::Move(dir) => lib.move_to_checked(path, dir, &original),
                Self::Restore => lib.restore_checked(path, &original),
            };
            report(i, result.unwrap_or_else(Outcome::Failed));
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
                || matches!(&op, Operation::Move(dir) if !self.allowed_path(dir)))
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
                        Outcome::Tagged(_) => {}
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
                    self.library = Library::load(&self.dir, &self.library.root);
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
            let job = Transfer::new(&lib, vec![file.clone()], Operation::Move(here.clone()));
            let (events, after) = finish(&job);
            assert!(matches!(&events[..], [(0, Outcome::Failed(_))]));
            assert!(!after.files_may_have_changed);
            let other = base.join("other.txt");
            fs::write(&other, "move").unwrap();
            let job = Transfer::new(&after, vec![other, file], Operation::Move(here));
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
                Operation::Move(dest.clone()),
            );
            let (events, after) = finish(&job);
            assert!(matches!(&events[..], [(1, Outcome::Failed(_))]));
            assert!(!after.files_may_have_changed);
            assert!(file.exists());
            let job = Transfer::new(&lib, vec![file.clone()], Operation::Move(dest.clone()));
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
