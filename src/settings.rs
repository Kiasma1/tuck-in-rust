//! The modal edits in-memory preferences. The owner handles all filesystem and system actions.
use crate::scene::{
    pos2, vec2, Align2, Color32, Frame, Margin, Rect, ScrollArea, Sense, Stroke, StrokeKind, Ui,
    UiBuilder,
};
use crate::{library::Tag, skin::*, Prefs};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Close,
    Root,
    Open,
    Map,
    Unmap(usize),
    Tag(usize),
    ScanTags,
    Test,
    Export,
    Import,
    Quit,
}

fn line(ui: &mut Ui, h: f32) -> Rect {
    ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::hover())
        .0
}
fn group(ui: &mut Ui, title: &str, content: impl FnOnce(&mut Ui)) {
    Frame::new()
        .corner_radius(12)
        .inner_margin(Margin::symmetric(13, 12))
        .fill(white(6))
        .stroke(Stroke::new(1_f32, white(20)))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 11.;
            let r = line(ui, 15.);
            left_text(ui.painter(), r.left_center(), title, 11.5, true, 189);
            content(ui);
        });
}

/// Reserve room for the right-hand control, wrapping localized descriptions.
fn row(ui: &mut Ui, title: &str, sub: &str, cw: f32) -> Rect {
    let stack = ui.available_width() - cw < 142.;
    let w = if stack {
        ui.available_width()
    } else {
        ui.available_width() - cw - 14.
    };
    let a = ui
        .painter()
        .layout(title.to_owned(), font(12.5, false), gray(236), w);
    let b = ui
        .painter()
        .layout(sub.to_owned(), font(11., false), gray(128), w);
    // The stylesheet uses a 16px label line box and a 1.4 line height for 11px hints.
    let ah = 16. * a.line_count().max(1) as f32;
    let bh = 15.4 * b.line_count().max(1) as f32;
    let h = (ah + 2. + bh).max(33.4);
    let r = line(ui, h + if stack { 37. } else { 0. });
    let y = r.top() + (h - ah - bh - 2.) * 0.5;
    ui.painter().galley(pos2(r.left(), y), a, gray(236));
    ui.painter()
        .galley(pos2(r.left(), y + ah + 2.), b, gray(128));
    let y = if stack {
        r.bottom() - 30.
    } else {
        r.center().y - 15.
    };
    rect(r.right() - cw, y, cw, 30.)
}

fn switch(ui: &mut Ui, key: &str, state: &mut bool) {
    let sub = match key {
        "减少动态效果" => "关闭滑动和渐变，始终尊重系统的减少动态效果设置".into(),
        "仅点击时展开" => "鼠标经过时保持当前面板，拖放文件仍可悬停展开目标".into(),
        _ => t(&format!("{key}Sub")),
    };
    let title = if key == "setShortcut" {
        format!("{}（Alt + Space）", t(key))
    } else {
        t(key)
    };
    let slot = if key == "setAutoWatch" && t("setGroupLang") == "界面语言" {
        row(ui,"拖入或保存到桌面时自动收纳","新文件落到桌面并写完后，自动按下方后缀规则与文件类型归入保存目录（右键还原回桌面的文件不会被误收）",36.)
    } else {
        row(ui, &title, &sub, 36.)
    };
    let r = at(slot.center(), 36., 20.);
    let resp = hit(ui, slot, ("pref", key));
    if resp.clicked() {
        *state = !*state;
    }
    let v = ui.ctx().animate_bool_with_time(resp.id, *state, 0.16);
    let colors = crate::theme::get();
    let brush = ui.painter().literal();
    brush.rect_filled(r, 10, colors.sub.linear_multiply(0.46));
    brush.rect_filled(r, 10, colors.accent.linear_multiply(v));
    if resp.hovered() {
        brush.rect_stroke(r, 10, (1., colors.tone), StrokeKind::Inside);
    }
    brush.circle_filled(
        r.left_center() + vec2(10. + 16. * v, 0.),
        7.,
        if *state { colors.on } else { colors.paper },
    );
}

