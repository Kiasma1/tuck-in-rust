//! The Windows shell can move part of a selection even when the operation
//! reports cancellation. Journal the originals before handing control over.
use super::*;

impl Library {
    pub(crate) fn begin_shell(
        &mut self,
        paths: &[PathBuf],
        originals: &[FileIdentity],
    ) -> Result<(), String> {
        if paths.is_empty()
            || paths.len() != originals.len()
            || self.pending.is_some()
            || !self.shell_pending.is_empty()
        {
            return Err("请先核对上次文件操作".into());
        }
        let selected: std::collections::HashSet<_> = paths.iter().map(|p| path_key(p)).collect();
        let tracked = self
            .items
            .iter()
            .chain(self.vaults.values().flat_map(|v| &v.items))
            .map(|item| &item.path)
            .chain(self.file_colors.keys())
            .any(|p| {
                path_key(p)
                    .ancestors()
                    .any(|parent| selected.contains(parent))
            });
        if tracked {
            self.edit(|lib| {
                lib.shell_pending = paths
                    .iter()
                    .cloned()
                    .zip(originals.iter().map(|f| f.id))
                    .collect();
            })?;
        }
        Ok(())
    }

    // An unreachable drive is not evidence that a file was moved.
    fn missing_shell_source(path: &Path) -> bool {
        absent(path) && path.parent().is_some_and(|dir| dir.is_dir())
    }

    fn resolve_shell(&mut self, accept_uncertain: bool) -> Result<usize, String> {
        let mut missing = Vec::new();
        let mut uncertain = Vec::new();
        for (path, original) in &self.shell_pending {
            if Self::missing_shell_source(path) {
                missing.push(path.clone());
            } else if FileIdentity::read(path).is_none_or(|file| file.id != *original) {
                uncertain.push(path.display().to_string());
            }
        }
        if !accept_uncertain && !uncertain.is_empty() {
            return Err(format!(
                "以下位置的文件已更换或无法访问，请核对文件和旧记录。\n{}",
                uncertain.join("\n")
            ));
        }
        self.forget_gone(&missing.iter().collect::<Vec<_>>())
    }

    pub(crate) fn finish_shell(
        &mut self,
        paths: &[PathBuf],
        started: bool,
    ) -> Result<usize, String> {
        if self.shell_pending.is_empty() {
            return Ok(if started {
                paths
                    .iter()
                    .filter(|p| Self::missing_shell_source(p))
                    .count()
            } else {
                0
            });
        }
        let result = if started {
            self.resolve_shell(false)
        } else {
            self.forget_gone(&[])
        };
        if let Err(err) = &result {
            self.error = Some(format!("请重启核对外部操作，已暂停修改收纳记录。{err}"));
        }
        result
    }

    pub(super) fn recover_shell(&mut self) {
        if self.shell_pending.is_empty() || self.error.is_some() {
            return;
        }
        if let Err(e) = self.resolve_shell(false) {
            self.error = Some(e);
        }
    }

