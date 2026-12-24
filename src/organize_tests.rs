use super::*;
use crate::library::tests::fixture;

// Supply both paths explicitly. No test resolves the account's real desktops.
fn sample(base: &Path) -> (Batch, Library, PathBuf, PathBuf) {
    let personal = base.join("personal");
    let shared = base.join("shared");
    for dir in [&personal, &shared] {
        fs::create_dir(dir).unwrap();
    }
    let sources = Sources {
        dirs: [Some(personal.clone()), Some(shared.clone())],
        data: base.join("settings"),
        exe: None,
        skip: false,
    };
    let lib = Library::load(&sources.data, &base.join("vault"));
    let batch = Batch {
        sources,
        copy: false,
        subfolders: false,
        tag: None,
    };
    (batch, lib, personal, shared)
}

fn run(batch: &Batch, lib: &mut Library, rows: &mut [Row]) {
    let jobs: Vec<_> = rows.iter().cloned().enumerate().collect();
    batch.run(
        lib,
        &jobs,
        &AtomicBool::new(false),
        |i, outcome, signature| {
            rows[i].stamp = signature;
            rows[i].outcome = outcome;
        },
    );
}

#[test]
fn mapping_added_after_preview_blocks_move_and_requires_explicit_copy() {
    fixture(|base| {
        let (mut batch, mut lib, personal, _) = sample(base);
        let parent = personal.join("work");
        let mapped = parent.join("重要");
        fs::create_dir_all(&mapped).unwrap();
        let child = mapped.join("report.txt");
        fs::write(&child, b"keep").unwrap();
        let mut stale = batch.sources.scan(&lib);
        assert!(stale[0].selected());
        lib.mappings.push(mapped);
        run(&batch, &mut lib, &mut stale);
        assert!(matches!(stale[0].outcome, Outcome::Failed(_)));

        let mut sheet = Sheet::idle(batch.sources.clone(), false);
        sheet.rows = batch.sources.scan(&lib);
        assert!(!sheet.rows[0].selectable());
        sheet.set_copy_mode(true);
        assert!(sheet.rows[0].selectable() && !sheet.rows[0].selected());
        sheet.toggle_group(false);
        assert_eq!(sheet.jobs(Task::Collect).len(), 1);
        sheet.set_copy_mode(false);
        assert!(sheet.jobs(Task::Collect).is_empty());
        sheet.set_copy_mode(true);
        assert!(sheet.jobs(Task::Collect).is_empty());
        sheet.toggle_group(false);
        batch.copy = true;
        run(&batch, &mut lib, &mut sheet.rows);
        assert!(matches!(sheet.rows[0].outcome, Outcome::Copied(_)));
        assert_eq!(fs::read(child).unwrap(), b"keep");
        assert_eq!(
            fs::read(lib.root.join("work/重要/report.txt")).unwrap(),
            b"keep"
        );
    });
}

#[test]
fn desktop_skips_inactive_vaults_and_rechecks_previously_selected_folders() {
    fixture(|base| {
        let (mut batch, mut lib, personal, _) = sample(base);
        let active = lib.root.clone();
        let parent = personal.join("projects");
        let previous = parent.join("archive");
        fs::create_dir_all(&previous).unwrap();
        let file = previous.join("receipt.txt");
        fs::write(&file, b"keep").unwrap();
        let mut stale = batch.sources.scan(&lib);
        assert_eq!(stale.len(), 1);
        assert!(stale[0].selected());

        // Switching vaults does not change the parent folder's metadata.
        lib.change_root(&previous).unwrap();
        lib.collect(&file, None, false, false).unwrap();
        lib.change_root(&active).unwrap();
        let mut lib = Library::load(&batch.sources.data, &active);
        assert_eq!(FileIdentity::read(&parent), stale[0].stamp);
        run(&batch, &mut lib, &mut stale);
        assert!(matches!(stale[0].outcome, Outcome::Failed(_)));
        for (desktop, protected) in [
            (&personal, &parent),
            (&parent, &previous),
            (&previous, &file),
        ] {
            batch.sources.dirs[0] = Some(desktop.clone());
            let rows = batch.sources.scan(&lib);
            assert_eq!(rows.len(), 1);
            assert_eq!(&rows[0].entry.path, protected);
            assert!(!rows[0].selectable() && !rows[0].checked);
            assert!(lib.collect(protected, None, false, false).is_err());
        }
        assert!(lib.items.is_empty());
        lib.change_root(&previous).unwrap();
        assert_eq!(lib.items[0].path, file);
        assert_eq!(fs::read(file).unwrap(), b"keep");
    });
}