fn segments(ui: &mut Ui, key: &str, options: &[&str], value: &mut usize) {
    let labels: Vec<_> = options.iter().map(|k| t(k)).collect();
    let widths: Vec<_> = labels
        .iter()
        .map(|s| text_width(ui, s, 11.5) + 20.)
        .collect();
    let cw = 4. + widths.iter().sum::<f32>() + 2. * widths.len() as f32;
    let sub = t(&format!("{key}Sub"));
    if cw > ui.available_width() {
        let rect = row(ui, &t(key), &sub, ui.available_width().min(220.));
        choice(ui, rect, key, &labels, value);
        return;
    }
    let r = row(ui, &t(key), &sub, cw);
    panel(ui.painter(), r, 8, gray(22), 26);
    let mut x = r.left() + 3.;
    for (i, name) in labels.iter().enumerate() {
        let area = rect(x, r.top() + 3., widths[i], 24.);
        let res = hit(ui, area, (key, i));
        if res.clicked() {
            *value = i;
        }
        let active = i == *value;
        if active {
            ui.painter().rect_filled(area, 6, gray(48));
        }
        center_text(
            ui.painter(),
            area.center(),
            name,
            11.5,
            active,
            if active {
                255
            } else if res.hovered() {
                230
            } else {
                158
            },
        );
        x += widths[i] + 2.;
    }
}

fn choice(ui: &mut Ui, r: Rect, key: &str, options: &[impl AsRef<str>], value: &mut usize) {
    let resp = hit(ui, r, ("choice", key));
    panel(
        ui.painter(),
        r,
        7,
        gray(34),
        if resp.hovered() { 87 } else { 36 },
    );
    left_text(
        ui.painter(),
        r.left_center() + vec2(14., 0.),
        options.get(*value).unwrap_or(&options[0]).as_ref(),
        12.,
        false,
        237,
    );
    let p = r.right_center() - vec2(8., 0.);
    ui.painter().add(crate::scene::Shape::line(
        vec![p - vec2(3.5, 2.), p + vec2(0., 1.5), p + vec2(3.5, -2.)],
        Stroke::new(1.4_f32, gray(235)),
    ));
    let id = resp.id.with("menu");
    if resp.clicked() {
        ui.memory_mut(|m| m.toggle_popup(id));
    }
    crate::scene::popup_below_widget(
        ui,
        id,
        &resp,
        crate::scene::PopupCloseBehavior::CloseOnClick,
        |ui| {
            ui.set_min_width((r.width() - 16.).max(100.));
            for (i, item) in options.iter().enumerate() {
                if ui.selectable_label(*value == i, item.as_ref()).clicked() {
                    *value = i;
                }
            }
        },
    );
}

fn slider(ui: &mut Ui, key: &str, value: &mut u32, lo: u32, hi: u32, step: u32, unit: &str) {
    let title = format!("{}：{} {unit}", t(key), *value);
    let r = row(ui, &title, &t(&format!("{key}Sub")), 132.);
    let response = ui
        .interact(r, ui.id().with(key), Sense::click_and_drag())
        .on_hover_cursor(crate::scene::CursorIcon::PointingHand);
    let track = r.shrink2(vec2(6., 12.));
    if let Some(pos) = response.interact_pointer_pos() {
        let fraction = ((pos.x - track.left()) / track.width()).clamp(0., 1.);
        *value = lo + ((hi - lo) as f32 * fraction / step as f32).round() as u32 * step;
    }
    let pos = track.left_center()
        + vec2(
            track.width() * ((*value).clamp(lo, hi) - lo) as f32 / (hi - lo) as f32,
            0.,
        );
    ui.painter().rect_filled(track, 3, gray(79));
    ui.painter().rect_filled(
        Rect::from_min_max(track.min, pos2(pos.x, track.bottom())),
        3,
        gray(212),
    );
    ui.painter()
        .circle_filled(pos, 7., gray(if response.hovered() { 244 } else { 212 }));
}

fn path_field(ui: &mut Ui, r: Rect, path: &Path, id: impl std::hash::Hash) {
    let value = path.to_string_lossy();
    panel(ui.painter(), r, 8, gray(22), 31);
    let clip = r.shrink2(vec2(10., 0.));
    left_text(
        &ui.painter().with_clip_rect(clip.intersect(ui.clip_rect())),
        clip.left_center(),
        &value,
        12.,
        false,
        228,
    );
    ui.interact(r, ui.id().with(id), Sense::hover())
        .on_hover_text(value.as_ref());
}

