use super::*;

const GOLD: Color32 = Color32::from_rgb(247, 193, 110);
const GREEN: Color32 = Color32::from_rgb(115, 218, 155);

fn segments(ui: &mut Ui, r: Rect, id: &str, labels: &[&str], choice: &mut usize) {
    panel(ui.painter(), r, 9, gray(19), 22);
    let width = (r.width() - 6.) / labels.len() as f32;
    for (i, label) in labels.iter().enumerate() {
        let tab = rect(
            r.left() + 3. + width * i as f32,
            r.top() + 3.,
            width,
            r.height() - 6.,
        );
        let resp = hit(ui, tab, (id, i));
        if button_activated(&resp) {
            *choice = i
        }
        let active = i == *choice;
        if active || resp.hovered() {
            panel(
                ui.painter(),
                tab,
                6,
                gray(if button_pressed(&resp) {
                    75
                } else if active {
                    58
                } else {
                    37
                }),
                if active { 21 } else { 4 },
            );
        }
        center_text(
            ui.painter(),
            tab.center(),
            label,
            12.,
            active,
            if active { 248 } else { 179 },
        );
    }
}
fn source_name(shared: bool) -> &'static str {
    if shared {
        "公共桌面"
    } else {
        "个人桌面"
    }
}

impl Sheet {
    fn scope_button(&mut self, ui: &mut Ui, r: Rect, shared: bool) {
        let (on, available, total) = self.group(shared);
        let resp = hit(ui, r, ("org-source", shared));
        let p = ui.painter();
        let active = on > 0;
        let hover = resp.hovered() && available > 0;
        let bg = if available > 0 && button_pressed(&resp) {
            gray(57)
        } else if active {
            if hover {
                Color32::from_rgb(39, 55, 76)
            } else {
                Color32::from_rgb(32, 43, 58)
            }
        } else if hover {
            gray(43)
        } else {
            gray(34)
        };
        panel(p, r, 11, bg, if active { 52 } else { 24 });
        let center = r.left_center() + vec2(21., 0.);
        check(p, center, active, on > 0 && on < available);
        let label = if total == 0 {
            "没有项目".to_string()
        } else if available == 0 {
            format!("保留 {total} 项")
        } else if total > available {
            format!("已选 {on} 项 · 保护 {} 项", total - available)
        } else if on == 0 {
            format!("{total} 项 · 未选择")
        } else {
            format!("已选 {on} / {total} 项")
        };
        clip_text(
            p,
            rect(r.left() + 40., r.top() + 7., r.width() - 46., 21.),
            source_name(shared),
            13.5,
            true,
            gray(242),
        );
        clip_text(
            p,
            rect(r.left() + 40., r.top() + 29., r.width() - 46., 20.),
            &label,
            11.5,
            false,
            gray(180),
        );
        if available != 0 && button_activated(&resp) {
            self.toggle_group(shared);
        }
        if let Some(path) = &self.sources.dirs[shared as usize] {
            resp.on_hover_text(path.display().to_string());
        }
    }

