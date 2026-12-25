use super::*;
use chrono::{Datelike, Local};

fn count_tags(items: &[Item]) -> HashMap<String, usize> {
    let mut counts = HashMap::new();
    for item in items {
        if let Some(n) = counts.get_mut(&item.tag) {
            *n += 1;
        } else {
            counts.insert(item.tag.clone(), 1);
        }
    }
    counts
}

impl App {
    pub fn drawer(&mut self, ui: &mut Ui, r: Rect, pointer: Pos2) {
        let top = self.prefs.edge == 2;
        let x = r.left();
        let y = r.top();
        let right = r.right();
        let p = ui.painter().clone();
        let colors = theme::get();
        let rad = theme::radius();
        shadow(&p, r, rad, 58);
        p.literal().rect(
            r,
            rad,
            colors.sidebar,
            (1., colors.line),
            StrokeKind::Inside,
        );
        let cy = y + if top { 22. } else { 33. };
        let logo = pos2(x + 35., cy);
        let brand = p.literal();
        brand.rect_filled(at(logo, 32., 32.), 9, colors.accent);
        brand.rect_stroke(
            at(logo - vec2(0., 4.), 12., 10.),
            2,
            (1.6, colors.on),
            StrokeKind::Inside,
        );
        brand.rect_stroke(
            at(logo + vec2(0., 4.), 18., 9.),
            2,
            (1.6, colors.on),
            StrokeKind::Inside,
        );
        brand.line_segment([logo - vec2(3., 5.), logo + vec2(3., -5.)], (1., colors.on));
        brand.line_segment([logo + vec2(-2., 2.), logo + vec2(2., 2.)], (2., colors.on));
        left_text(&p, pos2(x + 61., cy), "Tuck In", 17.5, true, 242);
        let badge_w = p
            .layout_no_wrap(VERSION.into(), font(10.5, true), gray(202))
            .size()
            .x
            + 12.;
        let v = rect(x + 123., cy - 9.5, badge_w, 19.);
        if top {
            center_text(&p, v.center(), VERSION, 10.5, true, 202);
        }
        let cog = at(pos2(right - 30., cy), 32., 32.);
        let res = hit(ui, cog, "settings");
        if res.hovered() {
            panel(&p, cog, 8, white(24), 36);
        }
        self.icons.paint(
            &p,
            "settings",
            cog.center(),
            14.,
            if res.hovered() { 255 } else { 181 },
        );
        if res.clicked() {
            if self.view == View::Settings {
                self.close_panel()
            } else {
                self.select(
                    View::Settings,
                    if top { cog.center().x } else { cog.center().y },
                )
            }
        }
        let pin = rect(cog.left() - 60., cy - 16., 56., 32.);
        let res = hit(ui, pin, "pin");
        let c = if self.prefs.pinned || res.hovered() {
            242
        } else {
            181
        };
        if self.prefs.pinned || res.hovered() {
            brand.rect_filled(pin, 9, colors.soft);
        }
        self.icons
            .paint(&p, "pin", pin.left_center() + vec2(15., 0.), 11., c);
        center_text(&p, pin.center() + vec2(8., 0.), t("pin"), 11., false, c);
        if res.clicked() {
            self.prefs.pinned = !self.prefs.pinned
        }
        let hy = y + if top { 43. } else { 51. };
        if top {
            p.hline(x + 1.0..=right - 1., hy, Stroke::new(1.0_f32, white(20)));
        }
        let sr = if top {
            rect(v.right() + 10., y + 8., 210., 27.)
        } else {
            rect(x + 15., y + 63., r.width() - 30., 36.)
        };
        let id = Id::new("global-search");
        let focused = ui.memory(|m| m.has_focus(id));
        p.literal().rect(
            sr,
            11,
            colors.paper,
            (1., if focused { colors.accent } else { colors.line }),
            StrokeKind::Inside,
        );
        self.icons
            .paint(&p, "search", sr.left_center() + vec2(16., 0.), 13., 130);
        let area = rect(
            sr.left() + 30.,
            sr.top() + 1.,
            sr.width() - 58.,
            sr.height() - 2.,
        );
        let res = ui.put(
            area,
            TextEdit::singleline(&mut self.query)
                .id(id)
                .font(font(12., false))
                .margin(Margin::ZERO)
                .vertical_align(Align::Center)
                .desired_width(area.width())
                .frame(false)
                .text_color(gray(239)),
        );
        if self.focus_search
            || (ui.input(|i| {
                i.pointer.primary_clicked()
                    && i.pointer.interact_pos().is_some_and(|v| sr.contains(v))
            }) && self.query.is_empty())
        {
            res.request_focus();
            self.focus_search = false
        }
        if self.query.is_empty() {
            if !res.has_focus() {
                left_text(
                    &p.with_clip_rect(area),
                    area.left_center(),
                    if t("setGroupLang") == "界面语言" {
                        "搜索文件或便签".into()
                    } else {
                        t("searchPlaceholder")
                    },
                    12.,
                    false,
                    135,
                );
                let key = sr.right_center() - vec2(30., 0.);
                brand.rect_stroke(at(key, 36., 19.), 5, (1., colors.line), StrokeKind::Inside);
                center_text(&p, key, "Ctrl K", 10.5, true, 174);
            }
        } else {
            let clear = at(sr.right_center() - vec2(16., 0.), 18., 18.);
            let h = hit(ui, clear, "clear-search");
            p.circle_filled(clear.center(), 9., white(if h.hovered() { 50 } else { 26 }));
            center_text(&p, clear.center(), "×", 13., false, 204);
            if h.clicked() {
                self.close_panel();
                res.request_focus();
            }
        }
        if res.changed() || res.gained_focus() && !self.query.is_empty() {
            self.path.clear();
            if !self.query.trim().is_empty() {
                if self.view == View::Search {
                    self.refresh()
                } else {
                    self.select(
                        View::Search,
                        if top { sr.center().x } else { sr.center().y },
                    );
                }
            } else if self.view == View::Search {
                self.close_panel();
            }
        }
        let foot = r.bottom() - if top { 43. } else { 98. };
        let body = if top {
            rect(x + 12., hy + 2., r.width() - 24., foot - hy - 4.)
        } else {
            rect(x + 12., y + 108., r.width() - 24., foot - y - 108.)
        };
        let mut sub = ui.new_child(UiBuilder::new().max_rect(body).id_salt("drawer-body"));
        sub.set_clip_rect(body.intersect(ui.clip_rect()));
        sub.spacing_mut().item_spacing = Vec2::ZERO;
        self.drop_tag = None;
        self.drop_folder = None;

        let counts = self
            .tag_counts
            .get_or_insert_with(|| count_tags(&self.library.items));
        let count = |name: &str| counts.get(name).copied().unwrap_or_default().to_string();
        let mut rows = vec![
            (
                View::All,
                t("allFiles"),
                self.library.items.len().to_string(),
            ),
            (View::Untagged, t("untagged"), count("")),
        ];
        if self.prefs.calendar {
            let date = Local::now();
            let count = self.calendar.today_pending();
            rows.push((
                View::Calendar,
                t("calTitle"),
                if count == 0 {
                    format!("{}/{}", date.month(), date.day())
                } else {
                    count.to_string()
                },
            ));
        }
        let search_notes = !self.query.trim().is_empty();
        rows.push((
            View::Notes,
            if search_notes {
                "在便签中搜索".to_string()
            } else {
                "便签".to_string()
            },
            self.notes.count().to_string(),
        ));
        let cut = rows.len();
        for (idx, tag) in self.library.tags.iter().enumerate() {
            rows.push((View::Tag(idx), tr(&tag.name), count(&tag.name)))
        }
        let cut2 = rows.len();

        for (idx, path) in self.library.mappings.iter().enumerate() {
            rows.push((
                View::Map(idx),
                leaf(path),
                if self.view == View::Map(idx) {
                    self.items.len().to_string()
                } else {
                    "↗".into()
                },
            ))
        }
        let mut over = None;
        let now = Instant::now();
        let (external_drag, external_drop, primary_down) = ui.input(|i| {
            (
                i.raw.hovered_files.iter().any(|file| file.path.is_some()),
                !i.raw.dropped_files.is_empty(),
                i.pointer.primary_down(),
            )
        });
        let internal_drag = self.files.dragging();
        let file_drag = internal_drag || external_drag || external_drop;
        let dragging_over = internal_drag && primary_down || external_drag;
        let interactive = ui.is_enabled() && self.shot.as_ref().is_none_or(|s| s.stage >= 14);
        let mut scroll = if top {
            ScrollArea::horizontal()
        } else {
            ScrollArea::vertical()
        };
        scroll = scroll
            .id_salt(("side", top))
            .auto_shrink([false, false])
            .scroll_bar_visibility(crate::scene::scroll_area::ScrollBarVisibility::AlwaysHidden);
        scroll.show(&mut sub, |ui| {
            let mut pos = ui.min_rect().min + vec2(0., if top { 6. } else { 4. });
            let start = pos;
            for i in 0..=rows.len() {
                if i == cut || i == cut2 {
                    let is_tag = i == cut;
                    let btn = if top {
                        ui.painter()
                            .vline(pos.x + 4., pos.y + 5.0..=pos.y + 27., (1., white(22)));
                        let b = rect(pos.x + 12., pos.y + 5., 22., 22.);
                        pos.x += 42.;
                        b
                    } else {
                        let sep = pos.y + 7.;
                        ui.painter().hline(
                            pos.x + 2.0..=pos.x + body.width() - 2.,
                            sep,
                            (1., white(18)),
                        );
                        let sy = sep + 8.;
                        left_text(
                            ui.painter(),
                            pos2(pos.x + 12., sy + 11.),
                            if t("setGroupLang") == "界面语言" {
                                if is_tag {
                                    "标签分类".to_owned()
                                } else {
                                    "映射文件夹".to_owned()
                                }
                            } else if is_tag {
                                t("secTags")
                            } else {
                                t("secLinked")
                            },
                            10.5,
                            true,
                            130,
                        );
                        let b = rect(pos.x + body.width() - 24., sy, 22., 22.);
                        pos.y = sy + 24.;
                        b
                    };
                    let resp = hit(ui, btn, ("section", is_tag));
                    panel(
                        ui.painter(),
                        btn,
                        6,
                        white(if resp.hovered() { 28 } else { 9 }),
                        23,
                    );
                    self.icons.paint(
                        ui.painter(),
                        if is_tag { "tags" } else { "plus" },
                        btn.center(),
                        13.,
                        180,
                    );
                    if resp.clicked() {
                        if is_tag {
                            self.edit(None)
                        } else {
                            self.map_folder()
                        }
                    }
                }
                if i == rows.len() {
                    break;
                }
                let (view, label, count) = &rows[i];
                let h = if top { 31. } else { 34. };
                let w = if top {
                    let a =
                        ui.painter()
                            .layout_no_wrap(label.clone(), font(12.5, false), gray(235));
                    (a.size().x + 77.).min(191.)
                } else {
                    body.width()
                };
                let row = Rect::from_min_size(pos, vec2(w, h));
                if top {
                    pos.x += w + 6.
                } else {
                    pos.y += h + 2.
                }
                let resp = ui
                    .interact(
                        row,
                        ui.make_persistent_id(("row", view)),
                        Sense::click_and_drag(),
                    )
                    .on_hover_cursor(CursorIcon::PointingHand);
                let hovered = resp.contains_pointer() && ui.is_enabled();
                let on_row = row.intersect(ui.clip_rect()).contains(pointer);
                let drop_target = matches!(view, View::Map(_) | View::Tag(_));
                if on_row {
                    match view {
                        View::Tag(k) => self.drop_tag = Some(self.library.tags[*k].name.clone()),
                        View::Map(k) => self.drop_folder = self.library.mappings.get(*k).cloned(),
                        _ => {}
                    }
                }
                if interactive && on_row && drop_target && dragging_over && self.drag_tag.is_none()
                {
                    let since = self
                        .hover
                        .as_ref()
                        .filter(|(v, _)| v == view)
                        .map_or(now, |(_, t)| *t);
                    over = Some((view.clone(), since));
                    if self.view != *view || !self.path.is_empty() {
                        let delay = Duration::from_millis(180);
                        let elapsed = now.saturating_duration_since(since);
                        if elapsed >= delay {
                            let anchor = if top { row.center().x } else { row.center().y };
                            self.select_panel(view.clone(), anchor, true);
                        } else {
                            ui.ctx().request_repaint_after(delay - elapsed);
                        }
                    }
                } else if hovered && !file_drag {
                    let previous = self.hover.as_ref().filter(|(v, _)| v == view);
                    let since = previous.map_or(now, |(_, t)| *t);
                    over = Some((view.clone(), since));
                    // Open the first row immediately. When crossing another row diagonally,
                    // give the user time to finish the trip into the current panel.
                    let switching = self.view != View::None && self.view != *view;
                    let ready = if switching {
                        let moving = runtime::toward_panel(
                            self.prefs.edge,
                            ui.input(|i| i.pointer.velocity()),
                        );
                        let delay = Duration::from_millis(if moving { 260 } else { 95 });
                        let elapsed = now.saturating_duration_since(since);
                        if elapsed < delay {
                            ui.ctx().request_repaint_after(Duration::from_millis(15));
                        }
                        elapsed >= delay
                    } else {
                        previous.is_none()
                    };
                    if !self.files.active()
                        && self.drag_tag.is_none()
                        && (resp.clicked()
                            || interactive
                                && ready
                                && !self.prefs.click_only
                                && !(self.view == View::Notes && self.notes.editing())
                                && (!res.has_focus() || self.query.is_empty()))
                    {
                        if *view == View::Notes && search_notes {
                            self.notes.search(self.query.clone());
                        }
                        self.select(
                            view.clone(),
                            if top { row.center().x } else { row.center().y },
                        );
                        if resp.clicked() {
                            res.surrender_focus()
                        }
                    }
                }
                if !file_drag {
                    if let View::Tag(k) = view {
                        if resp.double_clicked() || resp.secondary_clicked() {
                            self.edit(Some(*k))
                        }
                        if resp.drag_started() {
                            self.drag_tag = Some(*k)
                        }
                        if hovered && ui.input(|i| i.pointer.any_released()) {
                            if let Some(a) = self.drag_tag.take() {
                                if a != *k && a < self.library.tags.len() {
                                    match self.library.reorder_tag(a, *k) {
                                        Ok(()) => {
                                            self.view = view.clone();
                                            self.refresh();
                                        }
                                        Err(e) => self.notify(e),
                                    }
                                }
                            }
                        }
                    }
                }
                let active = if file_drag {
                    on_row && drop_target
                } else {
                    self.view == *view
                };
                let pp = ui.painter();
                if active || hovered {
                    pp.literal().rect_filled(
                        row,
                        10,
                        if active { colors.soft } else { colors.wash },
                    );
                }
                let c = row.left_center() + vec2(21., 0.);
                match view {
                    View::All => self.icons.paint(pp, "grid", c, 14., 207),
                    View::Untagged => {
                        for j in 0..7 {
                            let pts = (0..=4)
                                .map(|k| {
                                    c + Vec2::angled(
                                        (j as f32 + k as f32 * 0.13) * std::f32::consts::TAU / 7.,
                                    ) * 6.7
                                })
                                .collect();
                            pp.add(Shape::line(pts, (1.4, white(107))));
                        }
                    }
                    View::Notes => {
                        let icon = pp.literal();
                        let color = if active { colors.tone } else { colors.sub };
                        icon.rect_stroke(at(c, 16., 16.), 4, (1.4, color), StrokeKind::Inside);
                        for (dy, w) in [(-2., 4.), (2., 1.)] {
                            icon.line_segment([c + vec2(-4., dy), c + vec2(w, dy)], (1.4, color));
                        }
                    }
                    View::Calendar => {
                        let c = c + vec2(1., 0.);
                        panel(pp, at(c, 17., 17.), 5, white(28), 56);
                        center_text(pp, c, Local::now().day(), 9.5, true, 244);
                    }
                    View::Tag(k) => {
                        let [a, b, c1] = self.library.tags[*k].color;
                        pp.literal()
                            .circle_filled(c, 6., Color32::from_rgb(a, b, c1));
                    }
                    View::Map(_) => self.icons.paint(pp, "folder", c, 15., 198),
                    _ => {}
                }
                let n = pp.layout_no_wrap(count.clone(), font(11., false), gray(160));
                let badge = rect(
                    row.right() - 24. - n.size().x,
                    row.center().y - 8.5,
                    n.size().x + 14.,
                    17.,
                );

                pp.galley(badge.center() - n.size() * 0.5, n, gray(160));
                let name_at = row.left_center() + vec2(41., 0.);
                pp.literal()
                    .with_clip_rect(row.with_max_x(badge.left() - 5.))
                    .text(
                        name_at,
                        Align2::LEFT_CENTER,
                        label,
                        font(13.5, active),
                        if active { colors.tone } else { colors.ink },
                    );
            }
            if self.library.mappings.is_empty() {
                let b = Rect::from_min_size(pos, vec2(if top { 151. } else { body.width() }, 30.));
                let resp = hit(ui, b, "add-map");
                ui.painter()
                    .rect_filled(b, 8, white(if resp.hovered() { 18 } else { 6 }));
                let inner = b.shrink(8.);
                let mut points = Vec::with_capacity(37);
                for (i, center) in [
                    inner.right_top(),
                    inner.right_bottom(),
                    inner.left_bottom(),
                    inner.left_top(),
                ]
                .into_iter()
                .enumerate()
                {
                    for step in 0..=8 {
                        let angle =
                            (i as f32 - 1. + step as f32 / 8.) * std::f32::consts::FRAC_PI_2;
                        points.push(center + Vec2::angled(angle) * 7.5);
                    }
                }
                points.push(points[0]);
                let border = white(if resp.hovered() { 71 } else { 36 });
                ui.painter()
                    .extend(Shape::dashed_line(&points, (1., border), 3., 2.));
                center_text(
                    ui.painter(),
                    b.center(),
                    t("addLinkedBtn"),
                    11.5,
                    false,
                    158,
                );
                if resp.clicked() {
                    self.map_folder()
                }
                if top {
                    pos.x += 160.
                } else {
                    pos.y += 42.
                }
            }
            let extent = if top {
                vec2(pos.x - start.x, body.height() - 2.)
            } else {
                vec2(body.width(), pos.y - start.y + 8.)
            };
            ui.allocate_space(extent);
        });
        self.hover = over;
        if !ui.input(|i| i.pointer.any_down()) {
            self.drag_tag = None;
        }
        p.rect_filled(
            rect(x + 1., foot, r.width() - 2., r.bottom() - foot - 1.),
            CornerRadius {
                sw: 15,
                se: 15,
                ..Default::default()
            },
            colors.sidebar,
        );
        p.hline(x + 1.0..=right - 1., foot, (1., white(20)));
        let a = rect(
            x + 11.,
            foot + if top { 7. } else { 10. },
            if top { 215. } else { 185. },
            26.,
        );
        let open = hit(ui, a, "vault");
        panel(&p, a, 8, white(if open.hovered() { 24 } else { 9 }), 20);
        self.icons
            .paint(&p, "folder", a.left_center() + vec2(15., 0.), 13., 184);
        left_text(
            &p.with_clip_rect(a.shrink(4.)),
            a.left_center() + vec2(28., 0.),
            leaf(&self.library.root),
            11.,
            false,
            184,
        );
        if open.clicked() {
            self.open_root()
        }
        let b = rect(a.right() + 6., a.top(), 50., 26.);
        if button(ui, b, "dir", &t("changeDir"), false) {
            self.change_root()
        }
        let a = if top {
            rect(right - 254., foot + 7., 132., 27.)
        } else {
            rect(x + 14., foot + 48., 128., 35.)
        };
        let b = rect(a.right() + 6., a.top(), 103., a.height());
        for (k, q, ic, txt) in [
            (0, a, "desktop", "organizeDesktop"),
            (1, b, "plus", "addFiles"),
        ] {
            let res = hit(ui, q, ("foot", k));
            let down = button_pressed(&res);
            let tint = if down {
                255
            } else if k == 0 {
                240
            } else {
                200
            };
            panel(
                &p,
                q,
                9,
                if down {
                    gray(72)
                } else if res.hovered() {
                    gray(53)
                } else if k == 0 {
                    gray(43)
                } else {
                    white(13)
                },
                if down {
                    102
                } else if k == 0 {
                    36
                } else {
                    26
                },
            );
            let label = t(txt);
            let width = p
                .layout_no_wrap(label.clone(), font(12., false), gray(240))
                .size()
                .x;
            self.icons
                .paint(&p, ic, q.center() - vec2((width + 6.) * 0.5, 0.), 13., tint);
            center_text(
                &p.with_clip_rect(q),
                q.center() + vec2(9.5, 0.),
                label,
                12.,
                false,
                tint,
            );
            if button_activated(&res) {
                if k == 0 {
                    self.organize_dialog()
                } else {
                    self.add_files(None)
                }
            }
        }
    }
}