fn rules(ui: &mut Ui, tags: &[Tag], out: &mut Option<Action>) {
    let section = line(ui, 1.);
    ui.painter().hline(
        section.x_range(),
        section.top(),
        Stroke::new(1_f32, white(18)),
    );
    let r = row(ui, &t("setExtRulesLabel"), &t("setExtRulesSub"), 166.);
    if button(
        ui,
        rect(r.left(), r.top(), 96., 30.),
        "scan-tags",
        "重新扫描标签",
        false,
    ) {
        *out = Some(Action::ScanTags);
    }
    if button(
        ui,
        rect(r.right() - 63., r.top(), 63., 30.),
        "new-tag",
        "+ 新增",
        true,
    ) {
        *out = Some(Action::Tag(tags.len()));
    }
    // Allocate the complete list in the settings page so the wheel always
    // scrolls the same viewport, including over a row of extensions.
    ui.spacing_mut().item_spacing.y = 6.;
    let width = ui.available_width();
    let stacked = width < 410.;
    let label_width = if stacked {
        width - 82.
    } else {
        tags.iter()
            .map(|t| text_width(ui, &tr(&t.name), 12.5) + 41.)
            .fold(110_f32, f32::max)
            .min(width * 0.31)
    };
    let start = if stacked { 12. } else { label_width };
    let span = (width - start - if stacked { 12. } else { 87. }).max(32.);
    let pending = Tag::pending_name(tags);
    for (index, tag) in tags.iter().enumerate() {
        let mut chips = Vec::with_capacity(tag.extensions.len());
        let (mut x, mut y, mut row_h) = (0., 0., 21_f32);
        for ext in &tag.extensions {
            let label = format!(".{}", ext.trim_start_matches(['*', '.']));
            let galley =
                ui.painter()
                    .layout(label, font(11.5, false), gray(222), (span - 14.).max(1.));
            let w = (galley.size().x + 14.).min(span);
            let h = (galley.size().y + 6.).max(21.);
            if x > 0. && x + w > span {
                y += row_h + 5.;
                x = 0.;
                row_h = 21.;
            }
            row_h = row_h.max(h);
            chips.push((rect(x, y, w, h), galley));
            x += w + 5.;
        }
        let height = y + row_h;
        let r = line(
            ui,
            if stacked {
                height + 49.
            } else {
                (height + 18.).max(44.)
            },
        );
        if !ui.is_rect_visible(r) {
            continue;
        }
        let cy = if stacked { r.top() + 20. } else { r.center().y };
        let edit = at(pos2(r.right() - 43., cy), 66., 27.);
        let body = Rect::from_min_max(r.min, pos2(edit.left() - 3., r.bottom()));
        let info = hit(ui, body, ("extensions", index));
        let p = ui.painter();
        panel(p, r, 9, white(if info.hovered() { 16 } else { 8 }), 18);
        let [red, green, blue] = tag.color;
        p.circle_filled(
            pos2(r.left() + 17., cy),
            6.,
            Color32::from_rgb(red, green, blue),
        );
        clip_text(
            p,
            rect(r.left() + 31., cy - 12., (label_width - 36.).max(1.), 24.),
            &tr(&tag.name),
            12.5,
            false,
            gray(235),
        );
        let origin = vec2(
            r.left() + start,
            if stacked {
                r.top() + 39.
            } else {
                cy - height * 0.5
            },
        );
        if chips.is_empty() {
            left_text(
                p,
                pos2(origin.x, origin.y + height * 0.5),
                if pending == Some(tag.name.as_str()) {
                    "接收未匹配的文件"
                } else {
                    "未设后缀"
                },
                11.5,
                false,
                151,
            );
        }
        for (pill, g) in chips {
            let pill = pill.translate(origin);
            panel(p, pill, 6, white(19), 25);
            p.galley(pill.center() - g.size() * 0.5, g, gray(222));
        }
        if button(ui, edit, ("edit-tag", index), "改后缀", false) || button_activated(&info) {
            *out = Some(Action::Tag(index));
        }
        info.on_hover_text(tag.name.as_str());
    }
}

