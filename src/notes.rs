//! Local notes. Saved cards and recoverable edits share one verified snapshot.
//! Only commit disk updates that refer to the revision we loaded.
use crate::{
    library::{is_link, JsonSnapshot},
    scene::*,
    skin::{at, clip_text, font, hit, rect},
    theme,
};
use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

#[path = "notes_art.rs"]
mod paper;
use paper::{symbol, write, Ink};

const DRAFT_DELAY: Duration = Duration::from_millis(650);
const COLORS: [&str; 6] = ["杏黄", "薄荷", "蜜桃", "香芋", "雾蓝", "蔷薇"];

#[derive(Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, Debug)]
enum Art {
    #[default]
    Plain,
    Sea,
    Ticket,
    Palette,
    Cup,
}
impl Art {
    const ALL: [Self; 5] = [
        Self::Plain,
        Self::Sea,
        Self::Ticket,
        Self::Palette,
        Self::Cup,
    ];
    fn name(self) -> &'static str {
        match self {
            Self::Plain => "素纸",
            Self::Sea => "灯塔",
            Self::Ticket => "票根",
            Self::Palette => "色卡",
            Self::Cup => "咖啡",
        }
    }
}

#[derive(Default, Clone, Serialize, Deserialize, PartialEq, Debug)]
#[serde(deny_unknown_fields)]
struct Note {
    id: u64,
    title: String,
    body: String,
    color: usize,
    art: Art,
    date: String,
    time: String,
    pinned: bool,
    checklist: bool,
    done: Vec<usize>,
    trash: bool,
    modified: i64,
}
impl Note {
    fn valid(&self) -> bool {
        self.color < COLORS.len()
            && self.done.windows(2).all(|w| w[0] < w[1])
            && self
                .done
                .last()
                .is_none_or(|i| *i < self.body.lines().count())
            && (self.checklist || self.done.is_empty())
    }

    // Preserve each occurrence separately, including repeated task titles.
    fn set_body(&mut self, body: String) {
        if !self.done.is_empty() && self.body != body {
            let mut checked: HashMap<&str, VecDeque<bool>> = HashMap::new();
            for (i, line) in self.body.lines().enumerate() {
                checked
                    .entry(line.trim())
                    .or_default()
                    .push_back(self.done.binary_search(&i).is_ok());
            }
            self.done = body
                .lines()
                .enumerate()
                .filter_map(|(i, line)| checked.get_mut(line.trim())?.pop_front()?.then_some(i))
                .collect();
        }
        self.body = body;
    }

    fn finish(&self) -> Result<Self, String> {
        let mut n = self.clone();
        n.title = n.title.trim().to_owned();
        let body = if n.checklist {
            n.art = Art::Plain;
            n.body
                .lines()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("\n")
        } else {
            n.body.trim().to_owned()
        };
        if body.is_empty() {
            if n.checklist {
                return Err("清单需要至少一项".into());
            }
            if n.title.is_empty() {
                return Err("先写下标题或内容".into());
            }
        }
        if n.art == Art::Ticket
            && !n.time.is_empty()
            && chrono::NaiveTime::parse_from_str(&n.time, "%H:%M").is_err()
        {
            return Err("请输入有效时间，如 14:30".into());
        }
        n.set_body(body);
        n.modified = Local::now().timestamp();
        Ok(n)
    }

    fn toggle(&mut self, line: usize) {
        if self.checklist && line < self.body.lines().count() {
            match self.done.binary_search(&line) {
                Ok(i) => {
                    self.done.remove(i);
                }
                Err(i) => self.done.insert(i, line),
            }
            self.modified = Local::now().timestamp();
        }
    }

    fn stamp(&self) -> String {
        let Some(t) = DateTime::from_timestamp(self.modified, 0).map(|t| t.with_timezone(&Local))
        else {
            return String::new();
        };
        let now = Local::now();
        if (0..60).contains(&(now.timestamp() - self.modified)) {
            return "刚刚".into();
        }
        let age = (now.date_naive() - t.date_naive()).num_days();
        t.format(match age {
            0 => "今天 %H:%M",
            1 => "昨天 %H:%M",
            _ => "%-m 月 %-d 日",
        })
        .to_string()
    }
}

#[derive(Clone, Serialize, Deserialize, Debug)]
#[serde(deny_unknown_fields)]
struct Book {
    version: u8,
    cards: Vec<Note>,
    list: bool,
    draft: Option<Note>,
}
impl Default for Book {
    fn default() -> Self {
        Self {
            version: 1,
            cards: vec![],
            list: false,
            draft: None,
        }
    }
}
impl Book {
    fn valid(&self) -> bool {
        let mut ids = HashSet::new();
        self.version == 1
            && self
                .cards
                .iter()
                .all(|n| n.id > 0 && ids.insert(n.id) && n.valid())
            && self.draft.as_ref().is_none_or(|n| {
                n.valid()
                    && !n.trash
                    && (n.id == 0 || self.cards.iter().any(|s| s.id == n.id && !s.trash))
            })
    }
    fn card(&self, id: u64) -> Option<&Note> {
        self.cards.iter().find(|n| n.id == id)
    }
    fn new_id(&self) -> Result<u64, String> {
        self.cards
            .iter()
            .map(|n| n.id)
            .max()
            .unwrap_or(0)
            .checked_add(1)
            .ok_or_else(|| "便签编号已用尽".into())
    }
    fn put(&mut self, mut n: Note) -> Result<u64, String> {
        if n.id == 0 {
            n.id = self.new_id()?;
        } else {
            let i = self
                .cards
                .iter()
                .position(|s| s.id == n.id && !s.trash)
                .ok_or("便签已变更，请重试")?;
            self.cards.remove(i);
        }
        let id = n.id;
        self.cards.insert(0, n);
        self.draft = None;
        Ok(id)
    }

    fn matching(&self, tab: Tab, q: &str) -> Vec<&Note> {
        let needle = q.trim().to_lowercase();
        let mut out = self
            .cards
            .iter()
            .filter(|n| {
                (match tab {
                    Tab::All => !n.trash,
                    Tab::Pinned => n.pinned && !n.trash,
                    Tab::Trash => n.trash,
                }) && (needle.is_empty()
                    || n.title.to_lowercase().contains(&needle)
                    || n.body.to_lowercase().contains(&needle))
            })
            .collect::<Vec<_>>();
        if tab == Tab::All {
            out.sort_by_key(|n| !n.pinned)
        }
        out
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Hash)]
enum Tab {
    #[default]
    All,
    Pinned,
    Trash,
}

pub enum Action {
    None,
    Close,
    Theme(Rect),
}
#[derive(Clone, Copy)]
enum Change {
    Pin,
    Duplicate,
    Delete(bool),
    Color(usize),
    Tick(usize),
}
enum Command {
    Edit(u64),
    More(u64, Rect),
    Change(u64, Change),
    New,
    Filter(Tab),
    Search,
    List(bool),
    Theme(Rect),
    Close,
}
struct Draft {
    note: Note,
    opened: Instant,
    focus: bool,
    selector: bool,
    tasks: bool,
    dirty: Option<Instant>,
    error: Option<String>,
}
impl Draft {
    fn new(note: Note) -> Self {
        Self {
            note,
            opened: Instant::now(),
            focus: true,
            selector: false,
            tasks: false,
            dirty: None,
            error: None,
        }
    }
}
struct Message {
    text: String,
    expiry: Instant,
    undo: Option<u64>,
}

pub struct Notes {
    path: PathBuf,
    snapshot: JsonSnapshot,
    book: Book,
    fault: Option<String>,
    tab: Tab,
    query: String,
    find: bool,
    focus_search: bool,
    menu: Option<(u64, Rect, Instant)>,
    draft: Option<Draft>,
    message: Option<Message>,
    ink: Ink,
    jump: Option<u64>,
    demo: bool,
}
impl Notes {
    pub fn load(dir: &Path) -> Self {
        let path = dir.join("notes.json");
        let mut fault = None;
        let loaded = match std::fs::symlink_metadata(&path) {
            Ok(m) if m.is_file() && !is_link(&m) => JsonSnapshot::load::<Book>(&path),
            Ok(_) => Err(std::io::Error::other("便签文件路径指向其他位置")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Default::default()),
            Err(e) => Err(e),
        };
        let (book, snapshot) = match loaded {
            Ok((b, s)) if b.valid() => (b, s),
            Ok(_) => {
                fault =
                    Some("便签格式或版本不兼容。已保留原文件，请核对 notes.json 后重启。".into());
                Default::default()
            }
            Err(e) => {
                fault = Some(format!(
                    "便签无法读取，已保护原文件。请核对 notes.json 后重启。{e}"
                ));
                Default::default()
            }
        };
        Self {
            path,
            snapshot,
            draft: book.draft.clone().map(Draft::new),
            book,
            fault,
            query: String::new(),
            find: false,
            focus_search: false,
            tab: Tab::All,
            menu: None,
            message: None,
            ink: Ink::default(),
            jump: None,
            demo: false,
        }
    }