#[test]
fn unknown_public_root_requires_a_new_explicit_selection() {
    fixture(|base| {
        let (mut batch, mut lib, personal, shared) = sample(base);
        let first = personal.join("private.txt");
        fs::write(&first, b"private").unwrap();
        let mut stale = batch.sources.scan(&lib);
        assert!(stale[0].selected());
        batch.sources.dirs[1] = None;
        run(&batch, &mut lib, &mut stale);
        assert!(matches!(stale[0].outcome, Outcome::Failed(_)));
        assert!(first.is_file());
        let redirected = shared.join("redirected");
        fs::create_dir(&redirected).unwrap();
        let path = redirected.join("shared.txt");
        fs::write(&path, b"shared").unwrap();
        batch.sources.dirs[0] = Some(redirected);
        for public in [None, Some(base.join("unavailable"))] {
            batch.sources.dirs[1] = public;
            let rows = batch.sources.scan(&lib);
            let row = rows.iter().find(|r| r.entry.path == path).unwrap();
            assert!(row.shared && row.selectable() && !row.selected());
        }
    });
}

#[test]
fn public_shortcuts_require_explicit_selection_even_if_queued() {
    fixture(|base| {
        let (batch, mut lib, _, shared) = sample(base);
        let src = shared.join("tool.lnk");
        fs::write(&src, b"shortcut").unwrap();
        let mut rows = batch.sources.scan(&lib);
        assert_eq!(rows.len(), 1);
        assert!(rows[0].shared && rows[0].selectable() && !rows[0].checked);
        run(&batch, &mut lib, &mut rows);
        assert!(src.is_file() && lib.items.is_empty());
        rows[0].checked = true;
        run(&batch, &mut lib, &mut rows);
        assert!(matches!(rows[0].outcome, Outcome::Moved(_)));
        assert!(!src.exists());
        assert_eq!(fs::read(&lib.items[0].path).unwrap(), b"shortcut");
    });
}

#[test]
fn same_name_moves_restore_to_each_desktop_without_overwriting() {
    fixture(|base| {
        let (batch, mut lib, personal, shared) = sample(base);
        let name = "tool.lnk";
        let private_src = personal.join(name);
        let public_src = shared.join(name);
        let existing = lib.root.join(name);
        fs::create_dir(&lib.root).unwrap();
        fs::write(&existing, b"vault original").unwrap();
        fs::write(&private_src, b"personal").unwrap();
        fs::write(&public_src, b"shared").unwrap();
        let mut rows = batch.sources.scan(&lib);
        assert_eq!(rows.len(), 2);
        for row in &mut rows {
            assert!(row.selectable());
            assert_eq!(row.checked, !row.shared);
            row.checked = true;
        }
        run(&batch, &mut lib, &mut rows);
        assert!(!private_src.exists() && !public_src.exists());
        assert_eq!(lib.items.len(), 2);
        let moved: Vec<_> = rows
            .iter()
            .map(|row| row.outcome.undo_path().unwrap().to_owned())
            .collect();
        assert_ne!(moved[0], moved[1]);
        assert_eq!(fs::read(&existing).unwrap(), b"vault original");
        fs::write(&public_src, b"new shortcut").unwrap();
        let mut reloaded = Library::load(&batch.sources.data, &lib.root);
        run(&batch, &mut reloaded, &mut rows);
        for row in &rows {
            let Outcome::Restored(dest) = &row.outcome else {
                panic!("unexpected restore outcome {:?}", row.outcome);
            };
            if row.shared {
                assert_eq!(dest.parent(), Some(shared.as_path()));
                assert_ne!(dest, &public_src);
                assert_eq!(fs::read(dest).unwrap(), b"shared");
            } else {
                assert_eq!(dest, &private_src);
                assert_eq!(fs::read(dest).unwrap(), b"personal");
            }
        }
        assert!(moved.iter().all(|p| !p.exists()));
        assert!(reloaded.items.is_empty());
        assert_eq!(fs::read(&existing).unwrap(), b"vault original");
        assert_eq!(fs::read(&public_src).unwrap(), b"new shortcut");
    });
}