#[allow(clippy::too_many_arguments)]
pub fn show(
    ui: &mut Ui,
    screen: Rect,
    p: &mut Prefs,
    root: &Path,
    tags: &[Tag],
    maps: &[PathBuf],
    icons: &Icons,
    save_failed: bool,
    docked: bool,
) -> Option<Action> {
    let mut out = None;
    let card = if docked {
        screen
    } else {
        let card = at(
            screen.center(),
            (screen.width() - 48.).clamp(280., 820.),
            (screen.height() - 48.).clamp(240., 840.),
        );
        ui.painter()
            .rect_filled(screen, 0, Color32::from_black_alpha(107));
        let backdrop = ui.interact(
            screen,
            ui.make_persistent_id("settings-backdrop"),
            Sense::click(),
        );
        if backdrop.clicked()
            && backdrop
                .interact_pointer_pos()
                .is_some_and(|p| !card.contains(p))
        {
            out = Some(Action::Close);
        }
        ui.painter().add(
            crate::scene::Shadow {
                offset: [0, 28],
                blur: 72,
                spread: 0,
                color: Color32::from_black_alpha(199),
            }
            .as_shape(card, 16),
        );
        panel(ui.painter(), card, 16, crate::theme::get().bg, 36);
        card
    };
    let (x, y, w, h) = (card.left(), card.top(), card.width(), card.height());
    icons.paint(ui.painter(), "settings", pos2(x + 24.5, y + 27.5), 15., 242);
    left_text(
        ui.painter(),
        pos2(x + 40., y + 27.5),
        format!("{}    ·    {}", t("settings"), crate::VERSION),
        15.,
        true,
        242,
    );
    let close = hit(ui, rect(x + w - 43., y + 14., 26., 26.), "close-settings");
    if close.clicked() {
        out = Some(Action::Close);
    }
    if close.hovered() {
        panel(ui.painter(), close.rect, 8, white(25), 36);
    }
    for dy in [-4., 4.] {
        let v = vec2(4., dy);
        ui.painter().line_segment(
            [close.rect.center() - v, close.rect.center() + v],
            Stroke::new(1_f32, gray(182)),
        );
    }
    for cy in [y + 55., y + h - 54.] {
        ui.painter()
            .hline(card.x_range(), cy, Stroke::new(1_f32, white(20)));
    }
    let foot_y = y + h - 27.5;
    let done = t("done");
    let done_w = text_width(ui, &done, 12.) + 28.;
    let done_r = rect(card.right() - 17. - done_w, foot_y - 15., done_w, 30.);
    if button(ui, done_r, "settings-done", &done, true) {
        out = Some(Action::Close);
    }
    let brand = ui.painter().text(
        pos2(x + 16., foot_y),
        Align2::LEFT_CENTER,
        crate::PRODUCT,
        font(11., true),
        white(184),
    );
    let foot_clip = Rect::from_min_max(brand.left_top(), pos2(done_r.left() - 8., done_r.bottom()))
        .expand2(vec2(0., 6.));
    left_text(
        &ui.painter().with_clip_rect(foot_clip),
        brand.right_center(),
        if save_failed {
            " · 未保存，自动收纳已暂停，正在重试…".into()
        } else {
            format!(" · {}", t("settingsSavedHint"))
        },
        11.,
        save_failed,
        if save_failed { 245 } else { 130 },
    );
    let body_r = rect(x + 1., y + 56., w - 2., h - 110.);
    let mut body = ui.new_child(
        UiBuilder::new()
            .id_salt("settings-body")
            .max_rect(body_r)
            .layout(crate::scene::Layout::top_down(crate::scene::Align::Min)),
    );
    body.set_clip_rect(ui.clip_rect().intersect(body_r));
    body.spacing_mut().scroll.floating = true;
    body.spacing_mut().scroll.bar_inner_margin = 0.;
    body.spacing_mut().scroll.bar_outer_margin = 0.;
    body.spacing_mut().scroll.bar_width = 6.;
    ScrollArea::vertical()
        .id_salt("settings-scroll")
        .auto_shrink([false, false])
        .show(&mut body, |ui| {
            Frame::new()
                .inner_margin(Margin {
                    left: 16,
                    right: 16,
                    top: 14,
                    bottom: 18,
                })
                .show(ui, |ui| {
                    out = body_contents(ui, p, root, tags, maps).or(out);
                });
        });
    out
}