    pub fn count(&self) -> usize {
        self.book.cards.iter().filter(|n| !n.trash).count()
    }
    pub fn editing(&self) -> bool {
        self.draft.is_some() || self.menu.is_some()
    }
    /// Keep search previews read-only. Opening a result must not replace a pending draft.
    pub fn results(&mut self, ui: &Ui, r: Rect, query: &str) -> (f32, bool) {
        if query.trim().is_empty() || r.height() < 350. || self.editing() {
            return (0., false);
        }
        let found = self.book.matching(Tab::All, query);
        if found.is_empty() {
            return (0., false);
        }
        let p = ui.painter().literal();
        let colors = theme::get();
        let cols = (((r.width() - 36.) / 172.) as usize)
            .clamp(1, 3)
            .min(found.len());
        let w = (r.width() - 40. - 10. * (cols - 1) as f32) / cols as f32;
        let mut chosen = None;
        p.text(
            r.min + vec2(20., 25.),
            Align2::LEFT_CENTER,
            format!("便签  {}", found.len()),
            font(15., true),
            colors.ink,
        );
        for (i, n) in found.iter().take(cols).enumerate() {
            let a = rect(r.left() + 20. + i as f32 * (w + 10.), r.top() + 45., w, 66.);
            let response = hit(ui, a, ("matched-note", n.id));
            p.rect(
                a,
                10,
                colors.notes[n.color],
                (
                    1.,
                    if response.hovered() {
                        colors.tone
                    } else {
                        colors.line
                    },
                ),
                StrokeKind::Inside,
            );
            let clip = p.with_clip_rect(a.shrink(7.));
            clip.text(
                a.min + vec2(12., 20.),
                Align2::LEFT_CENTER,
                if n.title.is_empty() {
                    "无标题"
                } else {
                    &n.title
                },
                font(14., true),
                colors.nink,
            );
            clip.text(
                a.min + vec2(12., 44.),
                Align2::LEFT_CENTER,
                n.body
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .chars()
                    .take(80)
                    .collect::<String>(),
                font(12., false),
                colors.nsub,
            );
            if response.clicked() {
                chosen = Some(n.id)
            }
        }
        if let Some(id) = chosen {
            self.search(query.to_owned());
            self.handle(Command::Edit(id));
        }
        (120., chosen.is_some())
    }
    pub fn search(&mut self, query: String) {
        self.tab = Tab::All;
        self.find = !query.is_empty();
        self.query = query;
    }
    fn notice(&mut self, text: impl Into<String>, undo: Option<u64>) {
        self.message = Some(Message {
            text: text.into(),
            expiry: Instant::now() + Duration::from_secs(5),
            undo,
        })
    }
    fn apply(&mut self, next: Book) -> Result<(), String> {
        if let Some(f) = &self.fault {
            return Err(f.clone());
        }
        if !next.valid() {
            return Err("便签状态异常，已暂停写入".into());
        }
        if !self.demo {
            let bytes = serde_json::to_vec_pretty(&next).map_err(|e| e.to_string())?;
            self.snapshot
                .save(&self.path, bytes)
                .map_err(|e| format!("未保存。{e}"))?;
        }
        self.book = next;
        Ok(())
    }
    pub fn flush(&mut self) -> Result<(), String> {
        let Some(d) = self.draft.as_ref() else {
            return Ok(());
        };
        if d.dirty.is_none() {
            return Ok(());
        }
        let mut next = self.book.clone();
        next.draft = Some(d.note.clone());
        self.apply(next)?;
        if let Some(d) = self.draft.as_mut() {
            d.dirty = None
        }
        Ok(())
    }
    fn save(&mut self) -> Result<(), String> {
        let Some(d) = &self.draft else { return Ok(()) };
        let mut next = self.book.clone();
        let id = next.put(d.note.finish()?)?;
        self.apply(next)?;
        self.draft = None;
        self.search(String::new());
        self.jump = Some(id);
        Ok(())
    }
    fn discard(&mut self) -> Result<(), String> {
        if self.book.draft.is_some() {
            let mut next = self.book.clone();
            next.draft = None;
            self.apply(next)?;
        }
        self.draft = None;
        Ok(())
    }
    pub fn escape(&mut self) -> bool {
        if self.menu.take().is_some() {
            return true;
        }
        if let Some(d) = &mut self.draft {
            if d.selector {
                d.selector = false;
            } else if d.tasks {
                d.tasks = false;
            } else if let Err(e) = self.discard() {
                if let Some(d) = self.draft.as_mut() {
                    d.error = Some(e)
                }
            }
        } else if self.find {
            self.search(String::new())
        } else {
            return false;
        }
        true
    }
    fn change(&mut self, id: u64, event: Change) -> Result<(), String> {
        let mut next = self.book.clone();
        let n = next
            .cards
            .iter_mut()
            .find(|n| n.id == id)
            .ok_or("找不到便签")?;
        if n.trash && !matches!(event, Change::Delete(false)) {
            return Err("请先还原便签".into());
        }
        let mut jump = None;
        match event {
            Change::Pin => n.pinned = !n.pinned,
            Change::Color(c) => n.color = c,
            Change::Delete(trash) => n.trash = trash,
            Change::Tick(i) => n.toggle(i),
            Change::Duplicate => {
                let mut copy = n.clone();
                copy.id = 0;
                copy.title = format!("{} 副本", copy.title.chars().take(117).collect::<String>());
                copy.modified = Local::now().timestamp();
                jump = Some(next.put(copy)?)
            }
        }
        self.apply(next)?;
        self.jump = jump;
        if let Change::Delete(trash) = event {
            if trash {
                self.notice("已移至最近删除", Some(id))
            } else {
                self.notice("已还原便签", None)
            }
        }
        Ok(())
    }

    // For the isolated visual harness only. Never mix examples with user data.
    pub fn seed_demo(&mut self) {
        if !self.book.cards.is_empty() || self.draft.is_some() || self.fault.is_some() {
            return;
        }
        self.demo = true;
        self.book.cards = [
            (
                "周六，去看海",
                "坐早班船到东极码头。\n沿海岸线走到白色灯塔。",
                Art::Sea,
            ),
            (
                "出门清单",
                "给相机充好电\n下载离线地图\n带上胶卷和备用电池\n记得拿围巾",
                Art::Plain,
            ),
            (
                "周末看展",
                "光的形状 · 摄影作品展\n西岸美术馆  1 号厅",
                Art::Ticket,
            ),
            (
                "写在路上",
                "路过一家还没开门的书店，玻璃上映着整片海。\n\n回来的时候，记得进去看看。",
                Art::Plain,
            ),
            (
                "海岸配色",
                "从清晨的第一束光，到傍晚的深海蓝。留给下一组照片。",
                Art::Palette,
            ),
            (
                "手冲咖啡",
                "埃塞俄比亚 · 日晒耶加雪菲\n15 g 粉  /  240 ml 水  /  92 °C",
                Art::Cup,
            ),
        ]
        .into_iter()
        .enumerate()
        .map(|(i, (title, body, art))| {
            let mut n = Note {
                id: i as u64 + 1,
                title: title.into(),
                body: body.into(),
                art,
                pinned: i < 2,
                color: i,
                modified: Local::now().timestamp() - [3800, 8500, 86500, 91000, 172800, 345600][i],
                ..Note::default()
            };
            if i == 1 {
                n.checklist = true;
                n.done = vec![0, 1]
            }
            if i == 2 {
                n.date = "12.27 / 周日".into();
                n.time = "14:30".into()
            }
            n
        })
        .collect()
    }
}