#[test]
fn changed_file_fails_without_stopping_the_next_move() {
    fixture(|base| {
        let (batch, mut lib, personal, _) = sample(base);
        for name in ["a.txt", "b.txt"] {
            fs::write(personal.join(name), b"old").unwrap();
        }
        let mut rows = batch.sources.scan(&lib);
        assert_eq!(rows.len(), 2);
        let changed = rows[0].entry.path.clone();
        fs::write(&changed, b"changed size").unwrap();
        run(&batch, &mut lib, &mut rows);
        assert!(matches!(rows[0].outcome, Outcome::Failed(_)));
        assert_eq!(fs::read(changed).unwrap(), b"changed size");
        assert!(matches!(rows[1].outcome, Outcome::Moved(_)));
        assert!(!rows[1].entry.path.exists());
        assert_eq!(lib.items.len(), 1);
        assert_eq!(fs::read(&lib.items[0].path).unwrap(), b"old");
    });
}

#[test]
fn copying_a_directory_keeps_original_and_has_no_undo_move() {
    fixture(|base| {
        let (mut batch, mut lib, personal, _) = sample(base);
        batch.copy = true;
        let folder = personal.join("folder");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("item"), b"content").unwrap();
        let mut rows = batch.sources.scan(&lib);
        assert_eq!(rows.len(), 1);
        assert!(rows[0].entry.is_dir && rows[0].selected());
        run(&batch, &mut lib, &mut rows);
        let Outcome::Copied(dest) = &rows[0].outcome else {
            panic!("unexpected copy outcome {:?}", rows[0].outcome);
        };
        assert_ne!(dest, &folder);
        assert!(rows[0].outcome.undo_path().is_none());
        assert!(lib.restore(dest).is_err());
        for path in [&folder, dest] {
            assert_eq!(fs::read(path.join("item")).unwrap(), b"content");
        }
    });
}

#[test]
fn cancellation_stops_before_next_item_and_preserves_finished_work() {
    for stop in 0..=3 {
        fixture(|base| {
            let (batch, mut lib, personal, _) = sample(base);
            for name in ["a.txt", "b.txt", "c.txt"] {
                fs::write(personal.join(name), b"content").unwrap();
            }
            let jobs: Vec<_> = batch.sources.scan(&lib).into_iter().enumerate().collect();
            assert_eq!(jobs.len(), 3);
            let cancel = AtomicBool::new(stop == 0);
            let mut done = 0;
            batch.run(&mut lib, &jobs, &cancel, |i, result, _| {
                assert_eq!(i, done);
                let Outcome::Moved(dest) = result else {
                    panic!("expected move")
                };
                assert_eq!(fs::read(dest).unwrap(), b"content");
                done += 1;
                cancel.store(done == stop, Ordering::Release);
            });
            assert_eq!((done, lib.items.len()), (stop, stop));
            for (i, row) in jobs {
                assert_eq!(row.entry.path.is_file(), i >= stop);
            }
        });
    }
}

#[test]
fn hidden_protected_and_skipped_rows_cannot_be_forced_into_a_batch() {
    fixture(|base| {
        let (mut batch, mut lib, personal, shared) = sample(base);
        batch.sources.skip = true;
        batch.sources.exe = Some(personal.join("app.exe"));
        lib.root = personal.join("vault");
        fs::create_dir(&lib.root).unwrap();
        for path in [
            personal.join(".hidden"),
            personal.join("app.exe"),
            shared.join("tool.lnk"),
        ] {
            fs::write(path, b"protected").unwrap();
        }
        let mut rows = batch.sources.scan(&lib);
        assert_eq!(rows.len(), 4);
        for row in &mut rows {
            assert!(!row.selectable() && !row.checked);
            row.checked = true;
            assert!(!row.selected());
        }
        run(&batch, &mut lib, &mut rows);
        assert!(lib.items.is_empty());
        assert!(rows.iter().all(|r| r.entry.path.exists()));
        assert!(lib.root.read_dir().unwrap().next().is_none());
    });
}

#[test]
fn identical_desktops_are_listed_once_as_public() {
    fixture(|base| {
        let (mut batch, lib, personal, _) = sample(base);
        batch.sources.dirs[1] = Some(personal.clone());
        let src = personal.join("document.txt");
        fs::write(&src, b"shared").unwrap();
        let rows = batch.sources.scan(&lib);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].entry.path, src);
        assert!(rows[0].shared && rows[0].selectable() && !rows[0].checked);
    });
}