#[cfg(test)]
mod count_tests {
    use super::*;

    fn samples(n: usize, tags: usize) -> Vec<Item> {
        (0..n)
            .map(|i| Item {
                tag: if i % 13 == 0 {
                    String::new()
                } else {
                    format!("资料{}", i % tags)
                },
                ..Item::default()
            })
            .collect()
    }

    #[test]
    fn counts_follow_reclassification_and_removal_including_untagged() {
        let mut items = samples(300, 8);
        for step in 0..3 {
            if step == 1 {
                items[2].tag.clear();
                items[4].tag = "新标签".into();
            }
            if step == 2 {
                items.truncate(10);
            }
            let counts = count_tags(&items);
            assert_eq!(counts.values().sum::<usize>(), items.len());
            for (name, n) in counts {
                assert_eq!(n, items.iter().filter(|i| i.tag == name).count());
            }
        }
        assert!(count_tags(&[]).is_empty());
    }

    #[test]
    #[ignore = "generated tag count benchmark"]
    fn bench_drawer_counts() {
        use std::hint::black_box;
        for (n, tags) in [(300, 8), (1000, 50), (5000, 100)] {
            let items = samples(n, tags);
            let names: Vec<_> = (0..tags)
                .map(|i| format!("资料{i}"))
                .chain(std::iter::once(String::new()))
                .collect();
            let old = || {
                names
                    .iter()
                    .map(|s| items.iter().filter(|i| i.tag == *s).count())
                    .collect::<Vec<_>>()
            };
            let read = |counts: &HashMap<String, usize>| {
                names
                    .iter()
                    .map(|s| counts.get(s).copied().unwrap_or(0))
                    .collect::<Vec<_>>()
            };
            let cached = count_tags(&items);
            assert_eq!(old(), read(&cached));
            let measure = |f: &dyn Fn() -> Vec<usize>| {
                let mut ns = [0; 31];
                for n in &mut ns {
                    let start = Instant::now();
                    black_box(f());
                    *n = start.elapsed().as_nanos();
                }
                ns.sort_unstable();
                ns[15]
            };
            println!(
                "{n} items, {tags} tags + untagged. old_ns={} one_pass_ns={} cached_ns={}",
                measure(&old),
                measure(&|| read(&count_tags(&items))),
                measure(&|| read(&cached))
            );
        }
    }
}