fn alpha(c: Color32, a: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), a)
}
fn hovered(p: &Painter, r: Rect, on: bool, c: Color32) {
    if on {
        p.rect_filled(r, 9, alpha(c, 18));
    }
}
fn line(p: &Painter, r: Rect, color: Color32) {
    p.line_segment([r.left_bottom(), r.right_bottom()], Stroke::new(1., color));
}
fn icon_button(
    ui: &Ui,
    p: &Painter,
    r: Rect,
    key: impl std::hash::Hash,
    name: &str,
    c: Color32,
) -> bool {
    let h = hit(ui, r, key);
    hovered(p, r, h.hovered(), c);
    symbol(p, r.center(), name, c);
    h.clicked()
}
fn primary(ui: &Ui, p: &Painter, r: Rect, s: &str) -> bool {
    let a = theme::get();
    let h = hit(ui, r, ("notes-primary", s));
    let down = h.is_pointer_button_down_on();
    let press =
        ui.ctx()
            .animate_bool_with_time(h.id.with("press"), down, if down { 0.10 } else { 0.16 });
    let b = if theme::reduced() {
        r
    } else {
        r.shrink2(r.size() * (0.015 * press))
    };
    p.rect_filled(b, 11, a.accent);
    hovered(p, b, h.hovered(), a.on);
    let x = if s == "新建便签" {
        symbol(p, b.left_center() + vec2(22., 0.), "plus", a.on);
        11.
    } else {
        0.
    };
    write(
        p,
        b.center() + vec2(x, 0.),
        Align2::CENTER_CENTER,
        s,
        14.,
        true,
        a.on,
    );
    h.clicked()
}
fn shadow(p: &Painter, r: Rect, radius: u8, small: bool) {
    p.add(
        Shadow {
            offset: [0, if small { 2 } else { 8 }],
            blur: if small { 4 } else { 26 },
            spread: 0,
            color: Color32::from_black_alpha(if small { 14 } else { 55 }),
        }
        .as_shape(r, CornerRadius::same(radius)),
    );
}
fn swatches(ui: &Ui, p: &Painter, left: Pos2, selected: usize) -> Option<usize> {
    let mut choice = None;
    let a = theme::get();
    for (i, color) in a.notes.iter().copied().enumerate() {
        let center = left + vec2(i as f32 * 32. + 16., 0.);
        let h = hit(ui, at(center, 31., 34.), ("note-color", i));
        if h.clicked() {
            choice = Some(i)
        }
        p.circle(center, 10.5, color, Stroke::new(1., alpha(a.sub, 60)));
        if i == selected {
            p.circle_stroke(center, 13.5, Stroke::new(1.5, a.tone));
            symbol(p, center, "check", a.nink);
        } else if h.hovered() {
            p.circle_stroke(center, 13., Stroke::new(1., a.sub));
        }
    }
    choice
}

fn paper_finish(p: &Painter, r: Rect, radius: u8, style: usize) {
    if style == 2 {
        let mut y = r.bottom() - 24.;
        while y > r.top() + 4. {
            p.line_segment(
                [pos2(r.left() + 1., y), pos2(r.right() - 1., y)],
                (1., Color32::from_rgba_unmultiplied(122, 115, 71, 18)),
            );
            y -= 24.;
        }
    }
    if style != 2 {
        let (angle, light, end) = match style {
            1 => (115., alpha(Color32::WHITE, 6), 1.),
            3 => (
                135.,
                Color32::from_rgba_unmultiplied(238, 221, 255, 13),
                0.65,
            ),
            _ => (147., alpha(Color32::WHITE, 19), 0.7),
        };
        p.add(Shape::Gradient(r, radius.into(), angle, light, end));
        if style == 0 {
            p.add(Shape::Gradient(
                r,
                radius.into(),
                327.,
                Color32::from_black_alpha(4),
                0.3,
            ));
        }
    }
}

fn sheet(p: &Painter, r: Rect, tint: Color32, hover: bool, fold: bool) {
    let t = theme::get();
    let style = theme::index();
    let radius = match style {
        1 => 12,
        2 => 9,
        3 => 20,
        _ => 16,
    };
    shadow(p, r, radius, true);
    p.rect_filled(r, radius, tint);
    paper_finish(p, r, radius, style);
    if style == 1 {
        p.rect_filled(
            rect(r.left() + 8., r.top(), r.width() - 16., 3.),
            1,
            alpha(Color32::WHITE, 74),
        );
    }
    p.rect_stroke(
        r,
        radius,
        Stroke::new(1., alpha(t.nink, if hover { 55 } else { 13 })),
        StrokeKind::Inside,
    );
    if style != 1 && fold {
        let d = 24.;
        let end = r.max;
        let left = end - vec2(d, 0.);
        let up = end - vec2(0., d);
        p.add(Shape::convex_polygon(
            vec![up, end, left],
            t.bg,
            Stroke::NONE,
        ));
        p.add(Shape::convex_polygon(
            vec![
                left,
                end - vec2(d, d - 5.),
                end - vec2(d - 4., d - 1.),
                end - vec2(d - 6., d),
                up,
            ],
            alpha(t.nink, 35),
            Stroke::NONE,
        ));
    }
}