#[test]
fn personal_folder_containing_public_desktop_cannot_be_selected() {
    fixture(|base| {
        let (mut batch, lib, personal, _) = sample(base);
        let parent = personal.join("folder");
        let shared = parent.join("shared");
        fs::create_dir_all(&shared).unwrap();
        let src = shared.join("shared.lnk");
        fs::write(&src, b"shortcut").unwrap();
        batch.sources.dirs[1] = Some(shared);
        let rows = batch.sources.scan(&lib);
        assert_eq!(rows.len(), 2);
        let folder = rows.iter().find(|r| r.entry.path == parent).unwrap();
        assert!(!folder.shared && !folder.selectable() && !folder.checked);
        let shortcut = rows.iter().find(|r| r.entry.path == src).unwrap();
        assert!(shortcut.shared && shortcut.selectable() && !shortcut.checked);
    });
}

#[cfg(windows)]
#[test]
fn locked_file_can_be_retried_without_duplicate_copies() {
    use std::os::windows::fs::OpenOptionsExt;
    fixture(|base| {
        let (batch, mut lib, _, shared) = sample(base);
        let file = shared.join("locked.lnk");
        fs::write(&file, b"test").unwrap();
        let mut rows = batch.sources.scan(&lib);
        rows[0].checked = true;
        let lock = fs::File::options()
            .read(true)
            .share_mode(1)
            .open(&file)
            .unwrap();
        run(&batch, &mut lib, &mut rows);
        assert!(matches!(rows[0].outcome, Outcome::Failed(_)));
        assert!(lib.items.is_empty() && file.exists());
        drop(lock);
        run(&batch, &mut lib, &mut rows);
        assert_eq!(lib.items.len(), 1);
        assert!(matches!(rows[0].outcome, Outcome::Moved(_)));
        run(&batch, &mut lib, &mut rows);
        assert_eq!(fs::read(&file).unwrap(), b"test");
    })
}

