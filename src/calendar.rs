//! Calendar and local reminders. All geometry is in logical points.
use crate::skin::{
    center_text, font, hit, left_text, rect as box_at, right_text, text_width, tr, white,
};
use chrono::{Datelike, Local, Months, NaiveDate, NaiveDateTime, NaiveTime, TimeDelta};
use eframe::egui::{
    self, pos2, vec2, Align2, Color32 as C, Pos2, Rect, Response, ScrollArea, Sense, Stroke,
    StrokeKind, TextEdit, Ui, UiBuilder,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    time::Duration,
};
use tyme4rs::tyme::{solar::SolarDay, Culture};

#[derive(Clone, Serialize, Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
struct Todo {
    id: u64,
    date: String,
    text: String,
    remind_time: String,
    done: bool,
    notified: bool,
}

impl Todo {
    fn due(&self, date: &str, time: &str) -> bool {
        !self.done
            && !self.notified
            && self.date == date
            && !self.remind_time.is_empty()
            && self.remind_time.as_str() <= time
    }

    fn snooze(&mut self, now: NaiveDateTime) {
        let target = now + TimeDelta::minutes(10);
        self.date = target.date().to_string();
        self.remind_time = target.format("%H:%M").to_string();
        self.done = false;
        self.notified = false;
    }
}

fn parse_time(input: &str) -> Option<String> {
    let time = input.trim().replace('：', ":");
    if time.is_empty() {
        return Some(String::new());
    }
    let fmt = if time.len() == 4 && !time.contains(':') {
        "%H%M"
    } else {
        "%H:%M"
    };
    NaiveTime::parse_from_str(&time, fmt)
        .ok()
        .map(|s| s.format("%H:%M").to_string())
}

struct Day {
    date: NaiveDate,
    key: String,
    short: String,
    full: String,
    festival: bool,
    holiday: Option<String>,
}

impl Day {
    fn new(date: NaiveDate) -> Self {
        let solar = SolarDay::from_ymd(
            date.year() as isize,
            date.month() as usize,
            date.day() as usize,
        );
        let lunar = solar.get_lunar_day();
        let month = lunar.get_lunar_month();
        let term = solar.get_term_day();
        let festival = match (month.get_month_value(), lunar.get_day()) {
            (1, 1) => "春节",
            (1, 15) => "元宵",
            (5, 5) => "端午",
            (7, 7) => "七夕",
            (7, 15) => "中元",
            (8, 15) => "中秋",
            (9, 9) => "重阳",
            (12, 8) => "腊八",
            _ => match (date.month(), date.day()) {
                (1, 1) => "元旦",
                (2, 14) => "情人节",
                (3, 8) => "妇女节",
                (5, 1) => "劳动节",
                (5, 4) => "青年节",
                (6, 1) => "儿童节",
                (9, 10) => "教师节",
                (10, 1) => "国庆",
                (12, 25) => "圣诞",
                _ => "",
            },
        };
        let term = if term.get_day_index() == 0 {
            term.get_solar_term().get_name()
        } else {
            String::new()
        };
        let mut full = format!("农历{}{}", month.get_name(), lunar.get_name());
        for extra in [festival, term.as_str()] {
            if !extra.is_empty() {
                full.push_str(" · ");
                full.push_str(extra);
            }
        }
        let short = if !festival.is_empty() {
            festival.to_owned()
        } else if term == "清明" {
            // Keep solar terms in the tooltip. Qingming is also a named festival.
            term.clone()
        } else if lunar.get_day() == 1 {
            month.get_name()
        } else {
            lunar.get_name()
        };
        let holiday = solar.get_legal_holiday().map(|h| {
            format!(
                "{} · {}",
                h.get_name(),
                if h.is_work() {
                    "调休上班"
                } else {
                    "放假"
                }
            )
        });
        Self {
            date,
            key: date.to_string(),
            short,
            full,
            festival: !festival.is_empty() || term == "清明",
            holiday,
        }
    }
}

fn month_grid(first: NaiveDate) -> Vec<Day> {
    let start = first - TimeDelta::days(first.weekday().num_days_from_monday() as i64);
    (0..42)
        .map(|i| Day::new(start + TimeDelta::days(i)))
        .collect()
}

pub struct Calendar {
    file: PathBuf,
    snapshot: crate::library::JsonSnapshot,
    todos: Vec<Todo>,
    view: NaiveDate,
    selected: Day,
    grid: Vec<Day>,
    language: String,
    draft: String,
    time: String,
    error: String,
    read_only: bool,
    queue: VecDeque<Todo>,
    shown: Option<(u64, f64)>,
    last_check: Option<NaiveDateTime>,
    demo_mode: bool,
}

impl Calendar {
    pub fn load(dir: &Path) -> Self {
        let file = dir.join("calendar.json");
        let today = Local::now().date_naive();
        let view = today.with_day(1).unwrap();
        let mut error = String::new();
        let (todos, snapshot) = match crate::library::JsonSnapshot::load(&file) {
            Ok(loaded) => loaded,
            Err(e) => {
                if e.kind() != std::io::ErrorKind::NotFound {
                    error = format!("日历数据读取失败，已保留原文件：{e}");
                }
                Default::default()
            }
        };
        Self {
            file,
            snapshot,
            todos,
            view,
            selected: Day::new(today),
            grid: Vec::new(),
            language: "zh-CN".into(),
            draft: String::new(),
            time: String::new(),
            read_only: !error.is_empty(),
            error,
            queue: VecDeque::new(),
            shown: None,
            last_check: None,
            demo_mode: false,
        }
    }

    pub fn set_language(&mut self, lang: &str) {
        if self.language != lang {
            self.language = lang.into();
        }
    }

    fn save(&mut self) -> bool {
        if self.read_only || self.demo_mode {
            return self.demo_mode;
        }
        self.error = serde_json::to_vec_pretty(&self.todos)
            .map_err(std::io::Error::from)
            .and_then(|json| self.snapshot.save(&self.file, json))
            .err()
            .map(|e| format!("日历未保存：{e}"))
            .unwrap_or_default();
        self.error.is_empty()
    }

    // Only commit an edit to the running calendar once its atomic write succeeded.
    fn edit(&mut self, change: impl FnOnce(&mut Self)) -> bool {
        let before = self.todos.clone();
        change(self);
        if self.save() {
            true
        } else {
            self.todos = before;
            false
        }
    }