fn card_body(p: &Painter, s: &str, r: Rect) {
    let a = theme::get();
    let p = p.with_clip_rect(p.clip_rect().intersect(r));
    let visible = s.chars().take(300).collect::<String>();
    let mut job = text::LayoutJob::simple(visible, font(14.5, false), a.nink, r.width());
    job.line_height = Some(25.);
    let galley = p.layout_job(job);
    p.galley(r.min, galley, a.nink);
}
fn card(ui: &Ui, ink: &mut Ink, n: &Note, r: Rect, list: bool) -> Option<Command> {
    let palette = theme::get();
    let p = ui.painter().literal();
    let p = &p;
    let id = n.id;
    let color = palette.notes[n.color];
    let row = hit(ui, r, ("card", id));
    let mut cmd = None;
    sheet(p, r, color, row.hovered(), !list);
    let compact = r.height() < 250.;
    let cy = if list {
        r.center().y
    } else {
        r.top() + if compact { 22. } else { 28. }
    };
    let pin = at(pos2(r.left() + 28., cy), 31., 30.);
    let more = at(
        pos2(
            if list {
                r.left() + 90.
            } else {
                r.right() - 28.
            },
            cy,
        ),
        30.,
        30.,
    );
    let act = if n.trash { "undo" } else { "more" };
    if icon_button(ui, p, more, ("note-more", id), act, palette.nink) || row.secondary_clicked() {
        cmd = Some(if n.trash {
            Command::Change(id, Change::Delete(false))
        } else {
            Command::More(id, more)
        });
    }
    if n.trash {
        write(
            p,
            pin.left_center(),
            Align2::LEFT_CENTER,
            "已删除",
            12.,
            false,
            palette.nsub,
        );
    } else {
        let pinbox = if n.pinned {
            Rect::from_min_size(pin.min, vec2(58., 30.))
        } else {
            pin
        };
        let h = hit(ui, pinbox, ("pin", id));
        hovered(p, pinbox, h.hovered(), palette.nink);
        if n.pinned {
            symbol(p, pin.center(), "pinned", palette.nink);
            write(
                p,
                pin.right_center(),
                Align2::LEFT_CENTER,
                "置顶",
                12.,
                false,
                palette.nink,
            );
        } else {
            symbol(p, pin.center(), "pin", palette.nsub)
        }
        if h.clicked() {
            cmd = Some(Command::Change(id, Change::Pin))
        }
    }
    let x = if list {
        r.left() + 116.
    } else {
        r.left() + 19.
    };
    let width = if list {
        (r.width() - 260.).max(40.)
    } else {
        r.width() - 38.
    };
    let title_y = if list {
        r.center().y - 13.
    } else {
        r.top() + if compact { 51. } else { 63. }
    };
    clip_text(
        p,
        rect(x, title_y - 14., width, 28.),
        if n.title.is_empty() {
            "无标题"
        } else {
            &n.title
        },
        if list { 16. } else { 18. },
        true,
        palette.nink,
    );
    let y = title_y
        + if list {
            15.
        } else if compact {
            16.
        } else {
            21.
        };
    let foot = if list { r.center().y } else { r.bottom() - 22. };
    if n.checklist {
        let lines = n.body.lines().count();
        let limit = if list {
            1
        } else if lines > 4 {
            3
        } else {
            4
        };
        let h = if compact { 29. } else { 32. };
        for (i, text) in n.body.lines().take(limit).enumerate() {
            let line = rect(x, y + h * i as f32, width, h);
            let filled = n.done.binary_search(&i).is_ok();
            let check = at(line.left_center() + vec2(9., 0.), 17., 17.);
            if !n.trash {
                let task = hit(ui, line, ("note-tick", id, i));
                if task.clicked() {
                    cmd = Some(Command::Change(id, Change::Tick(i)))
                }
                hovered(p, line, task.hovered(), palette.nink);
            }
            if filled {
                p.rect_filled(check, 5, palette.nink);
                symbol(p, check.center(), "check", color);
            } else {
                p.rect_stroke(check, 5, Stroke::new(1.3, palette.nsub), StrokeKind::Inside);
            }
            let text_box = rect(x + 26., line.top(), width - 26., h);
            clip_text(
                p,
                text_box,
                text,
                15.,
                false,
                if filled { palette.nsub } else { palette.nink },
            );
            if filled {
                let width = p
                    .layout_no_wrap(
                        text.chars().take(96).collect(),
                        font(15., false),
                        palette.nsub,
                    )
                    .size()
                    .x
                    .min(text_box.width());
                p.line_segment(
                    [
                        text_box.left_center(),
                        text_box.left_center() + vec2(width, 0.),
                    ],
                    (1., palette.nsub),
                );
            }
        }
        if lines > 4 && !list {
            write(
                p,
                pos2(x, y + 3.5 * h),
                Align2::LEFT_CENTER,
                format!("还有 {} 项", lines - 3),
                13.,
                false,
                palette.nsub,
            )
        }
        let end = r.right() - if list { 16. } else { 35. };
        let tally = format!("{}/{}", n.done.len(), lines);
        let len = p
            .layout_no_wrap(tally.clone(), font(12., false), palette.nsub)
            .size()
            .x;
        write(
            p,
            pos2(end, foot),
            Align2::RIGHT_CENTER,
            tally,
            12.,
            false,
            palette.nsub,
        );
        if !list && lines > 0 && r.width() > 205. {
            let progress = rect(end - len - 54., foot - 2., 44., 4.);
            p.rect_filled(progress, 2, alpha(palette.nink, 36));
            if !n.done.is_empty() {
                p.rect_filled(
                    rect(
                        progress.left(),
                        progress.top(),
                        44. * n.done.len() as f32 / lines as f32,
                        4.,
                    ),
                    2,
                    palette.nink,
                );
            }
        }
    } else if list {
        clip_text(
            p,
            rect(x, y, width, 28.),
            n.body.lines().next().unwrap_or(""),
            14.,
            false,
            palette.nink,
        );
    } else {
        let plain = n.art == Art::Plain;
        let max_lines = if plain { 5 } else { 2 };
        card_body(
            p,
            &n.body,
            rect(x, y, width, (foot - 15. - y).min(max_lines as f32 * 25.)),
        );
        if !plain {
            let top = y + 51.;
            let bottom = foot - 15.;
            let h = (bottom - top).min(if compact {
                68.
            } else {
                ((r.height() - 200.) * 1.02).clamp(72., 112.)
            });
            ink.draw(
                ui,
                p,
                n,
                at(pos2(r.center().x, (top + bottom) * 0.5), r.width() - 32., h),
            );
        }
    }
    let stamp = if list {
        pos2(r.right() - if n.checklist { 132. } else { 105. }, foot)
    } else {
        pos2(x, foot)
    };
    write(
        p,
        stamp,
        Align2::LEFT_CENTER,
        n.stamp(),
        12.,
        false,
        palette.nsub,
    );
    if cmd.is_none() && row.clicked() {
        cmd = Some(if n.trash {
            Command::Change(id, Change::Delete(false))
        } else {
            Command::Edit(id)
        })
    }
    cmd
}

#[derive(Clone, Copy)]
struct Grid {
    cols: usize,
    pad: f32,
    top: f32,
    gap: f32,
    w: f32,
    h: f32,
}
impl Grid {
    fn new(r: Rect, list: bool, compact: bool) -> Self {
        let cols = if list || r.width() <= 520. {
            1
        } else if r.width() <= 790. {
            2
        } else {
            3
        };
        let pad = if r.width() <= 790. { 16. } else { 24. };
        let top = if list || compact || cols < 3 {
            pad
        } else {
            22.
        };
        let gap = if list {
            10.
        } else if compact || cols < 3 {
            14.
        } else {
            17.
        };
        let w = ((r.width() - 2. * pad - (cols - 1) as f32 * gap) / cols as f32).max(1.);
        let h = if list {
            90.
        } else {
            ((r.height() - top - pad - gap) / 2.).clamp(if compact { 223. } else { 238. }, 316.)
        };
        Self {
            cols,
            pad,
            top,
            gap,
            w,
            h,
        }
    }
    fn cell(self, origin: Pos2, i: usize) -> Rect {
        rect(
            origin.x + self.pad + (i % self.cols) as f32 * (self.w + self.gap),
            origin.y + self.top + (i / self.cols) as f32 * (self.h + self.gap),
            self.w,
            self.h,
        )
    }
}
impl Notes {
    fn handle(&mut self, cmd: Command) -> Action {
        self.menu = None;
        match cmd {
            Command::New if self.fault.is_none() => {
                self.message = None;
                self.draft = Some(Draft::new(Note {
                    color: self.count() % 6,
                    ..Note::default()
                }))
            }
            Command::New => {}
            Command::Edit(id) => {
                if let Some(n) = self.book.card(id) {
                    self.message = None;
                    self.draft = Some(Draft::new(n.clone()));
                }
            }
            Command::Filter(tab) => {
                self.tab = tab;
                self.find = false;
                self.query.clear()
            }
            Command::Search => {
                if self.find {
                    self.search(String::new())
                } else {
                    self.find = true;
                    self.focus_search = true
                }
            }
            Command::More(id, r) => self.menu = Some((id, r, Instant::now())),
            Command::Change(id, event) => {
                if let Err(e) = self.change(id, event) {
                    self.notice(e, None)
                }
            }
            Command::List(list) => {
                if list != self.book.list {
                    let mut next = self.book.clone();
                    next.list = list;
                    if let Err(e) = self.apply(next) {
                        self.notice(e, None)
                    }
                }
            }
            Command::Theme(r) => return Action::Theme(r),
            Command::Close => return Action::Close,
        }
        Action::None
    }