fn body_contents(
    ui: &mut Ui,
    p: &mut Prefs,
    root: &Path,
    tags: &[Tag],
    maps: &[PathBuf],
) -> Option<Action> {
    let mut out = None;
    ui.spacing_mut().item_spacing.y = 14.;
    group(ui, "外观与交互", |ui| {
        let r = line(ui, 121.);
        crate::theme::choices(ui, r, &mut p.theme, false);
        switch(ui, "减少动态效果", &mut p.reduce_motion);
        switch(ui, "仅点击时展开", &mut p.click_only);
    });
    group(ui, &t("setGroupLang"), |ui| {
        let r = row(ui, &t("setLangLabel"), &t("setLangSub"), 176.);
        choice(ui, r, "language", &NAMES, &mut p.lang);
    });
    group(ui, &t("setGroupStorage"), |ui| {
        let r = line(ui, 30.);
        let open = t("open");
        let pick = t("setPickDir");
        let ow = text_width(ui, &open, 12.) + 28.;
        let pw = text_width(ui, &pick, 12.) + 28.;
        let pick_r = rect(r.right() - ow - pw - 7., r.top(), pw, 30.);
        path_field(
            ui,
            rect(
                r.left(),
                r.top(),
                (pick_r.left() - 7. - r.left()).max(30.),
                30.,
            ),
            root,
            "storage-path",
        );
        if button(ui, pick_r, "root", &pick, false) {
            out = Some(Action::Root);
        }
        if button(
            ui,
            rect(r.right() - ow, r.top(), ow, 30.),
            "open-root",
            &open,
            false,
        ) {
            out = Some(Action::Open);
        }
        let desc = ui.painter().layout(
            t("setStorageDesc"),
            font(11., false),
            gray(130),
            ui.available_width(),
        );
        let r = line(ui, desc.size().y.max(desc.line_count() as f32 * 16.5));
        ui.painter().galley(r.min, desc, gray(130));
        let div = line(ui, 6.);
        ui.painter().hline(
            div.x_range(),
            div.bottom() + 2.,
            Stroke::new(1_f32, white(15)),
        );
        let add = t("setAddLinked");
        let r = row(
            ui,
            &t("setLinkedLabel"),
            &t("setLinkedSub"),
            text_width(ui, &add, 12.) + 28.,
        );
        if button(ui, r, "add-link", &add, false) {
            out = Some(Action::Map);
        }
        for (i, path) in maps.iter().enumerate() {
            let r = line(ui, 30.);
            path_field(
                ui,
                rect(r.left(), r.top(), r.width() - 83., r.height()),
                path,
                ("path", i),
            );
            if button(
                ui,
                rect(r.right() - 76., r.top(), 76., r.height()),
                ("unmap", i),
                "取消映射",
                false,
            ) {
                out = Some(Action::Unmap(i));
            }
        }
    });
    group(ui, &t("setGroupOrg"), |ui| {
        let mut copy = p.copy as usize;
        segments(ui, "setDropAction", &["actMove", "actCopy"], &mut copy);
        p.copy = copy == 1;
        switch(ui, "setSubfolders", &mut p.subfolders);
        switch(ui, "setSkipShortcuts", &mut p.skip);
    });
    let chinese = t("setGroupLang") == "界面语言";
    let title = if chinese {
        String::from("桌面自动收纳与后缀规则")
    } else {
        t("setExtRulesLabel")
    };
    group(ui, &title, |ui| {
        switch(ui, "setAutoWatch", &mut p.watch);
        rules(ui, tags, &mut out);
    });
    group(ui, &t("setGroupLayout"), |ui| {
        segments(
            ui,
            "setDockEdge",
            &["edgeLeft", "edgeRight", "edgeTop"],
            &mut p.edge,
        );
        switch(ui, "setEdgePopup", &mut p.popup);
        segments(
            ui,
            "setTriggerScope",
            &["scopeFullscreen", "scopeMaximized", "scopeDesktop"],
            &mut p.scope,
        );
        segments(
            ui,
            "setTriggerZone",
            &["zoneHint", "zoneCenter", "zoneFull"],
            &mut p.zone,
        );
        switch(ui, "setEdgeHint", &mut p.hint);
        let mut active = p.active_monitor as usize;
        segments(
            ui,
            "setMonitorMode",
            &["monPrimary", "monActive"],
            &mut active,
        );
        p.active_monitor = active == 1;
        slider(ui, "setTriggerWidth", &mut p.width, 2, 14, 1, "px");
        slider(ui, "setTriggerDelay", &mut p.delay, 0, 300, 10, "ms");
        slider(ui, "setAutoHideDelay", &mut p.hide, 40, 1200, 20, "ms");
    });
    group(ui, &t("setGroupSystem"), |ui| {
        switch(ui, "setShortcut", &mut p.shortcut);
        switch(ui, "setOpenAtLogin", &mut p.login);
        switch(ui, "setEnableCalendar", &mut p.calendar);
        let r = line(ui, 30.);
        let s = t("calTestRemind");
        let w = text_width(ui, &s, 12.) + 28.;
        let test = rect(r.right() - w, r.top(), w, 30.);
        if !p.calendar {
            panel(ui.painter(), test, 8, white(6), 15);
            center_text(ui.painter(), test.center(), &s, 12., false, 100);
        } else if button(ui, test, "test-alert", &s, false) {
            out = Some(Action::Test);
        }
    });
    group(ui, &t("setGroupBackup"), |ui| {
        let labels = [t("btnExportCfg"), t("btnImportCfg")];
        let widths = labels.each_ref().map(|s| text_width(ui, s, 12.) + 28.);
        let r = row(
            ui,
            &t("setBackupLabel"),
            &t("setBackupSub"),
            widths.iter().sum::<f32>() + 6.,
        );
        let mut x = r.left();
        for (i, (id, action)) in [("export", Action::Export), ("import", Action::Import)]
            .into_iter()
            .enumerate()
        {
            let slot = rect(x, r.top(), widths[i], 30.);
            if button(ui, slot, id, &labels[i], false) {
                out = Some(action);
            }
            x += widths[i] + 6.;
        }
    });
    group(ui, &t("setDonateTitle"), |ui| {
        let support = t("btnOpenAfdian");
        let sw = text_width(ui, &support, 12.) + 26.;
        let r = row(ui, &t("setAfdianLabel"), &t("setDonateSub"), sw + 84.);
        let site = hit(ui, rect(r.left(), r.top(), sw, 30.), "support");
        let tint = |alpha| Color32::from_rgba_unmultiplied(148, 108, 230, alpha);
        ui.painter().rect(
            site.rect,
            8,
            tint(if site.hovered() { 76 } else { 46 }),
            Stroke::new(1_f32, tint(115)),
            crate::scene::StrokeKind::Inside,
        );
        ui.painter().text(
            site.rect.center(),
            Align2::CENTER_CENTER,
            support,
            font(12., false),
            Color32::from_rgb(233, 221, 255),
        );
        if site.clicked() {
            let _ = open::that("https://ifdian.net/a/tuckin");
        }
        if button(
            ui,
            rect(r.right() - 78., r.top(), 78., 30.),
            "github",
            "GitHub ↗",
            false,
        ) {
            let _ = open::that("https://github.com/Rain0916/tuck-in");
        }
    });
    let r = line(ui, 30.);
    if button(ui, r, "quit", &t("trayQuit"), false) {
        out = Some(Action::Quit);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    fn test_context() -> crate::scene::Context {
        crate::scene::Context::default()
    }

    #[test]
    fn rescan_button_available_without_enabling_desktop_watch() {
        let ctx = test_context();
        let frame = |events| {
            let mut action = None;
            let mut target = None;
            let _ = ctx.run(
                crate::scene::RawInput {
                    screen_rect: Some(rect(0., 0., 510., 320.)),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    crate::scene::CentralPanel::default()
                        .frame(Frame::NONE)
                        .show(ctx, |ui| {
                            rules(ui, &[], &mut action);
                            target = ctx
                                .read_response(ui.make_persistent_id("scan-tags"))
                                .map(|r| r.rect.center());
                        });
                },
            );
            (action, target)
        };
        let pos = frame(vec![]).1.unwrap();
        let click = |pressed| crate::scene::Event::PointerButton {
            pos,
            button: crate::scene::PointerButton::Primary,
            pressed,
            modifiers: crate::scene::Modifiers::NONE,
        };
        assert_eq!(
            frame(vec![
                crate::scene::Event::PointerMoved(pos),
                click(true),
                click(false)
            ])
            .0,
            Some(Action::ScanTags)
        );
    }

    #[test]
    fn rules_expand_with_every_suffix_and_keep_last_edit_clickable() {
        for width in [260., 410., 760.] {
            let ctx = test_context();
            let screen = rect(0., 0., width, 2400.);
            let mut tags = vec![
                Tag {
                    name: "Test".into(),
                    extensions: vec![".txt".into()],
                    ..Default::default()
                };
                9
            ];
            tags[0].extensions = (0..40).map(|i| format!(".format{i}")).collect();
            let frame = |events| {
                let mut result = None;
                let mut rows = Vec::new();
                let _ = ctx.run(
                    crate::scene::RawInput {
                        screen_rect: Some(screen),
                        events,
                        ..Default::default()
                    },
                    |ctx| {
                        crate::scene::CentralPanel::default()
                            .frame(Frame::NONE)
                            .show(ctx, |ui| {
                                rules(ui, &tags, &mut result);
                                for i in 0..tags.len() {
                                    let lookup = |name: &str| {
                                        ctx.read_response(ui.make_persistent_id((name, i)))
                                            .unwrap()
                                            .rect
                                    };
                                    rows.push((lookup("extensions"), lookup("edit-tag")));
                                }
                            });
                    },
                );
                (rows, result)
            };
            let (rows, _) = frame(vec![]);
            assert!(rows[0].0.height() > rows[1].0.height() + 50.);
            assert!(rows.windows(2).all(|w| w[0].0.bottom() < w[1].0.top()));
            for (content, edit) in &rows {
                assert!(content.right() < edit.left() && edit.right() <= width);
                assert!(content.y_range().contains(edit.center().y));
            }
            let pos = rows.last().unwrap().1.center();
            let click = |pressed| crate::scene::Event::PointerButton {
                pos,
                button: crate::scene::PointerButton::Primary,
                pressed,
                modifiers: crate::scene::Modifiers::NONE,
            };
            assert_eq!(
                frame(vec![
                    crate::scene::Event::PointerMoved(pos),
                    click(true),
                    click(false)
                ])
                .1,
                Some(Action::Tag(8))
            );
        }
    }

    #[test]
    fn done_button_stays_above_scroll_content() {
        let ctx = test_context();
        let icons = Icons::new(&ctx);
        let mut prefs = Prefs::default();
        let screen = rect(0., 0., 1280., 800.);
        let mut frame = |events| {
            let mut result = None;
            let _ = ctx.run(
                crate::scene::RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    crate::scene::CentralPanel::default()
                        .frame(Frame::NONE)
                        .show(ctx, |ui| {
                            result = show(
                                ui,
                                screen,
                                &mut prefs,
                                Path::new("sample"),
                                &[],
                                &[],
                                &icons,
                                false,
                                false,
                            );
                        });
                },
            );
            result
        };
        assert_eq!(frame(vec![]), None);
        let pos = pos2(1013., screen.bottom() - 51.);
        let click = |pressed| crate::scene::Event::PointerButton {
            pos,
            button: crate::scene::PointerButton::Primary,
            pressed,
            modifiers: crate::scene::Modifiers::NONE,
        };
        assert_eq!(
            frame(vec![
                crate::scene::Event::PointerMoved(pos),
                click(true),
                click(false)
            ]),
            Some(Action::Close)
        );
    }
}