    fn add_draft(&mut self, time: String) {
        if self.edit(|cal| cal.add(cal.selected.key.clone(), cal.draft.trim().to_owned(), time)) {
            self.draft.clear();
            self.time.clear();
        }
    }

    fn respond(&mut self, id: u64, now: NaiveDateTime, done: bool, snooze: bool) -> bool {
        if id != 0
            && !self.edit(|cal| {
                if let Some(t) = cal.todos.iter_mut().find(|t| t.id == id) {
                    t.notified = true;
                    if done {
                        t.done = true;
                    }
                    if snooze {
                        t.snooze(now);
                    }
                }
            })
        {
            return false;
        }
        self.queue.retain(|t| t.id != id);
        self.shown = None;
        true
    }

    pub fn today_pending(&self) -> usize {
        let today = Local::now().date_naive().to_string();
        self.todos
            .iter()
            .filter(|t| t.date == today && !t.done)
            .count()
    }

    fn add(&mut self, date: String, text: String, time: String) {
        let id = self
            .todos
            .iter()
            .map(|t| t.id)
            .max()
            .unwrap_or(0)
            .saturating_add(1);
        self.todos.push(Todo {
            id,
            date,
            text,
            remind_time: time,
            done: false,
            notified: false,
        });
    }

    pub fn demo(&mut self) {
        self.demo_mode = true;
        self.todos.clear();
        self.queue.clear();
        let today = Local::now().date_naive();
        self.select(today);
        for (day, text, time, done) in [
            (today, "整理本周开源项目更新日志与演示截图", "10:30", true),
            (today, "与团队同步新版桌面收纳交互细节", "15:00", false),
            (today, "回复 GitHub 社区用户反馈与建议", "18:30", false),
        ] {
            self.add(day.to_string(), text.into(), time.into());
            let t = self.todos.last_mut().unwrap();
            t.done = done;
            t.notified = true;
        }
    }

    pub(super) fn cancel_test(&mut self) {
        self.queue.retain(|t| t.id != 0);
        if self.shown.is_some_and(|(id, _)| id == 0) {
            self.shown = None;
        }
    }

    pub fn test_reminder(&mut self) {
        let now = Local::now();
        self.queue.retain(|t| t.id != 0);
        self.queue.push_front(Todo {
            id: 0,
            date: now.date_naive().to_string(),
            text: tr("这是一条桌面提醒测试，到点后会自动弹出并伴随轻柔提示音"),
            remind_time: now.format("%H:%M").to_string(),
            done: false,
            notified: true,
        });
        self.shown = None;
    }

    fn select(&mut self, d: NaiveDate) {
        self.view = d.with_day(1).unwrap();
        self.selected = Day::new(d);
    }

    fn enqueue_due(&mut self, now: NaiveDateTime) {
        let date = now.date().to_string();
        let time = now.format("%H:%M").to_string();
        let start = self.last_check.map(|last| last.date().to_string());
        let first = self.queue.len();
        for todo in &self.todos {
            // Cover all intervening days in one pass. A fresh launch has no start date.
            let missed = start
                .as_ref()
                .is_some_and(|s| &todo.date >= s && todo.date < date)
                && todo.due(&todo.date, "23:59");
            if (missed || todo.due(&date, &time)) && !self.queue.iter().any(|q| q.id == todo.id) {
                self.queue.push_back(todo.clone());
            }
        }
        if self.queue.len() > first + 1 {
            self.queue.make_contiguous()[first..]
                .sort_by(|a, b| (&a.date, &a.remind_time).cmp(&(&b.date, &b.remind_time)));
        }
    }

    pub fn ui(&mut self, parent: &mut Ui, rect: Rect) -> bool {
        let mut child = parent.new_child(UiBuilder::new().id_salt("calendar").max_rect(rect));
        let ui = &mut child;
        ui.set_clip_rect(parent.clip_rect().intersect(rect));
        if rect.height() < 460. {
            // Very short top-docked bubbles still need to expose all six weeks and the editor.
            return ScrollArea::vertical()
                .id_salt("calendar-short")
                .show(ui, |ui| {
                    let (bounds, _) =
                        ui.allocate_exact_size(vec2(ui.available_width(), 600.), Sense::hover());
                    self.contents(ui, bounds)
                })
                .inner;
        }
        self.contents(ui, rect)
    }