    fn board(&mut self, ui: &mut Ui, r: Rect) -> Option<Command> {
        let mut cmd = None;
        let a = theme::get();
        let p = &ui.painter().literal();
        let compact = r.height() < 730.;
        let margin = if r.width() <= 790. { 16. } else { 24. };
        let left = r.left() + margin;
        let right = r.right() - margin;
        let cy = r.top() + if compact { 34. } else { 40. };
        write(
            p,
            pos2(left, cy),
            Align2::LEFT_CENTER,
            "便签",
            24.,
            true,
            a.ink,
        );
        let count = self.count().to_string();
        let counter = rect(
            left + 58.,
            cy - 12.,
            (count.len() as f32 * 8. + 16.).max(24.),
            24.,
        );
        p.rect_filled(counter, 8, a.wash);
        write(
            p,
            counter.center(),
            Align2::CENTER_CENTER,
            count,
            13.,
            false,
            a.sub,
        );
        if icon_button(
            ui,
            p,
            rect(right - 34., cy - 17., 34., 34.),
            "close-notes",
            "close",
            a.sub,
        ) {
            cmd = Some(Command::Close)
        }
        p.line_segment(
            [pos2(right - 44., cy - 10.), pos2(right - 44., cy + 10.)],
            (1., a.line),
        );
        if primary(ui, p, rect(right - 166., cy - 19., 112., 38.), "新建便签") {
            cmd = Some(Command::New)
        }
        let theme_rect = rect(right - 243., cy - 18., 68., 36.);
        let h = hit(ui, theme_rect, "notes-theme");
        hovered(p, theme_rect, h.hovered(), a.ink);
        symbol(p, theme_rect.left_center() + vec2(14., 0.), "theme", a.sub);
        write(
            p,
            theme_rect.left_center() + vec2(32., 0.),
            Align2::LEFT_CENTER,
            "主题",
            14.,
            true,
            a.sub,
        );
        if h.clicked() {
            cmd = Some(Command::Theme(theme_rect))
        }
        let mut cy = cy + if compact { 46. } else { 54. };
        if self.find {
            let field = rect(left, cy - 17., (right - left - 56.).max(40.), 35.);
            p.rect_filled(field, 9, a.paper);
            symbol(p, field.left_center() + vec2(17., 0.), "search", a.sub);
            let h = ui.put(
                rect(left + 35., cy - 15., (field.width() - 42.).max(10.), 30.),
                TextEdit::singleline(&mut self.query)
                    .id(Id::new("note-find"))
                    .frame(false)
                    .font(font(14., false))
                    .vertical_align(Align::Center)
                    .text_color(a.ink)
                    .margin(0)
                    .hint_text("搜索标题或内容"),
            );
            if self.focus_search {
                h.request_focus();
                self.focus_search = false
            }
            p.rect_stroke(
                field,
                9,
                Stroke::new(1., if h.has_focus() { a.accent } else { a.line }),
                StrokeKind::Inside,
            );
            let exit = at(pos2(right - 21., cy), 43., 34.);
            let h = hit(ui, exit, "note-end-search");
            hovered(p, exit, h.hovered(), a.sub);
            write(
                p,
                exit.center(),
                Align2::CENTER_CENTER,
                "取消",
                14.,
                false,
                a.sub,
            );
            if h.clicked() {
                cmd = Some(Command::Search)
            }
            cy += 48.;
        }
        let edge = cy + 29.;
        let mut x = left;
        for (tab, text) in [
            (Tab::All, "全部便签"),
            (Tab::Pinned, "已置顶"),
            (Tab::Trash, "最近删除"),
        ] {
            let active = tab == self.tab;
            let zone = rect(x, cy - 16., if tab == Tab::Pinned { 46. } else { 60. }, 32.);
            let h = hit(ui, zone, ("note-tab", tab));
            let c = if h.hovered() || active { a.tone } else { a.sub };
            write(
                p,
                zone.center(),
                Align2::CENTER_CENTER,
                text,
                14.,
                active,
                c,
            );
            if active {
                p.rect_filled(rect(x + 2., edge - 3., zone.width() - 4., 3.), 1, a.accent);
            }
            if h.clicked() {
                cmd = Some(Command::Filter(tab))
            }
            x += zone.width() + 18.;
        }
        if icon_button(
            ui,
            p,
            rect(right - 116., cy - 17., 34., 34.),
            "note-search",
            "search",
            if self.find { a.tone } else { a.sub },
        ) {
            cmd = Some(Command::Search)
        }
        p.rect_filled(rect(right - 74., cy - 17., 74., 34.), 10, a.wash);
        for (list, name, dx) in [(false, "grid", -54.), (true, "list", -20.)] {
            let selected = list == self.book.list;
            let zone = at(pos2(right + dx, cy), 34., 28.);
            if selected {
                p.rect_filled(zone, 7, a.paper);
            }
            if icon_button(
                ui,
                p,
                zone,
                ("note-mode", list),
                name,
                if selected { a.ink } else { a.sub },
            ) {
                cmd = Some(Command::List(list))
            }
        }
        line(p, rect(r.left(), edge, r.width(), 0.), a.line);
        let body = Rect::from_min_max(pos2(r.left(), edge + 1.), r.max);
        let items = self.book.matching(self.tab, &self.query);
        if items.is_empty() {
            let (msg, subtitle) = if let Some(f) = &self.fault {
                ("无法打开便签", f.as_str())
            } else if !self.query.trim().is_empty() {
                ("没有找到匹配项", "换个关键词试试")
            } else {
                match self.tab {
                    Tab::All => ("记下第一张便签", "按 N 新建，按 Ctrl + Enter 完成"),
                    Tab::Pinned => ("还没有置顶的便签", "点击便签左上角的图钉即可置顶"),
                    Tab::Trash => ("最近没有删除便签", "删除的便签可在这里还原"),
                }
            };
            let c = body.center();
            write(
                p,
                c - vec2(0., 38.),
                Align2::CENTER_CENTER,
                msg,
                18.,
                true,
                a.ink,
            );
            let galley = p.layout(
                subtitle.to_owned(),
                font(14., false),
                a.sub,
                body.width() - 55.,
            );
            p.galley(c - galley.size() * 0.5, galley, a.sub);
            if self.fault.is_none() && self.tab == Tab::All && self.query.is_empty() {
                let b = at(c + vec2(0., 48.), 118., 38.);
                let h = hit(ui, b, "first-note");
                p.rect_filled(b, 11, a.accent);
                hovered(p, b, h.hovered(), a.on);
                symbol(p, b.left_center() + vec2(22., 0.), "plus", a.on);
                write(
                    p,
                    b.center() + vec2(10., 0.),
                    Align2::CENTER_CENTER,
                    "新建便签",
                    14.,
                    true,
                    a.on,
                );
                if h.clicked() {
                    cmd = Some(Command::New)
                }
            }
            return cmd;
        }

        let mut inner = ui.new_child(UiBuilder::new().max_rect(body).id_salt("note-cards"));
        inner.set_clip_rect(body.intersect(ui.clip_rect()));
        let list = self.book.list;
        let g = Grid::new(body, list, compact);
        let jump = self.jump.take();
        ScrollArea::vertical()
            .id_salt(("notes", self.tab, list))
            .auto_shrink([false, false])
            .drag_to_scroll(false)
            .show_viewport(&mut inner, |ui, viewport| {
                let origin = ui.max_rect().min;
                let rows = items.len().div_ceil(g.cols);
                ui.set_min_height(rows as f32 * (g.h + g.gap) + g.top + g.pad - g.gap);
                if let Some(i) = jump.and_then(|id| items.iter().position(|n| n.id == id)) {
                    ui.scroll_to_rect(g.cell(origin, i), None);
                }
                let row0 = ((viewport.min.y - g.top) / (g.h + g.gap)).floor().max(0.) as usize;
                let end = (viewport.max.y / (g.h + g.gap)).ceil() as usize + 1;
                for (i, item) in items
                    .iter()
                    .enumerate()
                    .take(end * g.cols)
                    .skip(row0 * g.cols)
                {
                    let r = g.cell(origin, i);
                    if r.intersects(body) {
                        if let Some(action) = card(ui, &mut self.ink, item, r, list) {
                            cmd = Some(action)
                        }
                    }
                }
            });
        cmd
    }
}

fn pop(ui: &mut Ui, start: Instant, fade: f32, duration: f32) -> f32 {
    if theme::reduced() {
        return 1.;
    }
    let t = start.elapsed().as_secs_f32() / duration;
    let amount = crate::motion::bezier(t, 0.23, 1., 0.32, 1.);
    if t < 1. {
        ui.set_opacity(crate::motion::bezier(
            start.elapsed().as_secs_f32() / fade,
            0.23,
            1.,
            0.32,
            1.,
        ));
        ui.ctx().request_repaint();
    }
    0.97 + 0.03 * amount
}

fn menu(ui: &mut Ui, r: Rect, n: &Note, anchor: Rect, start: Instant) -> (Option<Command>, bool) {
    let a = theme::get();
    let w = 220.;
    let h = 216.;
    let left = (anchor.right() - w).clamp(r.left() + 6., (r.right() - w - 6.).max(r.left() + 6.));
    let y = if anchor.bottom() + h + 10. <= r.bottom() {
        anchor.bottom() + 6.
    } else {
        (anchor.top() - h - 6.).max(r.top() + 5.)
    };
    let scale = pop(ui, start, 0.135, 0.14);
    let left = left + w * (1. - scale);
    let menu = rect(left, y, w * scale, h * scale);
    let mut action = None;
    let p = &ui.painter().literal();
    shadow(p, menu, 16, false);
    p.rect_filled(menu, 16, a.paper);
    p.rect_stroke(menu, 16, Stroke::new(1., a.line), StrokeKind::Inside);
    if let Some(i) = swatches(ui, p, pos2(left + 14., y + 26.), n.color) {
        action = Some(Command::Change(n.id, Change::Color(i)))
    }
    line(p, rect(left + 14., y + 48., w - 28., 0.), a.line);
    for (i, (what, text)) in [
        ("edit", "编辑"),
        ("pin", if n.pinned { "取消置顶" } else { "置顶" }),
        ("copy", "复制一份"),
        ("trash", "删除便签"),
    ]
    .into_iter()
    .enumerate()
    {
        let z = rect(left + 8., y + 53. + i as f32 * 39., w - 16., 37.);
        let h = hit(ui, z, ("menu", what));
        let c = if i == 3 { a.mark } else { a.ink };
        hovered(p, z, h.hovered(), c);
        symbol(p, z.left_center() + vec2(17., 0.), what, c);
        write(
            p,
            z.left_center() + vec2(37., 0.),
            Align2::LEFT_CENTER,
            text,
            14.,
            false,
            c,
        );
        if h.clicked() {
            action = Some(match i {
                0 => Command::Edit(n.id),
                1 => Command::Change(n.id, Change::Pin),
                2 => Command::Change(n.id, Change::Duplicate),
                _ => Command::Change(n.id, Change::Delete(true)),
            })
        }
    }
    let dismiss = ui.input(|i| {
        i.pointer.primary_clicked() && i.pointer.hover_pos().is_some_and(|pt| !menu.contains(pt))
    });
    (action, dismiss)
}
#[derive(PartialEq, Eq)]
enum Decision {
    Edit,
    Save,
    Cancel,
}