#[cfg(windows)]
#[test]
#[ignore = "requires a writable temporary directory on a second volume"]
fn cross_volume_move_and_restore() {
    use std::io::Write;
    let external = fs::canonicalize(
        std::env::var_os("TUCK_IN_TEST_VOLUME").expect("specify a second volume temp path"),
    )
    .unwrap();
    fixture(|base| {
        let (mut batch, mut lib, _, _) = sample(base);
        assert_ne!(external.components().next(), base.components().next());
        let path = external.join(format!(
            "tuck-in-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&path).unwrap();
        batch.sources.dirs[1] = Some(path.clone());
        let src = path.join("sample.lnk");
        let bytes = b"tuck-in cross-volume test";
        fs::File::create_new(&src)
            .unwrap()
            .write_all(bytes)
            .unwrap();
        let mut rows = batch.sources.scan(&lib);
        assert_eq!(rows.len(), 1);
        assert!(!rows[0].checked && rows[0].shared);
        rows[0].checked = true;
        run(&batch, &mut lib, &mut rows);
        assert!(
            matches!(rows[0].outcome, Outcome::Moved(_)),
            "{:?}",
            rows[0].outcome
        );
        assert_eq!(fs::read(&lib.items[0].path).unwrap(), bytes);
        assert!(!src.exists());
        let mut lib = Library::load(&batch.sources.data, &lib.root);
        run(&batch, &mut lib, &mut rows);
        assert!(
            matches!(rows[0].outcome, Outcome::Restored(_)),
            "{:?}",
            rows[0].outcome
        );
        assert_eq!(fs::read(&src).unwrap(), bytes);
        assert!(lib.items.is_empty());
        assert_eq!(
            fs::canonicalize(&path).unwrap().parent(),
            Some(external.as_path())
        );
        fs::remove_file(&src).unwrap();
        fs::remove_dir(&path).unwrap();
    })
}

#[test]
fn exhaustive_two_row_job_and_selection_model() {
    // Enumerate 64² row pairs in both preview and report mode, including
    // inconsistent inputs such as a checked but protected item.
    fixture(|base| {
        let (batch, _, _, _) = sample(base);
        let mut sheet = Sheet::idle(batch.sources, false);
        let row = |state: usize| Row {
            shared: state & 1 != 0,
            checked: state & 2 != 0,
            entry: DesktopEntry {
                path: "file".into(),
                is_dir: false,
                reason: (state & 4 != 0).then(String::new),
                copy_only: false,
            },
            stamp: None,
            outcome: match state / 8 {
                0 => Outcome::Pending,
                1 => Outcome::Failed(String::new()),
                2 => Outcome::Moved("m".into()),
                3 => Outcome::RestoreFailed("m".into(), String::new()),
                4 => Outcome::Copied("c".into()),
                5 => Outcome::Review(String::new()),
                6 => Outcome::Restored("r".into()),
                7 => Outcome::Tagged("t".into()),
                _ => unreachable!(),
            },
        };
        for a in 0..64 {
            for b in 0..64 {
                let states = [a, b];
                for report in [false, true] {
                    sheet.report = report;
                    sheet.rows = states.map(row).to_vec();
                    let indices = |task| {
                        sheet
                            .jobs(task)
                            .into_iter()
                            .map(|(i, _)| i)
                            .collect::<Vec<_>>()
                    };
                    let eligible = |f: &dyn Fn(usize) -> bool| {
                        (0..2).filter(|&i| f(states[i])).collect::<Vec<_>>()
                    };
                    let selected = |s: usize| s & 6 == 2;
                    assert!(indices(Task::Scan).is_empty());
                    let collect = indices(Task::Collect);
                    assert_eq!(
                        collect,
                        eligible(&|s| selected(s) && s / 8 == usize::from(report))
                    );
                    let restore = indices(Task::Restore);
                    assert_eq!(restore, eligible(&|s| matches!(s / 8, 2 | 3)));
                    let stats = sheet.stats();
                    assert_eq!(stats.selected, eligible(&selected).len());
                    assert_eq!(stats.shared, eligible(&|s| s & 7 == 3).len());
                    assert_eq!(stats.undo, restore.len());
                    if report {
                        assert_eq!(stats.retry, collect.len());
                    }
                    assert_eq!(
                        stats.moved
                            + stats.copied
                            + stats.restored
                            + stats.failed
                            + stats.kept
                            + stats.review
                            + stats.tagged,
                        2
                    );
                    if report {
                        continue;
                    }
                    for group in [false, true] {
                        let g = usize::from(group);
                        let turn_on = states.iter().any(|s| *s & 7 == g);
                        sheet.rows = states.map(row).to_vec();
                        sheet.toggle_group(group);
                        for (s, r) in states.into_iter().zip(&sheet.rows) {
                            let expected = if s & 1 == g {
                                turn_on && s & 4 == 0
                            } else {
                                selected(s)
                            };
                            assert_eq!(r.selected(), expected, "pair {a},{b}, group {group}");
                        }
                    }
                }
            }
        }
    });
}

#[test]
fn nested_personal_desktop_never_bypasses_shared_consent() {
    fixture(|base| {
        let (mut batch, lib, _, shared) = sample(base);
        let mut nested = shared;
        for depth in 1..=6 {
            nested.push(format!("folder-{depth}"));
            fs::create_dir(&nested).unwrap();
            let path = nested.join("example.txt");
            fs::write(&path, b"example").unwrap();
            batch.sources.dirs[0] = Some(nested.clone());
            let rows = batch.sources.scan(&lib);
            assert!(rows.iter().all(|r| r.shared && !r.checked));
            assert!(rows.iter().any(|r| r.entry.path == path && r.selectable()));
        }
    });
}

#[test]
fn reference_collect_and_replaced_vault_items() {
    // Four independent decisions: scope, copy/move, tag folders and pre-existing reference.
    for flags in 0..16 {
        fixture(|base| {
            let (mut batch, mut lib, personal, shared) = sample(base);
            let src = if flags & 1 == 0 { personal } else { shared }.join("example.txt");
            batch.copy = flags & 2 != 0;
            batch.subfolders = flags & 4 != 0;
            fs::write(&src, b"original").unwrap();
            if flags & 8 != 0 {
                lib.tag_reference(&src, &lib.tags[0].name.clone()).unwrap();
            }
            let mut rows = batch.sources.scan(&lib);
            assert_eq!(rows[0].checked, flags & 1 == 0);
            rows[0].checked = true;
            run(&batch, &mut lib, &mut rows);
            let dest = match &rows[0].outcome {
                Outcome::Copied(p) if batch.copy => p.clone(),
                Outcome::Moved(p) if !batch.copy => p.clone(),
                result => panic!("flags {flags}: {result:?}"),
            };
            assert_ne!(dest, src);
            assert!(dest.starts_with(&lib.root));
            assert_eq!(fs::read(&dest).unwrap(), b"original");
            assert_eq!(src.exists(), batch.copy);
            if batch.copy {
                assert_eq!(fs::read(&src).unwrap(), b"original");
            } else {
                fs::write(&dest, b"entirely different contents").unwrap();
                for _ in 0..2 {
                    run(&batch, &mut lib, &mut rows);
                    assert!(matches!(rows[0].outcome, Outcome::RestoreFailed(..)));
                    assert!(!src.exists());
                    assert_eq!(fs::read(&dest).unwrap(), b"entirely different contents");
                }
            }
        });
    }
}