    fn contents(&mut self, ui: &mut Ui, rect: Rect) -> bool {
        let today = Local::now().date_naive();
        let zh = self.language.starts_with("zh") || self.language == "auto";
        let (x, y, w, h) = (rect.left(), rect.top(), rect.width(), rect.height());
        let badge = box_at(x + 16., y + 17.5, 17., 17.);
        panel(ui, badge, 5, white(28), white(56));
        center_text(
            ui.painter(),
            badge.center(),
            today.day().to_string(),
            9.5,
            true,
            244,
        );
        let title = left_text(
            ui.painter(),
            pos2(x + 42., y + 26.),
            tr("万年历"),
            14.,
            true,
            243,
        );
        let right = rect.right() - 16.;
        let close = button(
            ui,
            "close-calendar",
            box_at(right - 29., y + 13., 29., 26.),
            "✕",
        )
        .clicked();
        let today_label = tr("今天");
        let test_label = tr("测试提醒");
        let today_width = text_width(ui, &today_label, 11.5) + 20.;
        let test_width = text_width(ui, &test_label, 11.5) + 20.;
        let tx = right - 34. - today_width;
        if button(
            ui,
            "calendar-today",
            box_at(tx, y + 13., today_width, 26.),
            &today_label,
        )
        .clicked()
        {
            self.select(today);
        }
        if button(
            ui,
            "calendar-test",
            box_at(tx - test_width - 5., y + 13., test_width, 26.),
            &test_label,
        )
        .clicked()
        {
            self.test_reminder();
        }
        if zh
            && title.right() + 12. + text_width(ui, &self.selected.full, 11.5)
                < tx - test_width - 5.
        {
            left_text(
                ui.painter(),
                pos2(title.right() + 9., y + 26.),
                &self.selected.full,
                11.5,
                true,
                158,
            );
        }
        divider(ui, rect, y + 52.);
        let left = x + 18.;
        let content_w = w - 36.;
        let nav_y = y + 65.5;
        if button(ui, "cal-prev", box_at(left, nav_y, 26., 26.), "‹").clicked()
            && self.view.year() >= 1900
        {
            self.view = self.view - Months::new(1);
        }
        let suffix = zh || self.language == "ja";
        let yr = dropdown(
            ui,
            "cal-year",
            box_at(left + 32., nav_y, 78., 26.),
            self.view.year(),
            1950..=2060,
            if suffix { "年" } else { "" },
        );
        let mo = dropdown(
            ui,
            "cal-month",
            box_at(left + 116., nav_y, 64., 26.),
            self.view.month() as i32,
            1..=12,
            if suffix { "月" } else { "" },
        );
        self.view = NaiveDate::from_ymd_opt(yr, mo as u32, 1).unwrap();
        if button(ui, "cal-next", box_at(left + 186., nav_y, 26., 26.), "›").clicked()
            && self.view.year() <= 2100
        {
            self.view = self.view + Months::new(1);
        }
        right_text(
            ui.painter(),
            pos2(rect.right() - 18., nav_y + 13.),
            &self.selected.key,
            11.5,
            false,
            158,
        );
        if self.grid.get(7).is_none_or(|d| {
            d.date.month() != self.view.month() || d.date.year() != self.view.year()
        }) {
            self.grid = month_grid(self.view);
        }
        let weekdays = match self.language.as_str() {
            "en" => ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"],
            "ja" => ["月", "火", "水", "木", "金", "土", "日"],
            "ko" => ["월", "화", "수", "목", "금", "토", "일"],
            "de" => ["Mo", "Di", "Mi", "Do", "Fr", "Sa", "So"],
            "es" => ["Lun", "Mar", "Mié", "Jue", "Vie", "Sáb", "Dom"],
            _ => ["一", "二", "三", "四", "五", "六", "日"],
        };
        let cw = (content_w - 30.) / 7.;
        let ch = ((h - 306.) / 6.).clamp(26., 48.);
        let mut pick = None;
        for (i, d) in self.grid.iter().enumerate() {
            let col = i % 7;
            let cell = box_at(
                left + col as f32 * (cw + 5.),
                y + 126. + (i / 7) as f32 * (ch + 5.),
                cw,
                ch,
            );
            if i < 7 {
                center_text(
                    ui.painter(),
                    pos2(cell.center().x, y + 109.),
                    weekdays[i],
                    11.,
                    false,
                    if i >= 5 { 164 } else { 132 },
                );
            }
            let resp = hit(ui, cell, ("day", &d.key));
            if resp.clicked() {
                pick = Some(d.date);
            }
            let selected = d.date == self.selected.date;
            let is_today = d.date == today;
            let opacity = if d.date.month() == self.view.month() {
                1.
            } else {
                0.34
            };
            let (bg, edge) = if selected {
                (41, 158)
            } else if is_today {
                (15, 92)
            } else if resp.hovered() {
                (20, 41)
            } else {
                (5, 0)
            };
            if selected {
                shadow(ui, cell, 9, 4, 14, 97);
            }
            panel(
                ui,
                cell,
                9,
                white(bg).gamma_multiply(opacity),
                white(edge).gamma_multiply(opacity),
            );
            let lunar = zh && ch >= 32.;
            let c = cell.center();
            ui.painter().text(
                c - vec2(0., if lunar { 6.8 } else { 1. }),
                Align2::CENTER_CENTER,
                d.date.day(),
                font(13.5, is_today),
                C::from_gray(if is_today { 255 } else { 232 }).gamma_multiply(opacity),
            );
            if lunar {
                let color = if selected {
                    C::from_gray(212)
                } else if d.festival {
                    C::from_rgb(230, 193, 122)
                } else {
                    C::from_gray(136)
                };
                ui.painter().text(
                    c + vec2(0., 7.7),
                    Align2::CENTER_CENTER,
                    &d.short,
                    font(9.5, false),
                    color.gamma_multiply(opacity),
                );
            }
            if zh {
                resp.on_hover_text(match &d.holiday {
                    Some(s) => format!("{} · {}", d.full, s),
                    None => d.full.clone(),
                });
            }
            let mut pending = false;
            let mut scheduled = false;
            let mut has = false;
            for t in self.todos.iter().filter(|t| t.date == d.key) {
                has = true;
                pending |= !t.done;
                scheduled |= !t.done && !t.remind_time.is_empty();
            }
            if has {
                let dx = if scheduled { 3.5 } else { 0. };
                let dy = cell.bottom() - if ch < 40. { 3. } else { 5. };
                if scheduled {
                    ui.painter().circle_filled(
                        pos2(c.x - dx, dy),
                        2.,
                        C::from_rgb(245, 158, 11).gamma_multiply(opacity),
                    );
                }
                ui.painter().circle_filled(
                    pos2(c.x + dx, dy),
                    2.,
                    C::from_gray(if pending { 242 } else { 102 }).gamma_multiply(opacity),
                );
            }
        }
        if let Some(d) = pick {
            self.select(d);
        }
        let split = y + 164. + 6. * ch;
        divider(ui, rect, split);
        self.tasks(
            ui,
            Rect::from_min_max(pos2(left, split + 12.), rect.max - vec2(18., 14.)),
        );
        close
    }