    fn draw_rows(&mut self, ui: &mut Ui, view: Rect, app: &App, results: bool) {
        let mut indices: Vec<usize> = self
            .rows
            .iter()
            .enumerate()
            .filter(|(_, r)| match self.filter {
                1 => matches!(r.outcome, Outcome::Pending),
                2 => r.outcome.error().is_some(),
                _ => true,
            })
            .map(|(i, _)| i)
            .collect();
        if results {
            indices.sort_by_key(|&i| self.rows[i].outcome.error().is_none())
        }
        if indices.is_empty() {
            let msg = if self.busy() {
                "正在读取桌面…"
            } else if self.filter == 2 {
                "没有需要处理的问题"
            } else if self.filter == 1 {
                "没有跳过的项目"
            } else {
                "两个桌面都没有可列出的项目"
            };
            center_text(ui.painter(), view.center(), msg, 13., false, 167);
            return;
        }
        let mut child = ui.new_child(
            UiBuilder::new()
                .id_salt(("org-list", results, self.filter))
                .max_rect(view),
        );
        child.set_clip_rect(view.intersect(ui.clip_rect()));
        child.spacing_mut().item_spacing.y = 0.;
        let busy = self.busy();
        ScrollArea::vertical()
            .max_height(view.height())
            .auto_shrink([false, false])
            .show_rows(&mut child, 50., indices.len(), |ui, range| {
                for i in range {
                    let idx = indices[i];
                    let row = &mut self.rows[idx];
                    let active = !results && !busy && row.selectable();
                    let (r, resp) = ui.allocate_exact_size(
                        vec2(ui.available_width(), 50.),
                        if active {
                            Sense::click()
                        } else {
                            Sense::hover()
                        },
                    );
                    let p = ui.painter();
                    if active && button_activated(&resp) {
                        row.checked = !row.checked;
                    }
                    if resp.hovered() {
                        p.rect_filled(
                            r.shrink2(vec2(0., 2.)),
                            8,
                            white(if active && button_pressed(&resp) {
                                31
                            } else {
                                13
                            }),
                        );
                    }
                    let path = &row.entry.path;
                    let reason = row.entry.reason.as_deref();
                    let c = r.left_center() + vec2(14., 0.);
                    let status = &row.outcome;
                    let err = status.error();
                    if !results && reason.is_none() {
                        check(p, c, row.checked, false);
                    } else {
                        let color = if err.is_some() {
                            GOLD
                        } else if matches!(status, Outcome::Pending) {
                            gray(115)
                        } else {
                            GREEN
                        };
                        p.circle_filled(c, 4., color);
                    }
                    let name = leaf(path);
                    let right_w = if r.width() < 450. { 76. } else { 125. };
                    let name_r = rect(r.left() + 33., r.top() + 5., r.width() - right_w - 36., 21.);
                    let ink = if reason.is_some() { 174 } else { 239 };
                    clip_text(p, name_r, &name, 13., false, gray(ink));
                    let category = || {
                        if row.entry.is_dir {
                            "文件夹".into()
                        } else {
                            path.extension().and_then(|s| s.to_str()).map_or_else(
                                || "文件".into(),
                                |s| match s.to_lowercase().as_str() {
                                    "lnk" | "url" | "appref-ms" => "快捷方式".to_string(),
                                    _ => s.to_uppercase(),
                                },
                            )
                        }
                    };
                    let short_path = |to: &Path| {
                        to.strip_prefix(&app.library.root)
                            .unwrap_or(to)
                            .display()
                            .to_string()
                    };
                    let (label, desc, color) = match status {
                        Outcome::Failed(e) => ("未收纳".into(), e.clone(), GOLD),
                        Outcome::Review(e) => ("请核对".into(), e.clone(), GOLD),
                        Outcome::RestoreFailed(_, e) => ("还原失败".into(), e.clone(), GOLD),
                        Outcome::Moved(to) => ("已移动".into(), short_path(to), GREEN),
                        Outcome::Tagged(to) => ("已更新标签".into(), short_path(to), GREEN),
                        Outcome::Copied(to) => (
                            "已复制".into(),
                            format!("原件保留 · {}", short_path(to)),
                            GREEN,
                        ),
                        Outcome::Restored(to) => ("已还原".into(), to.display().to_string(), GREEN),
                        Outcome::Pending if reason.is_some() => {
                            ("已保护".into(), reason.unwrap().into(), gray(167))
                        }
                        Outcome::Pending if !row.checked => {
                            ("保留".into(), "未选择".into(), gray(155))
                        }
                        Outcome::Pending if self.report => {
                            ("未处理".into(), "任务已停止".into(), gray(175))
                        }
                        _ => {
                            let name = self
                                .tag
                                .and_then(|i| app.library.tags.get(i))
                                .map(|t| t.name.clone())
                                .unwrap_or_else(|| app.library.classify(path, row.entry.is_dir));
                            (
                                if name.is_empty() {
                                    t("untagged")
                                } else {
                                    tr(&name)
                                },
                                category(),
                                gray(197),
                            )
                        }
                    };
                    let detail = format!("{}  ·  {}", source_name(row.shared), desc);
                    let tooltip = match status {
                        Outcome::Moved(dest)
                        | Outcome::Copied(dest)
                        | Outcome::Tagged(dest)
                        | Outcome::Restored(dest) => {
                            format!("{}\n{}  ·  {}", path.display(), label, dest.display())
                        }
                        _ => format!("{}\n{} · {}", path.display(), label, detail),
                    };
                    let detail_r = rect(r.left() + 33., r.top() + 25., r.width() - 45., 19.);
                    clip_text(
                        p,
                        detail_r,
                        &detail,
                        11.5,
                        false,
                        if err.is_some() { GOLD } else { gray(154) },
                    );
                    p.with_clip_rect(r.intersect(p.clip_rect()).with_min_x(r.right() - right_w))
                        .text(
                            r.right_top() + vec2(-11., 16.),
                            Align2::RIGHT_CENTER,
                            &label,
                            font(11.5, false),
                            color,
                        );
                    p.hline(
                        r.left() + 32.0..=r.right() - 8.,
                        r.bottom() - 0.5,
                        (1., white(13)),
                    );
                    let resp = if active {
                        resp.on_hover_cursor(CursorIcon::PointingHand)
                    } else {
                        resp
                    };
                    resp.on_hover_text(tooltip);
                }
            });
    }