    pub(super) fn review_shell(
        &mut self,
        confirm: impl FnOnce(String) -> bool,
    ) -> Result<bool, String> {
        let message = self.error.as_deref().unwrap_or("上次外部操作未完成");
        if !confirm(format!("{message}\n\n确定后只移除确认已移走的记录，无法判断的记录保留，不会移动或删除磁盘文件。取消则退出，下次启动再核对。")) {
            return Ok(false);
        }
        self.error = None;
        self.resolve_shell(true)?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::tests::fixture;

    #[test]
    fn inactive_only_reference_survives_cancel_but_not_confirmed_removal() {
        fixture(|dir| {
            let cfg = dir.join("cfg");
            let a = dir.join("a");
            let b = dir.join("b");
            let path = dir.join("file.txt");
            fs::create_dir(&a).unwrap();
            fs::write(&path, "original").unwrap();
            let mut lib = Library::load(&cfg, &a);
            lib.tag_reference(&path, "重要工作").unwrap();
            lib.change_root(&b).unwrap();
            let original = [FileIdentity::read(&path).unwrap()];
            let paths = std::slice::from_ref(&path);
            lib.begin_shell(paths, &original).unwrap();
            lib.finish_shell(paths, false).unwrap();
            assert_eq!(lib.vaults[&a].items.len(), 1);
            lib.begin_shell(paths, &original).unwrap();
            fs::rename(&path, dir.join("elsewhere.txt")).unwrap();
            let mut recovered = Library::load(&cfg, &b);
            assert!(recovered.shell_pending.is_empty());
            fs::write(&path, "replacement").unwrap();
            recovered.change_root(&a).unwrap();
            assert!(!recovered.has_record(&path));
        });
    }

    fn setup(base: &Path) -> (Library, PathBuf) {
        let mut lib = Library::load(&base.join("cfg"), &base.join("vault"));
        let source = base.join("input.pdf");
        fs::write(&source, b"original").unwrap();
        let stored = lib.collect(&source, None, false, false).unwrap();
        lib.set_file_colors(std::slice::from_ref(&stored), Some(FileColor::Red))
            .unwrap();
        (lib, stored)
    }

    fn begin(lib: &mut Library, p: &PathBuf) {
        lib.begin_shell(std::slice::from_ref(p), &[FileIdentity::read(p).unwrap()])
            .unwrap();
    }

    #[test]
    fn shell_restart_reconciles_only_confirmed_moves_in_mixed_selection() {
        fixture(|base| {
            let (mut lib, stored) = setup(base);
            let other = base.join("other.txt");
            fs::write(&other, "keep").unwrap();
            lib.tag_reference(&other, "重要工作").unwrap();
            let paths = [stored.clone(), other.clone()];
            lib.begin_shell(
                &paths,
                &paths.each_ref().map(|p| FileIdentity::read(p).unwrap()),
            )
            .unwrap();
            fs::rename(&stored, base.join("outside.pdf")).unwrap();
            for _ in 0..2 {
                let next = Library::load(&base.join("cfg"), &lib.root);
                assert!(!next.has_record(&stored) && !next.has_origin(&stored));
                assert_eq!(next.file_color(&stored), None);
                assert!(next.has_record(&other) && next.shell_pending.is_empty());
            }
        });
    }

    #[test]
    fn shell_cancel_copy_and_replacement_do_not_discard_original_records() {
        fixture(|base| {
            let (mut lib, p) = setup(base);
            for started in [false, true] {
                begin(&mut lib, &p);
                assert_eq!(
                    lib.finish_shell(std::slice::from_ref(&p), started).unwrap(),
                    0
                );
                assert!(lib.has_origin(&p) && lib.shell_pending.is_empty());
            }
            begin(&mut lib, &p);
            fs::rename(&p, base.join("other.pdf")).unwrap();
            fs::write(&p, "replaced").unwrap();
            let mut next = Library::load(&base.join("cfg"), &lib.root);
            assert!(!next.review_interrupted(|_| false).unwrap());
            assert!(next.review_interrupted(|_| true).unwrap());
            assert!(next.has_record(&p) && next.shell_pending.is_empty());
            assert!(next.restore(&p).is_err());
            assert_eq!(fs::read(&p).unwrap(), b"replaced");
        });
    }

    #[test]
    fn shell_failed_final_commit_keeps_durable_recovery_and_blocks_later_writes() {
        use std::os::windows::fs::OpenOptionsExt;
        fixture(|base| {
            let (mut lib, p) = setup(base);
            let lock = || {
                File::options()
                    .read(true)
                    .share_mode(1)
                    .open(base.join("cfg/library.json"))
                    .unwrap()
            };
            let before = lock();
            assert!(lib
                .begin_shell(std::slice::from_ref(&p), &[FileIdentity::read(&p).unwrap()])
                .is_err());
            assert!(lib.shell_pending.is_empty());
            drop(before);
            begin(&mut lib, &p);
            let after = lock();
            fs::rename(&p, base.join("moved.pdf")).unwrap();
            assert!(lib.finish_shell(std::slice::from_ref(&p), true).is_err());
            drop(after);
            assert!(lib.save().is_err());
            let next = Library::load(&base.join("cfg"), &lib.root);
            assert!(!next.has_record(&p) && next.shell_pending.is_empty());
        });
    }
}