    fn tasks(&mut self, ui: &mut Ui, rect: Rect) {
        let (x, y, w) = (rect.left(), rect.top(), rect.width());
        let day = &self.selected.key;
        let title = left_text(
            ui.painter(),
            pos2(x, y + 9.),
            format!("{day} · {}", tr("当天待办与提醒")),
            13.,
            true,
            240,
        );
        let rows: Vec<_> = self.todos.iter().filter(|t| t.date == *day).collect();
        if !self.error.is_empty() {
            let clip = Rect::from_min_max(pos2(title.right() + 8., y), pos2(rect.right(), y + 18.));
            ui.painter().with_clip_rect(clip).text(
                clip.left_center(),
                Align2::LEFT_CENTER,
                &self.error,
                font(11., false),
                C::LIGHT_RED,
            );
            ui.interact(clip, ui.id().with("cal-error"), Sense::hover())
                .on_hover_text(&self.error);
        } else if !rows.is_empty() {
            right_text(
                ui.painter(),
                pos2(rect.right(), y + 9.),
                format!(
                    "{} / {}",
                    rows.iter().filter(|t| t.done).count(),
                    rows.len()
                ),
                11.,
                false,
                140,
            );
        }
        let add_text = tr("添加");
        let add_w = text_width(ui, &add_text, 12.) + 30.;
        let time_text = tr("提醒");
        let time_w = text_width(ui, &time_text, 11.) + 100.;
        let input = box_at(x, y + 28., w - add_w - time_w - 14., 32.);
        let clock = box_at(input.right() + 7., input.top(), time_w, 32.);
        let submit = box_at(clock.right() + 7., input.top(), add_w, 32.);
        let draft_id = ui.id().with("cal-task");
        let focused = ui.memory(|m| m.has_focus(draft_id));
        panel(
            ui,
            input,
            8,
            white(if focused { 19 } else { 11 }),
            white(if focused { 92 } else { 33 }),
        );
        let edit = ui.put(
            input.shrink2(vec2(11., 2.)),
            TextEdit::singleline(&mut self.draft)
                .id(draft_id)
                .font(font(12.5, false))
                .margin(0)
                .frame(false)
                .text_color(C::from_gray(242))
                .hint_text(tr("输入待办事项，按回车添加..."))
                .vertical_align(egui::Align::Center),
        );
        let valid = parse_time(&self.time);
        panel(
            ui,
            clock,
            8,
            white(10),
            if valid.is_some() {
                white(31)
            } else {
                C::LIGHT_RED
            },
        );
        let hint = left_text(
            ui.painter(),
            clock.left_center() + vec2(9., 0.),
            time_text,
            11.,
            false,
            166,
        );
        let time_edit = ui.put(
            box_at(hint.right() + 5., clock.top() + 2., 51., 28.),
            TextEdit::singleline(&mut self.time)
                .id_salt("cal-time")
                .char_limit(5)
                .hint_text("--:--")
                .font(font(12., false))
                .text_color(C::from_gray(235))
                .margin(0)
                .frame(false)
                .vertical_align(egui::Align::Center),
        );
        let timer = hit(
            ui,
            box_at(clock.right() - 29., clock.top() + 3., 25., 26.),
            "time-select",
        );
        clock_icon(ui, timer.rect.center(), 4.8, C::from_gray(238));
        let id = timer.id.with("popup");
        if timer.clicked() {
            ui.memory_mut(|m| m.toggle_popup(id));
        }
        egui::popup_above_or_below_widget(
            ui,
            id,
            &timer,
            egui::AboveOrBelow::Above,
            egui::PopupCloseBehavior::CloseOnClickOutside,
            |ui| {
                let cur = parse_time(&self.time)
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| Local::now().format("%H:%M").to_string());
                let mut hour = cur[..2].parse::<u32>().unwrap_or(0);
                let mut minute = cur[3..].parse::<u32>().unwrap_or(0);
                ui.horizontal(|ui| {
                    for (index, (val, count)) in
                        [(&mut hour, 24), (&mut minute, 60)].into_iter().enumerate()
                    {
                        ScrollArea::vertical()
                            .id_salt(("time", index))
                            .max_height(160.)
                            .max_width(46.)
                            .show(ui, |ui| {
                                for n in 0..count {
                                    let r = ui.selectable_label(n == *val, format!("{n:02}"));
                                    if r.clicked() {
                                        *val = n;
                                        self.time = if index == 0 {
                                            format!("{n:02}:{}", &cur[3..])
                                        } else {
                                            format!("{}:{n:02}", &cur[..2])
                                        };
                                    }
                                }
                            });
                    }
                });
                ui.horizontal(|ui| {
                    if ui.button("清除").clicked() {
                        self.time.clear();
                        ui.memory_mut(|m| m.close_popup());
                    }
                    if ui.button("确定").clicked() {
                        self.time = format!("{hour:02}:{minute:02}");
                        ui.memory_mut(|m| m.close_popup());
                    }
                });
            },
        );
        let add = hit(ui, submit, "cal-submit");
        panel(
            ui,
            submit,
            8,
            white(if add.hovered() { 56 } else { 33 }),
            white(61),
        );
        center_text(ui.painter(), submit.center(), add_text, 12., false, 255);
        let enter = (edit.lost_focus() || time_edit.lost_focus())
            && ui.input(|i| i.key_pressed(egui::Key::Enter));
        let mut action = None;
        let list = Rect::from_min_max(pos2(x, y + 70.), rect.max);
        if rows.is_empty() {
            let galley = ui.painter().layout(
                tr("这一天还没有待办，在上方输入内容即可添加（可选设定时提醒）"),
                font(12., false),
                C::from_gray(119),
                list.width() - 16.,
            );
            ui.painter().galley(
                list.center() - galley.size() * 0.5,
                galley,
                C::from_gray(119),
            );
        } else {
            let mut list_ui = ui.new_child(
                UiBuilder::new()
                    .id_salt(("todos", day))
                    .max_rect(list)
                    .layout(egui::Layout::top_down(egui::Align::Min)),
            );
            list_ui.set_clip_rect(ui.clip_rect().intersect(list));
            ScrollArea::vertical()
                .id_salt("todo-scroll")
                .show(&mut list_ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 6.;
                    for task in rows {
                        let width = ui.available_width() - 2.;
                        let fade = if task.done { 0.58 } else { 1. };
                        let fg = if task.done {
                            C::from_gray(140).gamma_multiply(fade)
                        } else {
                            C::from_gray(239)
                        };
                        let timed = !task.remind_time.is_empty();
                        let galley = ui.painter().layout(
                            task.text.clone(),
                            font(12.5, false),
                            fg,
                            width - if timed { 149. } else { 86. },
                        );
                        let size = galley.size();
                        let (r, response) = ui.allocate_exact_size(
                            vec2(width, (size.y + 18.).max(40.)),
                            Sense::hover(),
                        );
                        if !ui.is_rect_visible(r) {
                            continue;
                        }
                        panel(
                            ui,
                            r,
                            9,
                            white(if response.hovered() { 17 } else { 9 }).gamma_multiply(fade),
                            white(if response.hovered() { 36 } else { 19 }).gamma_multiply(fade),
                        );
                        let cb =
                            Rect::from_center_size(r.left_center() + vec2(22., 0.), vec2(20., 20.));
                        let done = hit(ui, cb, ("check", task.id));
                        if task.done {
                            panel(
                                ui,
                                cb,
                                6,
                                C::from_gray(240).gamma_multiply(fade),
                                C::TRANSPARENT,
                            );
                            check(ui, cb.center(), C::from_gray(20));
                        } else {
                            ui.painter().rect_stroke(
                                cb,
                                6,
                                Stroke::new(1.5_f32, white(if done.hovered() { 184 } else { 87 })),
                                StrokeKind::Inside,
                            );
                        }
                        if done.clicked() {
                            action = Some((task.id, false));
                        }
                        let p = r.left_center() + vec2(42., -size.y * 0.5);
                        if task.done {
                            for line in &galley.rows {
                                ui.painter().line_segment(
                                    [
                                        p + line.rect.left_center().to_vec2(),
                                        p + line.rect.right_center().to_vec2(),
                                    ],
                                    Stroke::new(1_f32, fg),
                                );
                            }
                        }
                        ui.painter().galley(p, galley, fg);
                        if timed {
                            let pill = Rect::from_center_size(
                                r.right_center() - vec2(71., 0.),
                                vec2(54., 19.),
                            );
                            let (bg, line, fg) = if task.done {
                                (white(7), white(15), C::from_gray(75))
                            } else {
                                (
                                    C::from_rgba_unmultiplied(245, 158, 11, 36),
                                    C::from_rgba_unmultiplied(245, 158, 11, 87),
                                    C::from_rgb(251, 191, 36),
                                )
                            };
                            panel(ui, pill, 10, bg, line);
                            clock_icon(ui, pill.left_center() + vec2(12., 0.), 3.4, fg);
                            ui.painter().text(
                                pill.center() + vec2(6., 0.),
                                Align2::CENTER_CENTER,
                                &task.remind_time,
                                font(10.5, false),
                                fg,
                            );
                        }
                        let del = hit(
                            ui,
                            Rect::from_center_size(
                                r.right_center() - vec2(22., 0.),
                                vec2(22., 22.),
                            ),
                            ("del", task.id),
                        );
                        cross(
                            ui,
                            del.rect.center(),
                            if del.hovered() {
                                C::LIGHT_RED
                            } else {
                                C::from_gray(96).gamma_multiply(fade)
                            },
                        );
                        if del.clicked() {
                            action = Some((task.id, true));
                        }
                    }
                });
        }
        if self.read_only {
            return;
        }
        if let Some((id, delete)) = action {
            if self.edit(|cal| {
                if delete {
                    cal.todos.retain(|t| t.id != id);
                } else if let Some(t) = cal.todos.iter_mut().find(|t| t.id == id) {
                    t.done = !t.done;
                }
            }) {
                self.queue.retain(|t| t.id != id);
            }
        }
        if (enter || add.clicked()) && !self.draft.trim().is_empty() {
            if let Some(time) = parse_time(&self.time) {
                self.add_draft(time);
                edit.request_focus();
            } else {
                self.error = "请使用 24 小时制 HH:MM".into();
                time_edit.request_focus();
            }
        }
    }

    fn poll_reminder(&mut self, now: NaiveDateTime, modal: bool) -> Option<&Todo> {
        if self.last_check.is_none_or(|last| {
            now < last || now - last >= TimeDelta::seconds(10) || last.date() != now.date()
        }) {
            self.enqueue_due(now);
            self.last_check = Some(now);
        }
        // Only the explicit reminder test should appear over Settings.
        self.queue.front().filter(|todo| !modal || todo.id == 0)
    }

    pub fn reminder(&mut self, ui: &mut Ui, screen: Rect, modal: bool) -> Option<(Rect, bool)> {
        let now = Local::now().naive_local();
        ui.ctx().request_repaint_after(Duration::from_secs(10));
        let todo = self.poll_reminder(now, modal)?.clone();
        let stamp = ui.input(|i| i.time);
        if self.shown.map(|s| s.0) != Some(todo.id) {
            self.shown = Some((todo.id, stamp));
            chime();
        }
        let ease = 1. - (1. - ((stamp - self.shown?.1) / 0.24).clamp(0., 1.) as f32).powi(4);
        if ease < 1. {
            ui.ctx().request_repaint();
        }
        let area = box_at(
            screen.right() - 390.,
            screen.bottom() - 170. + 14. * (1. - ease),
            368.,
            148.,
        );
        let mut child = ui.new_child(UiBuilder::new().id_salt("alert").max_rect(area));
        let ui = &mut child;
        ui.set_opacity(ease);
        shadow(ui, area, 14, 12, 32, 142);
        panel(
            ui,
            area,
            14,
            C::from_rgba_unmultiplied(24, 24, 25, 245),
            white(36),
        );
        let (x, y) = (area.left() + 15., area.top() + 13.);
        let bell = box_at(x, y, 22., 22.);
        panel(ui, bell, 6, white(23), white(31));
        let color = C::from_rgb(250, 204, 21);
        let pts = [
            (-5., 3.),
            (-3.5, 1.),
            (-3.5, -2.),
            (-2.7, -4.),
            (0., -5.),
            (2.7, -4.),
            (3.5, -2.),
            (3.5, 1.),
            (5., 3.),
            (-5., 3.),
        ];
        ui.painter().add(egui::Shape::line(
            pts.map(|(dx, dy)| bell.center() + vec2(dx, dy)).to_vec(),
            Stroke::new(1.3_f32, color),
        ));
        ui.painter()
            .circle_filled(bell.center() + vec2(0., 5.), 1., color);
        let title = left_text(
            ui.painter(),
            pos2(x + 29., y + 11.),
            tr("Tuck In · 日程提醒"),
            12.,
            true,
            229,
        );
        let pill = box_at(title.right() + 7., y + 2., 50., 18.);
        panel(
            ui,
            pill,
            9,
            C::from_rgba_unmultiplied(250, 204, 21, 36),
            C::from_rgba_unmultiplied(250, 204, 21, 71),
        );
        ui.painter().text(
            pill.center(),
            Align2::CENTER_CENTER,
            &todo.remind_time,
            font(11., true),
            C::from_rgb(253, 230, 138),
        );
        let dismiss = hit(ui, box_at(x + 316., y, 22., 22.), "dismiss");
        cross(
            ui,
            dismiss.rect.center(),
            white(if dismiss.hovered() { 255 } else { 143 }),
        );
        if self.queue.len() > 1 {
            right_text(
                ui.painter(),
                pos2(x + 310., y + 11.),
                tr("还有 {n} 条").replace("{n}", &(self.queue.len() - 1).to_string()),
                10.5,
                false,
                167,
            );
        }
        let body = box_at(x, y + 31., 338., 40.);
        let galley =
            ui.painter()
                .layout(todo.text.clone(), font(14., true), C::WHITE, body.width());
        ui.painter()
            .with_clip_rect(body)
            .galley(body.min, galley, C::WHITE);
        ui.interact(body, ui.id().with("alert-body"), Sense::hover())
            .on_hover_text(&todo.text);
        left_text(ui.painter(), pos2(x, y + 76.), &todo.date, 11., false, 135);
        if self.error.starts_with("日历未保存") {
            let label = ui.painter().text(
                pos2(x + 338., y + 76.),
                Align2::RIGHT_CENTER,
                "未保存，请重试",
                font(11., true),
                C::LIGHT_RED,
            );
            ui.interact(label, ui.id().with("alert-error"), Sense::hover())
                .on_hover_text(&self.error);
        }
        let done = hit(ui, box_at(x, y + 94., 88., 28.), "complete");
        panel(
            ui,
            done.rect,
            7,
            C::from_rgba_unmultiplied(34, 197, 94, if done.hovered() { 71 } else { 46 }),
            C::from_rgba_unmultiplied(34, 197, 94, 107),
        );
        let green = C::from_rgb(134, 239, 172);
        check(ui, done.rect.left_center() + vec2(14., 0.), green);
        ui.painter().text(
            done.rect.center() + vec2(6., 0.),
            Align2::CENTER_CENTER,
            tr("✓ 已完成").trim_start_matches('✓').trim(),
            font(12., false),
            green,
        );
        let snooze = button(
            ui,
            "snooze",
            box_at(x + 95., y + 94., 115., 28.),
            &tr("推迟 10 分钟"),
        );
        let open = button(
            ui,
            "calendar",
            box_at(x + 242., y + 94., 96., 28.),
            &tr("查看日历"),
        )
        .clicked();
        if done.clicked() || snooze.clicked() || open || dismiss.clicked() {
            if !self.respond(todo.id, now, done.clicked(), snooze.clicked()) {
                return Some((area, false));
            }
            if open {
                if let Ok(date) = todo.date.parse() {
                    self.select(date);
                }
            }
        }
        Some((area, open))
    }
}