fn task_list(ui: &mut Ui, n: &mut Note, r: Rect) {
    let a = theme::get();
    let mut child = ui.new_child(UiBuilder::new().max_rect(r).id_salt(("task-list", n.id)));
    let lines = n.body.lines().collect::<Vec<_>>();
    let mut clicked = None;
    ScrollArea::vertical()
        .auto_shrink([false, false])
        .id_salt("task-ticks")
        .show_viewport(&mut child, |ui, v| {
            let p = &ui.painter().literal();
            let y = ui.max_rect().top();
            ui.set_min_height(34. * lines.len() as f32);
            let first = (v.top() / 34.).floor().max(0.) as usize;
            let last = (v.bottom() / 34.).ceil() as usize + 1;
            for (i, text) in lines.iter().enumerate().take(last).skip(first) {
                let row = rect(r.left(), y + 34. * i as f32, r.width() - 10., 33.);
                let h = hit(ui, row, ("check-edit", i));
                hovered(p, row, h.hovered(), a.nink);
                let filled = n.done.binary_search(&i).is_ok();
                let b = at(row.left_center() + vec2(13., 0.), 17., 17.);
                p.rect_stroke(b, 5, Stroke::new(1.3, a.nsub), StrokeKind::Inside);
                if filled {
                    symbol(p, b.center(), "check", a.nink)
                }
                clip_text(
                    p,
                    rect(row.left() + 32., row.top(), row.width() - 36., 33.),
                    text,
                    15.,
                    false,
                    a.nink,
                );
                if h.clicked() {
                    clicked = Some(i)
                }
            }
        });
    if let Some(i) = clicked {
        n.toggle(i)
    }
}
fn editor_ui(ui: &mut Ui, area: Rect, d: &mut Draft, ink: &mut Ink, saved: bool) -> Decision {
    let a = theme::get();
    let mut decision = Decision::Edit;
    let n = &mut d.note;
    let before = n.clone();
    let art = n.art != Art::Plain && !n.checklist;
    let ticket = n.art == Art::Ticket && !n.checklist;
    let h = (425_f32 + if art { 78. } else { 0. } + if ticket { 64. } else { 0. })
        .min(area.height() - 18.);
    let w = 565_f32.min(area.width() - 18.);
    let scale = pop(ui, d.opened, 0.14, 0.15);
    let (w, h) = (w * scale, h * scale);
    let r = at(area.center(), w, h);
    let x = r.left() + 23.;
    let end = r.right() - 23.;
    let cy = r.top() + 34.;
    let p = &ui.painter().literal();
    let tint = a.notes[n.color];
    let strip_y = r.bottom() - 122.;
    let art_h = if art && h > 440. { 72. } else { 0. };
    let extra_h = if ticket { 48. } else { 0. };
    let fields_end = strip_y - art_h - extra_h - 12.;
    let mut sheet = ui.new_child(UiBuilder::new().id_salt(("letter", n.id)).max_rect(r));
    if d.selector {
        sheet.disable()
    }
    let sheet = &mut sheet;
    p.rect_filled(
        area.shrink(0.5),
        18,
        Color32::from_rgba_unmultiplied(14, 23, 41, 74),
    );
    shadow(p, r, 22, false);
    p.rect_filled(r, 22, a.paper);
    p.rect_filled(
        Rect::from_min_max(r.min, pos2(r.right(), strip_y)),
        22,
        tint,
    );
    p.rect_filled(rect(r.left(), strip_y - 22., w, 22.), 0, tint);
    paper_finish(
        p,
        Rect::from_min_max(r.min, pos2(r.right(), strip_y)),
        22,
        theme::index(),
    );
    write(
        p,
        pos2(x, cy),
        Align2::LEFT_CENTER,
        if n.id == 0 {
            "新建便签"
        } else {
            "编辑便签"
        },
        14.,
        true,
        a.nink,
    );
    let pin = rect(end - 106., cy - 16., 64., 32.);
    let hp = hit(sheet, pin, "edit-pin");
    hovered(p, pin, hp.hovered() || n.pinned, a.nink);
    symbol(
        p,
        pin.left_center() + vec2(14., 0.),
        if n.pinned { "pinned" } else { "pin" },
        a.nink,
    );
    write(
        p,
        pin.left_center() + vec2(29., 0.),
        Align2::LEFT_CENTER,
        "置顶",
        13.,
        false,
        a.nink,
    );
    if hp.clicked() {
        n.pinned = !n.pinned
    }
    if icon_button(
        sheet,
        p,
        at(pos2(end - 13., cy), 30., 30.),
        "close-edit",
        "close",
        a.nink,
    ) {
        decision = Decision::Cancel
    }
    if n.checklist {
        let toggle = rect(end - 211., cy - 16., 98., 32.);
        let h = hit(sheet, toggle, "edit-tasks");
        hovered(p, toggle, h.hovered() || d.tasks, a.nink);
        write(
            p,
            toggle.center(),
            Align2::CENTER_CENTER,
            if d.tasks {
                "编辑文字"
            } else {
                "勾选完成项"
            },
            13.,
            false,
            a.nink,
        );
        if h.clicked() {
            d.tasks = !d.tasks
        }
    }
    let submit = sheet.is_enabled()
        && !d.selector
        && sheet.input_mut(|i| i.consume_key(Modifiers::CTRL, Key::Enter));
    let title = rect(x, r.top() + 61., w - 46., 39.);
    let focus_body = sheet.is_enabled()
        && sheet.memory(|m| m.has_focus(Id::new(("note-title", n.id))))
        && sheet.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter));
    let rt = sheet.put(
        title,
        TextEdit::singleline(&mut n.title)
            .id(Id::new(("note-title", n.id)))
            .font(font(20., true))
            .text_color(a.nink)
            .frame(false)
            .margin(0)
            .char_limit(120)
            .hint_text("标题")
            .vertical_align(Align::Center),
    );
    if d.focus {
        rt.request_focus();
        d.focus = false
    }
    if rt.has_focus() {
        line(p, title, alpha(a.nink, 76));
    }
    let body = rect(
        x,
        title.bottom() + 9.,
        w - 46.,
        (fields_end - title.bottom() - 9.).max(25.),
    );
    if d.tasks {
        task_list(sheet, n, body)
    } else {
        let mut text = n.body.clone();
        let h = sheet.put(
            body,
            TextEdit::multiline(&mut text)
                .id(Id::new(("note-body", n.id)))
                .font(font(16., false))
                .text_color(a.nink)
                .desired_width(body.width())
                .frame(false)
                .margin(0)
                .char_limit(8000)
                .hint_text(if n.checklist {
                    "每行一项，完成后可直接勾选"
                } else {
                    "随手记点什么…"
                }),
        );
        if text != n.body {
            n.set_body(text)
        }
        if focus_body {
            h.request_focus()
        }
    }
    if ticket {
        for (index, field, label, max) in [
            (0, &mut n.date, "日期，如 12.27", 9),
            (1, &mut n.time, "时间，如 14:30", 5),
        ] {
            let zone = rect(
                x + (w / 2. - 15.) * index as f32,
                fields_end + 5.,
                w / 2. - 32.,
                35.,
            );
            p.rect_filled(zone, 7, alpha(a.nink, 14));
            sheet.put(
                zone.shrink2(vec2(8., 2.)),
                TextEdit::singleline(field)
                    .id(Id::new(("ticket", n.id, index)))
                    .char_limit(max)
                    .font(font(15., false))
                    .text_color(a.nink)
                    .margin(0)
                    .frame(false)
                    .hint_text(label)
                    .vertical_align(Align::Center),
            );
        }
    }
    if art_h > 0. {
        ink.draw(
            sheet,
            p,
            n,
            at(pos2(r.center().x, strip_y - 43.), 203., art_h),
        )
    }
    let y = strip_y + 30.;
    write(
        p,
        pos2(x, y),
        Align2::LEFT_CENTER,
        "纸色",
        13.,
        false,
        a.ink,
    );
    if let Some(i) = swatches(sheet, p, pos2(x + 33., y), n.color) {
        n.color = i
    }
    let todo = rect(end - 150., y - 17., 66., 34.);
    let ht = hit(sheet, todo, "edit-checklist");
    if n.checklist {
        p.rect_filled(todo, 8, a.soft);
    }
    hovered(p, todo, ht.hovered(), a.ink);
    let c = if n.checklist { a.tone } else { a.sub };
    symbol(p, todo.left_center() + vec2(16., 0.), "list", c);
    write(
        p,
        todo.left_center() + vec2(30., 0.),
        Align2::LEFT_CENTER,
        "清单",
        13.,
        false,
        c,
    );
    if ht.clicked() {
        n.checklist = !n.checklist;
        d.tasks = false;
        if !n.checklist {
            n.done.clear()
        }
    }
    let picker = rect(end - 76., y - 17., 76., 34.);
    p.rect_stroke(picker, 8, Stroke::new(1., a.line), StrokeKind::Inside);
    if !n.checklist {
        let h = hit(sheet, picker, "paper-select");
        hovered(p, picker, h.hovered(), a.ink);
        symbol(p, picker.right_center() - vec2(16., 0.), "down", a.sub);
        if h.clicked() {
            d.selector = true
        }
    }
    write(
        p,
        picker.left_center() + vec2(11., 0.),
        Align2::LEFT_CENTER,
        if n.checklist { "素纸" } else { n.art.name() },
        13.,
        false,
        a.ink,
    );
    line(p, rect(r.left(), r.bottom() - 62., w, 0.), a.line);
    let y = r.bottom() - 31.;
    let hint = if let Some(e) = d.error.as_ref() {
        e.as_str()
    } else if n.checklist {
        "每行一项，点击「勾选完成项」查看清单"
    } else if d.dirty.is_some() {
        "编辑中…"
    } else if saved {
        "草稿已保存"
    } else {
        "Ctrl + Enter 完成"
    };
    let caption = if d.error.is_some() { a.mark } else { a.sub };
    let hintbox = rect(x, y - 23., (w - 208.).max(40.), 46.);
    let g = p.layout(hint.to_owned(), font(12., false), caption, hintbox.width());
    p.with_clip_rect(hintbox).galley(
        hintbox.left_center() - vec2(0., g.size().y * 0.5),
        g,
        caption,
    );
    let cancel = rect(end - 143., y - 17., 66., 34.);
    let h = hit(sheet, cancel, "discard");
    p.rect_stroke(cancel, 10, Stroke::new(1., a.line), StrokeKind::Inside);
    hovered(p, cancel, h.hovered(), a.ink);
    write(
        p,
        cancel.center(),
        Align2::CENTER_CENTER,
        "取消",
        14.,
        true,
        a.ink,
    );
    if h.clicked() {
        decision = Decision::Cancel;
    }
    if primary(sheet, p, rect(end - 66., y - 17., 66., 34.), "完成") || submit {
        decision = Decision::Save
    }
    if d.selector {
        let menu = rect(end - 114., picker.top() - 197., 114., 190.);
        shadow(p, menu, 13, false);
        p.rect_filled(menu, 13, a.paper);
        for (i, art) in Art::ALL.into_iter().enumerate() {
            let zone = rect(
                menu.left() + 6.,
                menu.top() + 6. + 35.5 * i as f32,
                102.,
                35.,
            );
            let h = hit(ui, zone, ("paper", i));
            hovered(p, zone, h.hovered(), a.ink);
            if n.art == art {
                symbol(p, zone.right_center() - vec2(17., 0.), "check", a.tone)
            }
            write(
                p,
                zone.left_center() + vec2(12., 0.),
                Align2::LEFT_CENTER,
                art.name(),
                14.,
                false,
                a.ink,
            );
            if h.clicked() {
                n.art = art;
                d.selector = false;
            }
        }
        if ui.input(|i| {
            i.pointer.primary_clicked()
                && i.pointer
                    .hover_pos()
                    .is_some_and(|pt| !menu.contains(pt) && !picker.contains(pt))
        }) {
            d.selector = false
        }
    }
    if before != *n {
        d.dirty = Some(Instant::now());
        d.error = None
    }
    decision
}