    pub(super) fn show(&mut self, ui: &mut Ui, screen: Rect, app: &mut App) -> bool {
        let card = at(
            screen.center(),
            (screen.width() - 24.).clamp(324., 640.),
            (screen.height() - 24.).clamp(350., 584.),
        );
        let p = ui.painter().clone();
        let dim = ui.interact(screen, Id::new("organize-backdrop"), Sense::click());
        p.rect_filled(screen, 0, Color32::from_black_alpha(111));
        shadow(&p, card, 16, 64);
        panel(&p, card, 16, gray(26), 39);
        let busy = self.busy();
        let running = self.worker.as_ref().is_some_and(|w| w.task != Task::Scan);
        let results = self.report || running;
        let x = card.left() + 20.;
        let y = card.top();
        let width = card.width() - 40.;
        let right = x + width;
        let foot = card.bottom() - 58.;
        let title = match self.worker.as_ref().map(|w| w.task) {
            Some(Task::Scan) => "正在读取桌面",
            Some(Task::Collect) => "正在整理桌面",
            Some(Task::Restore) => "正在还原",
            None if self.stopped => "整理已停止",
            None if self.report => "整理结果",
            None => "整理桌面",
        };
        app.icons
            .paint(&p, "desktop", pos2(x + 9., y + 27.), 17., 239);
        left_text(&p, pos2(x + 27., y + 27.), title, 15., true, 248);
        if width > 350. {
            left_text(&p, pos2(x + 142., y + 27.), VERSION, 11., false, 180);
        }
        let close = rect(right - 24., y + 13., 28., 28.);
        if !busy {
            let resp = hit(ui, close, "org-close");
            if resp.hovered() {
                p.rect_filled(close, 8, white(if button_pressed(&resp) { 38 } else { 18 }));
            }
            for d in [-4., 4.] {
                let a = vec2(4., d);
                p.line_segment([close.center() - a, close.center() + a], (1.3, gray(192)));
            }
            if button_activated(&resp)
                || (!self.report
                    && button_activated(&dim)
                    && dim
                        .interact_pointer_pos()
                        .is_some_and(|v| !card.contains(v)))
            {
                return true;
            }
        }
        for h in [y + 53.5, foot + 0.5] {
            p.hline(card.left() + 1.0..=card.right() - 1., h, (1., white(21)));
        }
        if !busy
            && !self.arm_undo
            && button(
                ui,
                rect(right - 122., y + 13., 82., 28.),
                "org-refresh",
                "重新扫描",
                false,
            )
        {
            self.preview_unchecked = true;
            self.start(Task::Scan, &app.library, app.prefs.subfolders);
            return false;
        }
        let group_w = (width - 10.) / 2.;
        let mut s = self.stats();
        if results {
            if let Some(w) = self.worker.as_ref() {
                let done = w.done;
                let total = w.total;
                let label = if w.cancel.load(Ordering::Acquire) {
                    "正在完成当前项目…".into()
                } else {
                    format!("已处理 {done} / {total} 项")
                };
                left_text(&p, pos2(x, y + 85.), label, 13., false, 227);
                let track = rect(x, y + 107., width, 6.);
                p.rect_filled(track, 3, gray(54));
                let fraction = done as f32 / total.max(1) as f32;
                p.rect_filled(rect(x, y + 107., width * fraction, 6.), 3, BLUE);
            } else {
                let kept = s.kept;
                let count = s.moved + s.copied + s.tagged + s.restored;
                let action = if s.tagged > 0 || s.restored > 0 && s.moved > 0 {
                    "已处理"
                } else if s.restored > 0 {
                    "已还原"
                } else if self.copy {
                    "已复制"
                } else {
                    "已移动"
                };
                let col = (width - 16.) / 3.;
                for (i, (n, label, color)) in [
                    (count, action, GREEN),
                    (kept, "已跳过", gray(226)),
                    (
                        s.failed + s.review,
                        "需处理",
                        if s.failed + s.review > 0 {
                            GOLD
                        } else {
                            gray(213)
                        },
                    ),
                ]
                .into_iter()
                .enumerate()
                {
                    let r = rect(x + (col + 8.) * i as f32, y + 68., col, 59.);
                    panel(&p, r, 11, gray(34), 22);
                    p.text(
                        r.left_top() + vec2(13., 6.),
                        Align2::LEFT_TOP,
                        n,
                        font(19., true),
                        color,
                    );
                    left_text(
                        &p,
                        r.left_bottom() + vec2(13., -15.),
                        label,
                        11.5,
                        false,
                        181,
                    );
                }
            }
        } else if !busy {
            self.scope_button(ui, rect(x, y + 68., group_w, 59.), false);
            self.scope_button(ui, rect(x + group_w + 10., y + 68., group_w, 59.), true);
            s = self.stats();
        }
        let (hint, warning) = if let Some(error) = &self.fatal {
            (error.clone(), true)
        } else if self.arm_undo {
            (
                format!("将 {} 项还原到各自桌面，同名项目自动改名。", s.undo),
                true,
            )
        } else if running {
            (
                "停止后保留已处理的项目，当前项目完成后显示结果。".to_string(),
                false,
            )
        } else if self.report && s.failed + s.review > 0 {
            (
                "请查看下方原因。悬停可查看完整路径和错误信息。".into(),
                true,
            )
        } else if self.report && s.restored > 0 {
            ("已还原的项目可在原桌面找到。".into(), false)
        } else if self.copy {
            ("复制会保留桌面原件，并在收纳箱新建副本。".into(), false)
        } else if self.report {
            ("已移动的项目可在收纳箱中右键还原。".into(), false)
        } else if s.shared > 0 {
            (
                format!(
                    "将移走 {} 个公共项目，影响所有账户。移动或还原可能需要管理员权限。",
                    s.shared
                ),
                true,
            )
        } else {
            ("公共桌面由所有账户共享，只有勾选后才会整理。".into(), false)
        };
        let info = rect(x, y + 130., width, 30.);
        clip_text(
            &p,
            info,
            &hint,
            12.,
            false,
            if warning { GOLD } else { gray(177) },
        );
        ui.interact(info, Id::new("org-hint"), Sense::hover())
            .on_hover_text(hint);
        if results {
            segments(
                ui,
                rect(x, y + 166., width.min(326.), 32.),
                "org-filter",
                &["全部", "已跳过", "需处理"],
                &mut self.filter,
            );
            if !busy
                && width > 458.
                && button(
                    ui,
                    rect(right - 113., y + 167., 113., 30.),
                    "org-reveal",
                    "打开收纳目录",
                    false,
                )
            {
                app.open_root();
                return true;
            }
        } else if !busy {
            let mut action = self.copy as usize;
            segments(
                ui,
                rect(x, y + 166., 130., 32.),
                "org-mode",
                &["移动", "复制"],
                &mut action,
            );
            if self.copy != (action == 1) {
                self.set_copy_mode(action == 1);
            }
            let popup = rect(
                right - (width - 143.).min(195.),
                y + 167.,
                (width - 143.).min(195.),
                30.,
            );
            let selection = self
                .tag
                .and_then(|i| app.library.tags.get(i))
                .map(|t| format!("标签  ·  {}", tr(&t.name)))
                .unwrap_or_else(|| "按文件类型自动分类".to_string());
            let resp = hit(ui, popup, "org-category");
            panel(&p, popup, 8, gray(if resp.hovered() { 48 } else { 36 }), 29);
            clip_text(
                &p,
                popup.shrink2(vec2(12., 0.)).with_max_x(right - 26.),
                &selection,
                12.,
                false,
                gray(228),
            );
            let v = popup.right_center() - vec2(14., 0.);
            p.add(Shape::line(
                vec![v - vec2(4., 2.), v + vec2(0., 2.), v + vec2(4., -2.)],
                (1.4, gray(185)),
            ));
            let id = resp.id.with("menu");
            if button_activated(&resp) {
                ui.memory_mut(|m| m.toggle_popup(id));
            }
            crate::scene::popup_below_widget(
                ui,
                id,
                &resp,
                crate::scene::PopupCloseBehavior::CloseOnClick,
                |ui| {
                    ui.set_min_width(popup.width() - 16.);
                    ui.selectable_value(&mut self.tag, None, "按文件类型自动分类");
                    for (i, tag) in app.library.tags.iter().enumerate() {
                        ui.selectable_value(&mut self.tag, Some(i), tr(&tag.name));
                    }
                },
            );
        }
        let dest = format!("收纳到  {}", app.library.root.display());
        let dest_r = rect(x, y + 201., width, 31.);
        clip_text(&p, dest_r, &dest, 11.5, false, gray(165));
        ui.interact(dest_r, Id::new("org-dest"), Sense::hover())
            .on_hover_text(dest);
        let view = rect(x, y + 236., width, (foot - y - 244.).max(24.));
        self.draw_rows(ui, view, app, results);
        let s = self.stats();
        let by = foot + 13.;
        let secondary = |ui: &mut Ui, left, w, id: &str, label: &str| {
            button(ui, rect(left, by, w, 32.), id, label, false)
        };
        let confirm = rect(right - 110., by, 110., 32.);
        let cancel = |ui: &mut Ui, id: &str| secondary(ui, right - 185., 65., id, "取消");
        if busy {
            ui.ctx().request_repaint_after(Duration::from_millis(16));
            if running && secondary(ui, right - 86., 86., "org-stop", "停止") {
                self.escape();
            }
        } else if self.report && self.arm_undo {
            if cancel(ui, "org-back") {
                self.arm_undo = false
            }
            if primary(ui, confirm, "org-undo-confirm", "确认还原", true) {
                self.start(Task::Restore, &app.library, app.prefs.subfolders);
            }
        } else if self.report {
            let retry_x = if s.undo > 0 {
                let label = format!("还原 {} 项", s.undo);
                self.arm_undo = secondary(ui, x, 110., "org-undo", &label);
                x + 118.
            } else {
                x
            };
            if s.retry > 0
                && retry_x + 104. < right - 76.
                && secondary(ui, retry_x, 104., "org-retry", "重试失败项")
            {
                self.start(Task::Collect, &app.library, app.prefs.subfolders);
            }
            return primary(
                ui,
                rect(right - 72., by, 72., 32.),
                "org-done",
                "完成",
                true,
            );
        } else {
            let verb = if self.copy { "复制" } else { "移动" };
            let label = format!("{verb} {} 项", s.selected);
            if width >= 410. {
                let summary = format!("共 {} 项，已选 {} 项", self.rows.len(), s.selected);
                left_text(&p, pos2(x, by + 16.), summary, 12., false, 180);
            }
            if cancel(ui, "org-cancel") {
                return true;
            }
            let ready = s.selected > 0 && self.fatal.is_none();
            if primary(ui, confirm, "org-confirm", &label, ready) {
                self.start(Task::Collect, &app.library, app.prefs.subfolders);
            }
        }
        false
    }
}