fn panel(ui: &Ui, rect: Rect, round: u8, fill: C, edge: C) {
    ui.painter().rect(
        rect,
        round,
        fill,
        Stroke::new(1_f32, edge),
        StrokeKind::Inside,
    );
}
fn shadow(ui: &Ui, rect: Rect, round: u8, y: i8, blur: u8, alpha: u8) {
    ui.painter().add(
        egui::epaint::Shadow {
            offset: [0, y],
            blur,
            spread: 0,
            color: C::from_black_alpha(alpha),
        }
        .as_shape(rect, round),
    );
}
fn divider(ui: &Ui, rect: Rect, y: f32) {
    ui.painter()
        .hline(rect.x_range(), y, Stroke::new(1_f32, white(20)));
}
fn cross(ui: &Ui, pos: Pos2, color: C) {
    for dy in [-4., 4.] {
        let delta = vec2(4., dy);
        ui.painter()
            .line_segment([pos - delta, pos + delta], Stroke::new(1_f32, color));
    }
}
fn check(ui: &Ui, p: Pos2, color: C) {
    ui.painter().add(egui::Shape::line(
        vec![p + vec2(-4., 0.), p + vec2(-1., 3.), p + vec2(4., -3.)],
        Stroke::new(2_f32, color),
    ));
}
fn clock_icon(ui: &Ui, p: Pos2, r: f32, color: C) {
    let stroke = Stroke::new(1_f32, color);
    ui.painter().circle_stroke(p, r, stroke);
    ui.painter().add(egui::Shape::line(
        vec![p - vec2(0., r * 0.55), p, p + vec2(r * 0.4, r * 0.24)],
        stroke,
    ));
}
fn button(ui: &Ui, id: &str, r: Rect, text: &str) -> Response {
    let resp = hit(ui, r, id);
    let (bg, border, color) = if resp.hovered() {
        (26, 56, 242)
    } else {
        (10, 26, 181)
    };
    panel(ui, r, 7, white(bg), white(border));
    if text == "✕" {
        cross(ui, r.center(), C::from_gray(color));
    } else {
        center_text(ui.painter(), r.center(), text, 11.5, false, color);
    }
    resp
}
fn dropdown(
    ui: &Ui,
    name: &str,
    rect: Rect,
    selected: i32,
    values: std::ops::RangeInclusive<i32>,
    unit: &str,
) -> i32 {
    let response = hit(ui, rect, name);
    panel(
        ui,
        rect,
        7,
        C::from_gray(33),
        white(if response.hovered() { 67 } else { 31 }),
    );
    center_text(
        ui.painter(),
        rect.center() - vec2(7., 0.),
        format!("{selected}{unit}"),
        12.5,
        true,
        242,
    );
    let c = rect.right_center() - vec2(9., 0.);
    ui.painter().add(egui::Shape::line(
        vec![c - vec2(3.5, 1.5), c + vec2(0., 2.), c + vec2(3.5, -1.5)],
        Stroke::new(1.4_f32, C::WHITE),
    ));
    let id = response.id.with("choices");
    if response.clicked() {
        ui.memory_mut(|m| m.toggle_popup(id));
    }
    let mut result = selected;
    egui::popup_below_widget(
        ui,
        id,
        &response,
        egui::PopupCloseBehavior::CloseOnClick,
        |ui| {
            ScrollArea::vertical()
                .id_salt(name)
                .max_height(238.)
                .show(ui, |ui| {
                    for n in values {
                        let r = ui.selectable_label(n == selected, format!("{n}{unit}"));
                        if response.clicked() && n == selected {
                            r.scroll_to_me(Some(egui::Align::Center));
                        }
                        if r.clicked() {
                            result = n;
                        }
                    }
                });
        },
    );
    result
}