impl Notes {
    pub fn ui(&mut self, ui: &mut Ui, r: Rect) -> Action {
        let mut panel = ui.new_child(UiBuilder::new().id_salt("notes").max_rect(r));
        if self.editing() {
            panel.disable()
        }
        let mut cmd = self.board(&mut panel, r);
        if let Some(d) = self.draft.as_mut() {
            let mut modal = ui.new_child(UiBuilder::new().id_salt("editor").max_rect(r));
            let decision = editor_ui(&mut modal, r, d, &mut self.ink, self.book.draft.is_some());
            let result = match decision {
                Decision::Save => self.save(),
                Decision::Cancel => self.discard(),
                Decision::Edit => {
                    if let Some(since) = d.dirty.filter(|_| d.error.is_none()) {
                        let wait = DRAFT_DELAY.saturating_sub(since.elapsed());
                        if wait.is_zero() {
                            ui.ctx().request_repaint();
                            self.flush()
                        } else {
                            ui.ctx().request_repaint_after(wait);
                            Ok(())
                        }
                    } else {
                        Ok(())
                    }
                }
            };
            if let Err(e) = result {
                if let Some(d) = self.draft.as_mut() {
                    d.error = Some(e)
                }
            }
            if decision != Decision::Edit {
                ui.ctx().request_repaint()
            }
            return Action::None;
        }
        if let Some((id, anchor, start)) = self.menu {
            let mut layer = ui.new_child(UiBuilder::new().id_salt("notes-menu").max_rect(r));
            if let Some(n) = self.book.card(id) {
                let (choice, dismiss) = menu(&mut layer, r, n, anchor, start);
                cmd = choice;
                if dismiss {
                    self.menu = None;
                    ui.ctx().request_repaint()
                }
            } else {
                self.menu = None;
                cmd = None;
            }
        } else if ui.is_enabled() {
            if ui.input_mut(|i| i.consume_key(Modifiers::CTRL, Key::F)) {
                self.find = true;
                self.focus_search = true;
                ui.ctx().request_repaint();
            }
            if !ui.ctx().wants_keyboard_input()
                && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::N))
            {
                cmd = Some(Command::New)
            }
            if let Some(msg) = self.message.as_ref() {
                let wait = msg.expiry.saturating_duration_since(Instant::now());
                if wait.is_zero() {
                    self.message = None;
                } else {
                    let p = &ui.painter().literal();
                    let a = theme::get();
                    let undo_width = if msg.undo.is_some() { 60. } else { 0. };
                    let g = p.layout(
                        msg.text.clone(),
                        font(14., false),
                        a.bg,
                        r.width() - 80. - undo_width,
                    );
                    let z = at(
                        r.center_bottom() - vec2(0., 36.),
                        g.size().x + 32. + undo_width,
                        g.size().y + 20.,
                    );
                    p.rect_filled(z, 13, a.ink);
                    p.galley(z.min + vec2(16., 10.), g, a.bg);
                    if let Some(id) = msg.undo {
                        let b = at(z.right_center() - vec2(33., 0.), 48., 30.);
                        let h = hit(ui, b, "undo-delete");
                        hovered(p, b, h.hovered(), a.bg);
                        write(
                            p,
                            b.center(),
                            Align2::CENTER_CENTER,
                            "撤销",
                            14.,
                            true,
                            a.bg,
                        );
                        if h.clicked() {
                            cmd = Some(Command::Change(id, Change::Delete(false)))
                        }
                    }
                    ui.ctx().request_repaint_after(wait);
                }
            }
        }
        if let Some(c) = cmd {
            ui.ctx().request_repaint();
            self.handle(c)
        } else {
            Action::None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::tests::fixture;
    use std::fs;
    fn compose(notes: &mut Notes, name: &str) {
        notes.handle(Command::New);
        let d = notes.draft.as_mut().unwrap();
        d.note.title = name.into();
        d.note.body = "  正文  \n  Test  ".into();
        d.dirty = Some(Instant::now());
    }

    #[test]
    fn drafts_survive_restart_without_changing_saved_notes() {
        fixture(|dir| {
            let mut n = Notes::load(dir);
            n.flush().unwrap();
            assert!(!n.path.exists());
            compose(&mut n, "新便签");
            n.flush().unwrap();
            let mut restored = Notes::load(dir);
            assert!(restored.editing());
            assert_eq!(restored.count(), 0);
            assert_eq!(restored.draft.as_ref().unwrap().note.title, "新便签");
            restored.save().unwrap();
            restored.handle(Command::Edit(1));
            let d = restored.draft.as_mut().unwrap();
            d.note.title = "未完成修改".into();
            d.dirty = Some(Instant::now());
            restored.flush().unwrap();
            let mut fresh = Notes::load(dir);
            assert_eq!(fresh.book.card(1).unwrap().title, "新便签");
            assert_eq!(fresh.draft.as_ref().unwrap().note.title, "未完成修改");
            assert!(fresh.escape());
            let reopened = Notes::load(dir);
            assert_eq!(reopened.count(), 1);
            assert!(!reopened.editing());
            assert_eq!(reopened.book.card(1).unwrap().title, "新便签");
        });
    }

    #[test]
    fn duplicate_pin_recolor_delete_undo_and_filter_preserve_identity() {
        fixture(|dir| {
            let mut n = Notes::load(dir);
            compose(&mut n, "照片");
            n.save().unwrap();
            n.change(1, Change::Duplicate).unwrap();
            n.change(1, Change::Pin).unwrap();
            n.change(2, Change::Color(4)).unwrap();
            n.handle(Command::List(true));
            let mut n = Notes::load(dir);
            assert!(n.book.list);
            assert_eq!(n.count(), 2);
            assert_eq!(n.book.matching(Tab::All, "tEST")[0].id, 1);
            assert_eq!(n.book.matching(Tab::Pinned, "照片").len(), 1);
            assert_eq!(n.book.card(1).unwrap().color, 0);
            assert_eq!(n.book.card(2).unwrap().color, 4);
            assert_eq!(n.book.matching(Tab::All, "副本")[0].id, 2);
            n.change(1, Change::Delete(true)).unwrap();
            assert_eq!(n.message.as_ref().unwrap().undo, Some(1));
            assert!(n.change(1, Change::Pin).is_err());
            let mut n = Notes::load(dir);
            assert_eq!(n.count(), 1);
            assert_eq!(n.book.matching(Tab::Trash, "")[0].id, 1);
            assert!(n.book.matching(Tab::Pinned, "").is_empty());
            n.change(1, Change::Delete(false)).unwrap();
            assert_eq!(n.count(), 2);
            assert_eq!(n.book.matching(Tab::Pinned, "")[0].id, 1);
            assert!(n.change(1, Change::Color(6)).is_err());
            assert_eq!(n.book.card(1).unwrap().color, 0);
        });
    }

    #[test]
    fn repeated_checklist_items_keep_their_own_completion_state() {
        let mut n = Note {
            body: "拍照\n放胶卷\n拍照\n收好\n".into(),
            checklist: true,
            ..Note::default()
        };
        n.toggle(2);
        n.toggle(1);
        n.toggle(3);
        n.toggle(3);
        n.toggle(12);
        assert_eq!(n.done, [1, 2]);
        n.set_body("新增\n拍照\n \n拍照 \n 放胶卷 ".into());
        assert_eq!(n.done, [3, 4]);
        let n = n.finish().unwrap();
        assert_eq!(n.body, "新增\n拍照\n拍照\n放胶卷");
        assert_eq!(n.done, [2, 3]);
        assert!(n.valid());
    }

    #[test]
    fn invalid_and_future_snapshots_stay_untouched() {
        fixture(|dir| {
            let path = dir.join("notes.json");
            let invalid = Note {
                id: 1,
                color: 78,
                ..Note::default()
            };
            let note = Note {
                id: 1,
                ..Note::default()
            };
            for original in [
                b"{broken".to_vec(),
                serde_json::to_vec(&Book {
                    version: 2,
                    ..Book::default()
                })
                .unwrap(),
                serde_json::to_vec(&Book {
                    cards: vec![invalid],
                    ..Book::default()
                })
                .unwrap(),
                serde_json::to_vec(&Book {
                    cards: vec![note.clone(), note.clone()],
                    ..Book::default()
                })
                .unwrap(),
                serde_json::to_vec(&Book {
                    draft: Some(note),
                    ..Book::default()
                })
                .unwrap(),
            ] {
                fs::write(&path, &original).unwrap();
                let mut n = Notes::load(dir);
                assert!(n.fault.is_some());
                n.handle(Command::New);
                assert!(!n.editing());
                assert!(n.apply(Book::default()).is_err());
                assert_eq!(fs::read(&path).unwrap(), original);
            }
        });
    }

    #[test]
    fn competing_and_deleted_notes_files_never_get_recreated_or_replaced() {
        fixture(|dir| {
            let mut n = Notes::load(dir);
            compose(&mut n, "原文");
            n.save().unwrap();
            let mut other = Notes::load(dir);
            other.change(1, Change::Color(2)).unwrap();
            let changed = fs::read(&n.path).unwrap();
            assert!(n.change(1, Change::Color(3)).is_err());
            assert_eq!(n.book.card(1).unwrap().color, 0);
            assert_eq!(fs::read(&n.path).unwrap(), changed);
            compose(&mut n, "冲突");
            assert!(n.flush().is_err());
            assert!(n.save().is_err());
            assert_eq!(n.draft.as_ref().unwrap().note.title, "冲突");
            fs::remove_file(&n.path).unwrap();
            assert!(other.change(1, Change::Pin).is_err());
            assert!(!other.path.exists());
        });
    }

    #[test]
    fn invalid_title_ticket_and_exhausted_identifiers_are_rejected() {
        let mut n = Note::default();
        assert!(n.finish().is_err());
        n.title = "标题".into();
        n.checklist = true;
        n.body = "   ".into();
        assert!(n.finish().is_err());
        n.checklist = false;
        n.art = Art::Ticket;
        n.time = "77:91".into();
        assert!(n.finish().is_err());
        n.time = "14:30".into();
        assert!(n.finish().is_ok());
        let mut b = Book {
            cards: vec![Note {
                id: u64::MAX,
                ..Note::default()
            }],
            ..Book::default()
        };
        assert!(b.put(n).is_err());
        assert_eq!(b.cards.len(), 1);
    }

    #[test]
    fn demo_is_memory_only_and_never_mixed_with_saved_cards() {
        fixture(|dir| {
            let mut n = Notes::load(dir);
            n.seed_demo();
            assert_eq!(n.book.cards.len(), 6);
            assert!(n.book.valid());
            n.change(1, Change::Pin).unwrap();
            assert!(!n.path.exists());
            let mut n = Notes::load(dir);
            compose(&mut n, "我的便签");
            n.save().unwrap();
            n.seed_demo();
            assert_eq!(n.count(), 1);
            assert!(!n.demo);
        });
    }

    #[test]
    fn canvas_notes_fit_two_rows_and_leave_the_bottom_margin() {
        let body = rect(298., 145., 916., 654.);
        let g = Grid::new(body, false, false);
        let first = g.cell(body.min, 0);
        let last = g.cell(body.min, 5);
        assert_eq!(first.top(), 167.);
        assert_eq!(first.left(), 322.);
        assert_eq!(g.cell(body.min, 3).top() - first.bottom(), 17.);
        assert_eq!(body.bottom() - last.bottom(), 24.);
    }

    #[test]
    fn cards_do_not_overlap_at_responsive_breakpoints() {
        for w in [510., 560., 785., 790., 791., 916., 1095.] {
            for list in [true, false] {
                let r = rect(55., 40., w, 612.);
                let g = Grid::new(r, list, false);
                for i in 0..12 {
                    let cell = g.cell(r.min, i);
                    assert!(cell.left() >= r.left() && cell.right() <= r.right());
                    assert!(!cell.intersects(g.cell(r.min, i + 1)));
                    assert!(!cell.intersects(g.cell(r.min, i + g.cols)));
                }
            }
        }
    }
}