#[cfg(windows)]
fn chime() {
    // Match the two sine envelopes in reminder.html. PlaySound reads the in-memory
    // mono PCM buffer synchronously on its own thread, leaving the UI responsive.
    #[link(name = "winmm")]
    extern "system" {
        fn PlaySoundW(sound: *const u16, module: *mut std::ffi::c_void, flags: u32) -> i32;
    }
    std::thread::spawn(|| {
        let rate = 22050_u32;
        let samples = rate * 74 / 100;
        let mut wave = Vec::with_capacity(44 + samples as usize * 2);
        wave.extend(b"RIFF");
        wave.extend((36 + samples * 2).to_le_bytes());
        wave.extend(b"WAVEfmt ");
        wave.extend(16u32.to_le_bytes());
        wave.extend([1, 0, 1, 0]);
        wave.extend(rate.to_le_bytes());
        wave.extend((rate * 2).to_le_bytes());
        wave.extend([2, 0, 16, 0]);
        wave.extend(b"data");
        wave.extend((samples * 2).to_le_bytes());
        for i in 0..samples {
            let wave_at = |frequency: f32, start: f32, duration: f32, gain: f32| {
                let dt = i as f32 / rate as f32 - start;
                if dt < 0. || dt >= duration {
                    return 0.;
                }
                let amp = if dt < 0.018 {
                    gain * dt / 0.018
                } else {
                    gain * (0.0001 / gain).powf((dt - 0.018) / (duration - 0.018))
                };
                amp * (std::f32::consts::TAU * frequency * dt).sin()
            };
            let sample = wave_at(659.25, 0., 0.42, 0.12) + wave_at(880., 0.14, 0.56, 0.13);
            wave.extend(((sample * 32767.) as i16).to_le_bytes());
        }
        // SAFETY: SND_MEMORY | SND_NODEFAULT, no SND_ASYNC. Storage lives through the call.
        unsafe {
            PlaySoundW(wave.as_ptr().cast(), std::ptr::null_mut(), 0x0004 | 0x0002);
        }
    });
}

#[cfg(not(windows))]
fn chime() {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn stale_calendar_preserves_restored_todos_and_unsaved_draft() {
        crate::library::tests::fixture(|dir| {
            let mut cal = Calendar::load(dir);
            cal.draft = "first".into();
            cal.add_draft("10:00".into());
            let mut restored = Calendar::load(dir);
            restored.draft = "second".into();
            restored.add_draft("11:00".into());
            let original = fs::read(&cal.file).unwrap();
            cal.draft = "third".into();
            cal.add_draft("12:00".into());
            assert_eq!(cal.draft, "third");
            assert_eq!(cal.todos.len(), 1);
            assert!(cal.error.contains("外部修改"));
            assert_eq!(fs::read(&cal.file).unwrap(), original);
            let mut restart = Calendar::load(dir);
            assert_eq!(restart.todos[1].text, "second");
            restart.draft = cal.draft;
            restart.add_draft("12:00".into());
            assert_eq!(Calendar::load(dir).todos.len(), 3);
        });
    }

    #[test]
    fn handles_grid_and_keyboard_entry_without_live_user_data() {
        crate::library::tests::fixture(|dir| {
            let mut cal = Calendar::load(dir);
            cal.select("2024-02-10".parse().unwrap());
            let ctx = egui::Context::default();
            let mut fonts = egui::FontDefinitions::default();
            fonts.families.insert(
                egui::FontFamily::Name("bold".into()),
                fonts.families[&egui::FontFamily::Proportional].clone(),
            );
            ctx.set_fonts(fonts);
            let screen = box_at(0., 0., 880., 760.);
            let run = |cal: &mut Calendar, events| {
                let input = egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                };
                let _ = ctx.run(input, |ctx| {
                    egui::CentralPanel::default()
                        .frame(egui::Frame::NONE)
                        .show(ctx, |ui| {
                            cal.ui(ui, screen);
                        });
                });
            };
            let click = |pos| {
                let button = |pressed| egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                };
                vec![egui::Event::PointerMoved(pos), button(true), button(false)]
            };
            run(&mut cal, vec![]);
            run(&mut cal, click(pos2(800., 202.)));
            assert_eq!(cal.selected.key, "2024-02-11");
            run(&mut cal, click(pos2(200., 494.)));
            run(
                &mut cal,
                vec![
                    egui::Event::Text("示例待办".to_owned()),
                    egui::Event::Key {
                        key: egui::Key::Enter,
                        physical_key: None,
                        pressed: true,
                        repeat: false,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            );
            let reloaded = Calendar::load(dir);
            assert_eq!(reloaded.todos.len(), 1);
            assert_eq!(reloaded.todos[0].date, "2024-02-11");
            assert_eq!(reloaded.todos[0].text, "示例待办");
        });
    }
    #[test]
    fn preserves_unreadable_calendar_and_queues_once() {
        crate::library::tests::fixture(|dir| {
            let path = dir.join("calendar.json");
            fs::write(&path, b"{").unwrap();
            let mut cal = Calendar::load(dir);
            assert!(cal.read_only);
            cal.save();
            assert_eq!(fs::read(path).unwrap(), b"{");
            cal.add("2026-03-03".into(), "早会".into(), "08:30".into());
            let now = "2026-03-03T08:31:00".parse().unwrap();
            cal.enqueue_due(now);
            cal.enqueue_due(now);
            assert_eq!(cal.queue.len(), 1);
        });
    }
    #[cfg(windows)]
    #[test]
    fn locked_calendar_keeps_draft_and_reminder_until_retry() {
        use std::os::windows::fs::OpenOptionsExt;
        crate::library::tests::fixture(|dir| {
            let mut cal = Calendar::load(dir);
            cal.add("2027-01-02".into(), "Sat".into(), "10:00".into());
            assert!(cal.save());
            let now = "2027-01-02T10:01:00".parse().unwrap();
            let id = cal.poll_reminder(now, false).unwrap().id;
            let lock = fs::File::options()
                .read(true)
                .share_mode(1)
                .open(&cal.file)
                .unwrap();
            cal.draft = "New".into();
            cal.time = "12:00".into();
            cal.add_draft(cal.time.clone());
            assert!(!cal.error.is_empty());
            assert_eq!(cal.draft, "New");
            assert_eq!(cal.todos.len(), 1);
            for (done, snooze) in [(true, false), (false, true), (false, false)] {
                assert!(!cal.respond(id, now, done, snooze));
                assert_eq!(cal.queue.front().unwrap().id, id);
                assert!(!cal.todos[0].done && !cal.todos[0].notified);
                assert_eq!(cal.todos[0].remind_time, "10:00");
            }
            drop(lock);
            assert!(cal.respond(id, now, false, true));
            cal.add_draft(cal.time.clone());
            assert!(cal.queue.is_empty() && cal.draft.is_empty() && cal.error.is_empty());
            let saved = Calendar::load(dir);
            assert_eq!(saved.todos[0].remind_time, "10:11");
            assert_eq!(saved.todos[1].text, "New");
        });
    }

    #[test]
    fn sleep_across_several_days_queues_missed_reminders_in_order_once() {
        crate::library::tests::fixture(|dir| {
            let mut c = Calendar::load(dir);
            for (date, text) in [
                ("2027-01-03", "Sun"),
                ("2027-01-02", "Sat"),
                ("2026-12-31", "old"),
                ("2027-01-04", "future"),
            ] {
                c.add(date.into(), text.into(), "10:00".into());
            }
            assert!(c
                .poll_reminder("2027-01-01T22:00:00".parse().unwrap(), false)
                .is_none());
            let now = "2027-01-03T11:00:00".parse().unwrap();
            assert!(c.poll_reminder(now, true).is_none());
            assert_eq!(
                c.poll_reminder(now + TimeDelta::seconds(15), false)
                    .unwrap()
                    .text,
                "Sat"
            );
            assert_eq!(c.queue.len(), 2);
            assert_eq!(c.queue[1].text, "Sun");
        });
    }

    #[test]
    fn disabling_calendar_cancels_the_demo_without_losing_a_real_alert() {
        crate::library::tests::fixture(|dir| {
            let mut cal = Calendar::load(dir);
            let now: NaiveDateTime = "2026-12-31T23:58:00".parse().unwrap();
            cal.add("2026-12-31".into(), "保留".into(), "23:57".into());
            cal.poll_reminder(now, true);
            cal.test_reminder();
            cal.shown = Some((0, 1.0));
            cal.cancel_test();
            assert!(cal.shown.is_none());
            assert!(cal.poll_reminder(now + TimeDelta::days(1), true).is_none());
            assert_eq!(
                cal.poll_reminder(now + TimeDelta::days(1), false)
                    .unwrap()
                    .text,
                "保留"
            );
        });
    }

    #[test]
    fn reminders_queue_once_behind_a_dialog_across_midnight() {
        crate::library::tests::fixture(|dir| {
            let mut cal = Calendar::load(dir);
            cal.add("2026-12-31".into(), "年末".into(), "23:59".into());
            cal.add("2027-01-01".into(), "元旦".into(), "00:00".into());
            let before: NaiveDateTime = "2026-12-31T23:58:00".parse().unwrap();
            assert!(cal.poll_reminder(before, true).is_none());
            assert!(cal.queue.is_empty());
            assert!(cal
                .poll_reminder(before + TimeDelta::minutes(1), true)
                .is_none());
            assert_eq!(cal.queue.len(), 1);
            let after = before + TimeDelta::minutes(3);
            assert!(cal.poll_reminder(after, true).is_none());
            assert_eq!(cal.queue.len(), 2);
            assert_eq!(cal.poll_reminder(after, false).unwrap().text, "年末");
            assert!(!cal.todos[0].notified);
            cal.queue.pop_front();
            assert_eq!(cal.poll_reminder(after, false).unwrap().text, "元旦");
            cal.test_reminder();
            assert_eq!(cal.poll_reminder(after, true).unwrap().id, 0);
        });
    }

    #[test]
    fn native_dialog_can_skip_the_last_minute_but_startup_skips_stale_days() {
        crate::library::tests::fixture(|dir| {
            let mut cal = Calendar::load(dir);
            cal.add("2026-12-30".into(), "旧任务".into(), "12:30".into());
            cal.add("2026-12-31".into(), "年末".into(), "23:59".into());
            let before = "2026-12-31T23:58:00".parse().unwrap();
            let after = "2027-01-01T00:01:00".parse().unwrap();
            assert!(cal.poll_reminder(before, false).is_none());
            assert_eq!(cal.poll_reminder(after, false).unwrap().text, "年末");
            assert_eq!(cal.queue.len(), 1);
        });
    }

    #[test]
    fn monday_first_leap_year_and_lunar_labels() {
        let grid = month_grid(NaiveDate::from_ymd_opt(2024, 2, 1).unwrap());
        assert_eq!(grid.len(), 42);
        assert_eq!(grid[0].key, "2024-01-29");
        assert_eq!(grid[12].short, "春节");
        assert_eq!(grid[31].key, "2024-02-29");
        assert_eq!(Day::new("2024-04-04".parse().unwrap()).short, "清明");
    }
    #[test]
    fn calendar_month_cells_keep_lunar_dates_on_solar_terms() {
        let day = Day::new("2026-12-22".parse().unwrap());
        assert_eq!(day.short, "十四");
        assert!(!day.festival);
        assert!(day.full.contains("冬至"));
        assert_eq!(Day::new("2026-12-25".parse().unwrap()).short, "圣诞");
    }
    #[test]
    fn every_minute_roundtrips_and_snoozes_across_dates() {
        for h in 0..24 {
            for m in 0..60 {
                let expected = format!("{h:02}:{m:02}");
                for sep in ["", ":", "："] {
                    assert_eq!(parse_time(&format!("{h:02}{sep}{m:02}")).unwrap(), expected);
                }
                let mut todo = Todo {
                    id: 1,
                    date: String::new(),
                    text: String::new(),
                    remind_time: String::new(),
                    done: false,
                    notified: true,
                };
                let now = NaiveDate::from_ymd_opt(2024, 2, 29)
                    .unwrap()
                    .and_hms_opt(h, m, 0)
                    .unwrap();
                todo.snooze(now);
                let minutes = h * 60 + m + 10;
                assert_eq!(
                    todo.date,
                    if minutes >= 1440 {
                        "2024-03-01"
                    } else {
                        "2024-02-29"
                    }
                );
                assert_eq!(
                    todo.remind_time,
                    format!("{:02}:{:02}", minutes / 60 % 24, minutes % 60)
                );
                assert!(todo.due(&todo.date, &todo.remind_time));
            }
        }
    }
    #[test]
    fn validates_clock_and_snoozes_across_midnight() {
        assert_eq!(parse_time("0930").as_deref(), Some("09:30"));
        assert_eq!(parse_time("23：59").as_deref(), Some("23:59"));
        assert!(parse_time("25:00").is_none());
        assert!(parse_time("12:60").is_none());
        let mut todo = Todo {
            id: 1,
            date: "2024-12-31".into(),
            text: "跨日".into(),
            remind_time: "23:58".into(),
            done: false,
            notified: false,
        };
        assert!(!todo.due("2024-12-31", "23:57"));
        assert!(todo.due("2024-12-31", "23:58"));
        todo.notified = true;
        assert!(!todo.due("2024-12-31", "23:59"));
        todo.snooze("2024-12-31T23:58:30".parse().unwrap());
        assert_eq!(todo.date, "2025-01-01");
        assert!(todo.due("2025-01-01", "00:08"));
        todo.done = true;
        assert!(!todo.due("2025-01-01", "00:10"));
    }
}
