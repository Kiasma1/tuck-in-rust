//! The file browser, including list, grid, global results and Quick Look.
use crate::skin::{font, gray};
use crate::{
    library::{FileColor, Item, Library, Tag},
    preview::{app, ext, Cache, Content, Priority},
    tr,
};
use egui::*;
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
};
#[path = "groups.rs"]
pub(crate) mod groups;

pub enum Action {
    Close,
    Add,
    NewFolder,
    ColorMark(Vec<PathBuf>, Option<FileColor>),
    Open(PathBuf),
    Reveal(PathBuf),
    Back,
    Restore(PathBuf),
    Forget(PathBuf),
    Move(Vec<PathBuf>, PathBuf),
    Browser(PathBuf),
    Recycle(Vec<PathBuf>),
    Tag(Vec<PathBuf>, String),
    Drag(Vec<PathBuf>),
    Filter,
    Refresh,
}
#[derive(Default, PartialEq, Eq, Copy, Clone)]
enum Mode {
    Large,
    #[default]
    Small,
    List,
}
const GROUP_DELETE_HINT: &str = "请在列表中单独选择快捷方式删除";

struct Menu {
    at: Pos2,
    file: Option<Item>,
    page: MenuPage,
}

#[derive(Clone, Copy)]
enum MenuPage {
    Actions,
    Tags,
    FileColors,
}

const FILE_COLORS: [(FileColor, &str, Color32); 7] = [
    (FileColor::Red, "红色", Color32::from_rgb(239, 100, 110)),
    (FileColor::Orange, "橙色", Color32::from_rgb(251, 148, 75)),
    (FileColor::Yellow, "黄色", Color32::from_rgb(250, 206, 78)),
    (FileColor::Green, "绿色", Color32::from_rgb(88, 202, 135)),
    (FileColor::Blue, "蓝色", Color32::from_rgb(91, 167, 251)),
    (FileColor::Purple, "紫色", Color32::from_rgb(186, 133, 248)),
    (FileColor::Gray, "灰色", Color32::from_rgb(171, 181, 196)),
];

fn file_color_swatch(color: FileColor) -> Color32 {
    FILE_COLORS
        .iter()
        .find(|(mark, _, _)| *mark == color)
        .map_or(gray(171), |(_, _, swatch)| *swatch)
}

fn paint_file_color(painter: &Painter, at: Pos2, mark: Option<FileColor>) {
    if let Some(mark) = mark {
        let badge = Rect::from_center_size(at, Vec2::splat(11.));
        painter.rect_filled(badge, 3, gray(26));
        painter.rect_filled(badge.shrink(1.5), 2, file_color_swatch(mark));
    }
}
struct Look {
    files: Vec<Item>,
    index: usize,
    page: u32,
    #[cfg(windows)]
    media: Option<crate::preview::media::Playback>,
}
const FILTERS: [&str; 9] = [
    "全部",
    "文件夹",
    "文档",
    "图片",
    "视频",
    "音频",
    "压缩包",
    "应用",
    "其他",
];

#[derive(Default, Debug, PartialEq)]
pub(super) enum DirectoryState {
    #[default]
    Ready,
    Loading,
    Partial(usize),
    Failed(std::io::ErrorKind),
}

impl DirectoryState {
    pub(super) fn accept(
        &mut self,
        result: std::io::Result<crate::library::DirectoryListing>,
    ) -> Vec<Item> {
        match result {
            Ok(listing) => {
                *self = if listing.skipped == 0 {
                    Self::Ready
                } else {
                    Self::Partial(listing.skipped)
                };
                listing.items
            }
            Err(error) => {
                *self = Self::Failed(error.kind());
                Vec::new()
            }
        }
    }

    pub(super) fn blocked(&self) -> bool {
        matches!(self, Self::Loading | Self::Failed(_))
    }

    fn message(&self) -> String {
        use std::io::ErrorKind;
        match self {
            Self::Ready => String::new(),
            Self::Loading => tr("正在加载…"),
            Self::Partial(count) => format!("有 {count} 个项目无法读取，列表可能不完整"),
            Self::Failed(ErrorKind::PermissionDenied) => "没有读取此文件夹的权限".into(),
            Self::Failed(ErrorKind::NotFound) => "找不到此文件夹，请检查目录路径或磁盘连接".into(),
            Self::Failed(_) => "无法读取此文件夹，请检查访问权限或磁盘连接".into(),
        }
    }
}

#[derive(Default, Debug, PartialEq)]
pub(super) enum PanelDrop {
    #[default]
    Blocked,
    Blank,
    Folder(PathBuf),
}

#[derive(Default)]
pub struct Files {
    pub(super) directory: DirectoryState,
    pub(super) visible_paths: Vec<PathBuf>,
    cache: Cache,
    groups: groups::Store,
    #[cfg(windows)]
    inline: Option<(PathBuf, crate::preview::media::Playback)>,
    inline_visible: bool,
    mode: Mode,
    sort: Option<(usize, bool)>,
    order: FileOrder,
    filter: usize,
    signature: String,
    select_first_result: bool,
    linked: bool,
    subfolders: bool,
    query: String,
    status: String,
    search_loading: bool,
    selected: HashSet<PathBuf>,
    selected_groups: HashMap<PathBuf, Vec<PathBuf>>,
    anchor: Option<PathBuf>,
    range_end: Option<PathBuf>,
    mark: Option<(Pos2, HashSet<PathBuf>)>,
    drag_paths: Vec<PathBuf>,
    target: Option<String>,
    folder_target: Option<PathBuf>,
    drag_area: Option<Rect>,
    drop_position: Pos2,
    pub(super) panel_drop: PanelDrop,
    menu: Option<Menu>,
    look: Option<Look>,
    action: Option<Action>,
    tags: Vec<Tag>,
}
// The list is rebuilt on refresh, so a pointer or a length alone cannot identify it.
// Cache indices only. All actions and card data use the latest entries.
#[derive(Default)]
struct FileOrder {
    keys: Vec<(PathBuf, u64, bool)>,
    field: usize,
    labels: Option<[String; 2]>,
    indices: Vec<usize>,
    mostly_apps: bool,
}
impl FileOrder {
    fn sorted<'a>(&mut self, items: &'a [Item], (field, desc): (usize, bool)) -> Vec<&'a Item> {
        let labels = (field == 3).then(|| [tr("应用"), tr("文件夹")]);
        let value = |i: &Item| match field {
            0 | 3 => 0,
            2 => i.size,
            _ => i.modified,
        };
        if self.field != field
            || self.labels != labels
            || !self
                .keys
                .iter()
                .map(|(p, n, d)| (p.as_os_str(), *n, *d))
                .eq(items
                    .iter()
                    .map(|i| (i.path.as_os_str(), value(i), i.is_dir)))
        {
            self.keys = items
                .iter()
                .map(|i| (i.path.clone(), value(i), i.is_dir))
                .collect();
            self.labels = labels;
            self.field = field;
            self.mostly_apps = !items.is_empty()
                && items.iter().filter(|i| app(&i.path)).count() * 5 >= items.len() * 3;
            self.indices.clear();
            self.indices.extend(0..items.len());
            match field {
                0 => self
                    .indices
                    .sort_by_cached_key(|&i| filename(&items[i]).to_lowercase()),
                3 => self.indices.sort_by_cached_key(|&i| label(&items[i])),
                _ => self.indices.sort_by_key(|&i| value(&items[i])),
            }
        }
        let mut rows: Vec<_> = self.indices.iter().map(|&i| &items[i]).collect();
        if desc {
            rows.reverse();
        }
        rows
    }
}
fn color(tags: &[Tag], name: &str) -> Color32 {
    tags.iter().find(|t| t.name == name).map_or(gray(123), |t| {
        let [r, g, b] = t.color;
        Color32::from_rgb(r, g, b)
    })
}
fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
    Rect::from_min_size(pos2(x, y), vec2(w.max(0.), h.max(0.)))
}
fn shape(p: &Painter, r: Rect, radius: u8, bg: Color32, border: Color32) {
    p.rect(
        r,
        radius,
        bg,
        Stroke::new(1_f32, border),
        StrokeKind::Inside,
    );
}
fn line(p: &Painter, a: Pos2, b: Pos2, c: Color32) {
    p.line_segment([a, b], (1.2, c));
}
fn text(
    p: &Painter,
    x: f32,
    y: f32,
    s: impl AsRef<str>,
    size: f32,
    c: Color32,
    bold: bool,
) -> Rect {
    p.text(
        pos2(x, y),
        Align2::LEFT_CENTER,
        s.as_ref(),
        font(size, bold),
        c,
    )
}
fn center(p: &Painter, at: Pos2, s: impl AsRef<str>, size: f32, c: Color32, bold: bool) {
    p.text(at, Align2::CENTER_CENTER, s.as_ref(), font(size, bold), c);
}
fn width(p: &Painter, s: &str, size: f32, bold: bool) -> f32 {
    p.layout_no_wrap(s.to_owned(), font(size, bold), gray(255))
        .size()
        .x
}
fn clipped(p: &Painter, r: Rect, s: &str, size: f32, c: Color32, bold: bool) {
    if r.width() < 3. {
        return;
    }
    let mut job = text::LayoutJob::simple_singleline(s.to_owned(), font(size, bold), c);
    job.wrap.max_width = r.width();
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    let g = p.layout_job(job);
    p.galley(pos2(r.left(), r.center().y - g.size().y / 2.), g, c);
}
fn button(ui: &Ui, r: Rect, s: &str, active: bool) -> bool {
    let res = ui
        .interact(
            r,
            ui.id().with((s, r.left().to_bits(), r.top().to_bits())),
            Sense::click(),
        )
        .on_hover_cursor(CursorIcon::PointingHand);
    let h = res.hovered();
    shape(
        ui.painter(),
        r,
        7,
        gray(if active {
            60
        } else if h {
            49
        } else {
            35
        }),
        gray(if active { 116 } else { 57 }),
    );
    if s == "×" {
        for d in [-1., 1.] {
            let v = vec2(4., 4. * d);
            line(ui.painter(), r.center() - v, r.center() + v, gray(190));
        }
    } else {
        center(
            ui.painter(),
            r.center(),
            s,
            11.5,
            gray(if h || active { 247 } else { 181 }),
            active,
        );
    }
    res.clicked()
}
fn folder(p: &Painter, at: Pos2, w: f32, c: Color32) {
    let pts = [
        (-0.5, -0.38),
        (-0.14, -0.38),
        (-0.04, -0.25),
        (0.5, -0.25),
        (0.5, 0.39),
        (-0.5, 0.39),
        (-0.5, -0.38),
    ];
    p.add(Shape::line(
        pts.iter().map(|(x, y)| at + vec2(x * w, y * w)).collect(),
        Stroke::new(1.3_f32, c),
    ));
}
fn grid(p: &Painter, at: Pos2, mode: Mode, c: Color32) {
    if mode == Mode::List {
        for i in [-4., 0., 4.] {
            line(p, at + vec2(-5., i), at + vec2(5., i), c);
        }
    } else {
        let n = if mode == Mode::Large { 2 } else { 3 };
        let step = 12. / n as f32;
        for i in 0..n {
            for j in 0..n {
                p.rect_stroke(
                    rect(
                        at.x - 5. + step * i as f32,
                        at.y - 5. + step * j as f32,
                        step - 2.,
                        step - 2.,
                    ),
                    1,
                    Stroke::new(1_f32, c),
                    StrokeKind::Middle,
                );
            }
        }
    }
}
fn filename(item: &Item) -> String {
    let path = &item.path;
    if app(path) && !item.is_dir {
        path.file_stem()
    } else {
        path.file_name()
    }
    .unwrap_or(path.as_os_str())
    .to_string_lossy()
    .into_owned()
}
fn app_caption(p: &Painter, bounds: Rect, y: f32, name: &str) {
    let w = width(p, name, 11., false).min(bounds.width() - 6.);
    clipped(
        p,
        rect(bounds.center().x - w / 2., y, w + 1., 16.),
        name,
        11.,
        gray(228),
        false,
    );
}
fn bytes(n: u64) -> String {
    if n < 1024 {
        return format!("{n} B");
    }
    let mut v = n as f64;
    for unit in ["KB", "MB", "GB", "TB", "PB", "EB"] {
        v /= 1024.;
        if v < 1024. {
            return if v < 100. {
                format!("{v:.1} {unit}")
            } else {
                format!("{v:.0} {unit}")
            };
        }
    }
    String::new()
}
fn date(n: u64) -> String {
    if n == 0 {
        return String::new();
    }
    let Some(dt) = chrono::DateTime::from_timestamp(n as i64, 0) else {
        return String::new();
    };
    let dt = dt.with_timezone(&chrono::Local);
    if dt.date_naive() == chrono::Local::now().date_naive() {
        format!("{} {}", tr("今天"), dt.format("%H:%M"))
    } else {
        dt.format("%m-%d %H:%M").to_string()
    }
}
fn label(item: &Item) -> String {
    if item.is_dir {
        tr("文件夹")
    } else if app(&item.path) {
        tr("应用")
    } else {
        let e = ext(&item.path);
        if e.is_empty() {
            "FILE".into()
        } else {
            e.to_ascii_uppercase().chars().take(8).collect()
        }
    }
}
fn details(item: &Item) -> String {
    if item.is_dir {
        tr("文件夹")
    } else if app(&item.path) {
        tr("快捷方式")
    } else {
        bytes(item.size)
    }
}
fn photo(p: &Painter, r: Rect, t: &TextureHandle, cover: bool) {
    let mut uv = Rect::from_min_max(Pos2::ZERO, pos2(1., 1.));
    let scale = r.size() / t.size_vec2();
    let dest = if cover {
        uv = Rect::from_center_size(pos2(0.5, 0.5), scale / scale.x.max(scale.y));
        r
    } else {
        Rect::from_center_size(r.center(), t.size_vec2() * scale.x.min(scale.y))
    };
    p.image(t.id(), dest, uv, Color32::WHITE);
}
#[cfg(windows)]
fn playback_time(data: &crate::preview::media::FrameData) -> String {
    let seconds = |t: i64| format!("{}:{:02}", t / 600000000, t / 10000000 % 60);
    format!("{} / {}", seconds(data.position), seconds(data.duration))
}

#[cfg(windows)]
fn timeline(
    ui: &Ui,
    p: &Painter,
    media: &crate::preview::media::Playback,
    track: Rect,
    id: Id,
    compact: bool,
) {
    let data = &media.data;
    let (pad, radius, bg, fg) = if compact {
        (4., 2, 99, 238)
    } else {
        (5., 3, 68, 207)
    };
    let hit = ui.interact(track.expand(pad), id, Sense::click_and_drag());
    let mut fraction = (data.position as f32 / data.duration.max(1) as f32).clamp(0., 1.);
    if data.duration > 0
        && track.width() > 0.
        && (hit.clicked() || hit.dragged() || hit.drag_stopped())
    {
        if let Some(at) = hit.interact_pointer_pos() {
            fraction = ((at.x - track.left()) / track.width()).clamp(0., 1.);
            media.send(crate::preview::media::Cmd::Seek(fraction));
        }
    }
    p.rect_filled(track, radius, gray(bg));
    p.rect_filled(
        rect(
            track.left(),
            track.top(),
            track.width() * fraction,
            track.height(),
        ),
        radius,
        gray(fg),
    );
}

fn thumbnail(p: &Painter, r: Rect, item: &Item, data: Option<&Content>, large: bool) {
    let p = &p.with_clip_rect(r);
    let mid = r.center();
    let tiny = r.height() < 50.;
    let side = if tiny {
        26.
    } else if large {
        42.
    } else {
        36.
    };
    if let Some(Content::Picture(tex, _)) = data {
        if app(&item.path) {
            photo(
                p,
                Rect::from_center_size(mid, Vec2::splat(side)),
                tex,
                false,
            );
        } else {
            photo(p, r, tex, ext(&item.path) != "pdf");
        }
        return;
    }
    if matches!(data, Some(Content::Retrying | Content::Unavailable)) {
        let msg = if matches!(data, Some(Content::Retrying)) {
            "稍后重试"
        } else {
            "无法读取"
        };
        center(p, mid, msg, if tiny { 8.5 } else { 12. }, gray(173), false);
        return;
    }
    if matches!(data, Some(Content::BlankWeb)) {
        center(
            p,
            mid,
            if tiny {
                "预览为空"
            } else {
                "静态预览为空"
            },
            if tiny { 8.5 } else { 12. },
            gray(173),
            false,
        );
        return;
    }
    if item.is_dir {
        folder(
            p,
            mid - vec2(0., if tiny { 0. } else { 10. }),
            if tiny { 17. } else { 26. },
            gray(195),
        );
        if !tiny {
            if let Some(Content::Directory {
                text,
                partial,
                truncated,
            }) = data
            {
                let summary = if *partial {
                    "部分项目无法读取".to_owned()
                } else if text.is_empty() {
                    "空文件夹".to_owned()
                } else {
                    let mut names = text.lines().take(2).collect::<Vec<_>>().join(" · ");
                    if *truncated || text.lines().nth(2).is_some() {
                        names.push_str(" …");
                    }
                    names
                };
                clipped(
                    p,
                    rect(r.left() + 12., mid.y + 12., r.width() - 24., 18.),
                    &summary,
                    10.,
                    gray(143),
                    false,
                );
            }
        }
        return;
    }
    let e = label(item);
    let media = crate::preview::media_kind(&e);
    if let Some(Content::Sheet(rows)) = data {
        let bounds = Rect::from_center_size(mid, r.size() * vec2(0.84, 0.82));
        p.rect_filled(bounds, 5, gray(239));
        let pp = p.with_clip_rect(bounds);
        pp.rect_filled(
            rect(bounds.left(), bounds.top(), bounds.width(), 16.),
            CornerRadius {
                nw: 5,
                ne: 5,
                ..Default::default()
            },
            Color32::from_rgb(31, 110, 69),
        );
        text(
            &pp,
            bounds.left() + 4.,
            bounds.top() + 8.,
            &e,
            8.,
            gray(255),
            true,
        );
        let w = bounds.width() / rows.iter().map(Vec::len).max().unwrap_or(1).clamp(1, 4) as f32;
        for (i, row) in rows.iter().take(6).enumerate() {
            for (j, cell) in row.iter().take(4).enumerate() {
                let cell_box = rect(
                    bounds.left() + j as f32 * w,
                    bounds.top() + 16. + i as f32 * 13.,
                    w,
                    13.,
                );
                shape(
                    &pp,
                    cell_box,
                    0,
                    gray(if i % 2 == 0 { 233 } else { 245 }),
                    gray(219),
                );
                clipped(&pp, cell_box.shrink(2.), cell, 7.4, gray(40), i == 0);
            }
        }
    } else if let Some(Content::Text(s)) = data {
        let paper = Rect::from_center_size(mid, r.size() * vec2(0.66, 0.84));
        p.rect_filled(paper, 5, Color32::from_rgb(236, 236, 234));
        let d = if tiny { 5. } else { 12. };
        let corner = paper.right_top();
        let a = corner - vec2(d, 0.);
        let b = corner + vec2(0., d);
        p.add(Shape::convex_polygon(
            vec![a, b, corner],
            gray(31),
            Stroke::NONE,
        ));
        p.add(Shape::convex_polygon(
            vec![a, b, a + vec2(0., d)],
            gray(201),
            Stroke::NONE,
        ));
        if !tiny {
            text(
                p,
                paper.left() + 9.,
                paper.top() + 12.,
                &e,
                9.,
                gray(108),
                true,
            );
            let inner = paper.shrink2(vec2(9., 6.));
            let g = p.layout(
                s.chars().take(220).collect(),
                font(8., false),
                gray(34),
                inner.width(),
            );
            p.with_clip_rect(inner)
                .galley(inner.min + vec2(0., 16.), g, gray(34));
        }
    } else if media == Some(crate::preview::MediaKind::Audio) {
        let k = if tiny { 0.52 } else { 1. };
        p.circle(mid, 28. * k, gray(41), Stroke::new(1_f32, gray(74)));
        p.circle_filled(mid, 21. * k, gray(30));
        for (x, y) in [(-6., 7.), (6., 5.)] {
            let a = mid + vec2(x, y) * k;
            p.circle_stroke(a, 2.7 * k, Stroke::new(1.5_f32, gray(205)));
            line(p, a + vec2(2.7, 0.) * k, a + vec2(2.7, -13.) * k, gray(205));
        }
        line(
            p,
            mid + vec2(-3.3, -6.) * k,
            mid + vec2(8.7, -8.) * k,
            gray(205),
        );
    } else {
        let a = mid - vec2(0., if tiny { 0. } else { 8. });
        if app(&item.path) {
            grid(p, a, Mode::Large, gray(184));
            return;
        }
        p.rect_stroke(
            Rect::from_center_size(a, vec2(18., 16.)),
            3,
            Stroke::new(1.6_f32, gray(157)),
            StrokeKind::Middle,
        );
        if media == Some(crate::preview::MediaKind::Video) {
            p.add(Shape::convex_polygon(
                vec![a + vec2(-2., -3.), a + vec2(4., 0.), a + vec2(-2., 3.)],
                gray(160),
                Stroke::NONE,
            ));
        } else {
            for y in [-4., 0., 4.] {
                line(p, a + vec2(-3., y), a + vec2(3., y), gray(157));
            }
            if matches!(e.as_str(), "ZIP" | "RAR" | "7Z") {
                line(p, a - vec2(0., 8.), a + vec2(0., 8.), gray(155));
            }
        }
        if !tiny {
            center(p, mid + vec2(0., 17.), &e, 10., gray(124), true);
        }
    }
}

impl Files {
    pub(super) fn web_blank_ready(&self) -> bool {
        self.cache.web_blank_ready()
    }

    pub fn web_ready(&self) -> bool {
        self.cache.web_ready()
    }
    pub fn dragging(&self) -> bool {
        !self.drag_paths.is_empty()
    }
    pub fn drag_target(
        &mut self,
        name: Option<String>,
        folder: Option<PathBuf>,
        bounds: Rect,
        position: Pos2,
    ) {
        self.drop_position = position;
        self.target = name;
        self.folder_target = folder;
        self.drag_area = Some(bounds.expand(3.));
        self.panel_drop = PanelDrop::Blocked;
    }
    pub(super) fn search_filter(&self) -> &'static str {
        FILTERS[self.filter]
    }

    pub fn configure(
        &mut self,
        linked: bool,
        subfolders: bool,
        query: &str,
        index_status: &str,
        search_loading: bool,
    ) {
        self.search_loading = search_loading;
        self.linked = linked;
        self.subfolders = subfolders;
        query.clone_into(&mut self.query);
        index_status.clone_into(&mut self.status);
    }
    pub(super) fn poll_previews(&mut self, ctx: &Context) {
        self.cache.poll(ctx);
    }
    pub(super) fn finish_previews(&mut self, ctx: &Context) {
        self.cache.finish_frame(ctx);
    }
    pub(super) fn invalidate_previews(&mut self) {
        self.cache.invalidate();
    }

    pub fn hide(&mut self) {
        #[cfg(windows)]
        {
            self.inline = None;
        }
        self.look = None;
        self.menu = None;
        self.groups.panel = None;
        self.mark = None;
        self.drag_paths.clear();
        self.signature.clear();
        self.visible_paths.clear();
        self.panel_drop = PanelDrop::Blocked;
        self.order = FileOrder::default();
        self.clear_selection();
        self.filter = 0;
        self.directory = DirectoryState::Ready;
    }
    pub(super) fn change_view(&mut self, preserve_drag: bool) {
        let payload = if preserve_drag {
            std::mem::take(&mut self.drag_paths)
        } else {
            Vec::new()
        };
        self.hide();
        self.drag_paths = payload;
    }
    pub fn active(&self) -> bool {
        self.look.is_some()
            || self.menu.is_some()
            || self.groups.panel.is_some()
            || self.mark.is_some()
            || self.dragging()
    }
    fn clear_selection(&mut self) {
        self.selected.clear();
        self.selected_groups.clear();
        self.anchor = None;
        self.range_end = None;
    }

    fn focus_path(&self) -> Option<&PathBuf> {
        self.range_end.as_ref().or(self.anchor.as_ref())
    }

    fn focus_index(&self, items: &[&Item]) -> Option<usize> {
        let path = self.focus_path()?;
        items.iter().position(|it| &it.path == path)
    }
    fn selection(&mut self, index: usize, items: &[&Item], mods: Modifiers) {
        let p = &items[index].path;
        if !mods.command && !mods.ctrl {
            self.selected.clear()
        }
        self.range_end = None;
        if mods.shift {
            // Keep one end fixed. Each arrow press moves the other end, even
            // after sorting or refreshing the list between key presses.
            let a = self
                .anchor
                .as_ref()
                .and_then(|path| items.iter().position(|item| &item.path == path))
                .unwrap_or(index);
            self.anchor = Some(items[a].path.clone());
            self.range_end = Some(p.clone());
            for ent in &items[a.min(index)..=a.max(index)] {
                self.selected.insert(ent.path.clone());
            }
        } else if self.selected.remove(p) {
            if self.anchor.as_ref() == Some(p) {
                self.anchor = items
                    .iter()
                    .find(|i| self.selected.contains(&i.path))
                    .map(|i| i.path.clone());
            }
        } else {
            self.anchor = Some(p.clone());
            self.selected.insert(p.clone());
        }
    }
    fn count_groups(&self, tiles: &groups::Tiles<'_>) -> usize {
        tiles.keys().filter(|p| self.selected.contains(*p)).count()
    }

    // A tile uses its first shortcut's path. Reusing that path after folding
    // or unfolding can change the files affected by a drag or tag action.
    fn group_selection_changed(&self, tiles: &groups::Tiles<'_>) -> bool {
        !self.selected.is_empty()
            && (self.count_groups(tiles) != self.selected_groups.len()
                || self.selected_groups.iter().any(|(head, members)| {
                    tiles
                        .get(head)
                        .is_none_or(|tile| tile.children.iter().map(|i| &i.path).ne(members))
                })
                || tiles.values().any(|tile| {
                    tile.children
                        .iter()
                        .skip(1)
                        .any(|i| self.selected.contains(&i.path))
                }))
    }

    fn remember_groups(&mut self, tiles: &groups::Tiles<'_>) {
        self.selected_groups
            .retain(|p, _| self.selected.contains(p));
        if self.selected.is_empty() {
            return;
        }
        for (head, tile) in tiles {
            if self.selected.contains(head) && !self.selected_groups.contains_key(head) {
                self.selected_groups.insert(
                    head.clone(),
                    tile.children.iter().map(|i| i.path.clone()).collect(),
                );
            }
        }
    }

    // A tile's path belongs to its first member. Never delete that member,
    // expand the group, or silently drop the group from a mixed selection.
    fn recycle_count(&self, tiles: &groups::Tiles<'_>, clicked: Option<&PathBuf>) -> Option<usize> {
        if let Some(path) = clicked.filter(|path| !self.selected.contains(*path)) {
            return (!tiles.contains_key(path)).then_some(1);
        }
        (!self.selected.is_empty() && self.count_groups(tiles) == 0).then_some(self.selected.len())
    }

    fn show_menu(&mut self, file: &Item, at: Pos2, tags: bool) {
        self.menu = Some(Menu {
            file: Some(file.clone()),
            at,
            page: if tags {
                MenuPage::Tags
            } else {
                MenuPage::Actions
            },
        });
    }
    fn preview(&mut self, index: usize, items: &[&Item]) {
        if index < items.len() {
            #[cfg(windows)]
            {
                self.inline = None;
            }
            self.look = Some(Look {
                files: items.iter().map(|i| (**i).clone()).collect(),
                index,
                page: 0,
                #[cfg(windows)]
                media: None,
            });
            self.menu = None;
        }
    }
    fn header(
        &mut self,
        ui: &Ui,
        r: Rect,
        title: &str,
        items: &[Item],
        search: bool,
        back: bool,
    ) -> f32 {
        let p = ui.painter();
        let can_create = !search && (self.linked || back) && !self.directory.blocked();
        let narrow = !search && r.width() < if can_create { 820. } else { 735. };
        let y = r.top() + 26.;
        let bar_y = if narrow { y + 33. } else { y };
        let mut x = r.right() - 16.;
        if button(ui, rect(x - 29., y - 13., 29., 26.), "×", false) {
            self.action = Some(Action::Close)
        }
        x -= 34.;
        let add = tr(if search {
            "刷新索引"
        } else {
            "+ 添文件"
        });
        let w = width(p, &add, 11.5, false) + 20.;
        if button(ui, rect(x - w, y - 13., w, 26.), &add, false) {
            self.action = Some(if search { Action::Refresh } else { Action::Add })
        }
        x -= w + 5.;
        if can_create {
            let title = tr("新建文件夹");
            let w = width(p, &title, 11.5, false) + 20.;
            if button(ui, rect(x - w, y - 13., w, 26.), &title, false) {
                self.action = Some(Action::NewFolder);
            }
            x -= w + 5.;
        }
        let first = x;
        if !search {
            if narrow {
                x = r.right() - 16.
            }
            let (which, desc) = self.sort.unwrap_or((1, true));
            let space = (x - r.left() - 32.).min(405.);
            let compact = space < 373.;
            for (n, s) in ["名称", "修改时间", "大小", "类型"]
                .iter()
                .enumerate()
                .rev()
            {
                let active = which == n;
                let mut label = tr(s);
                if active {
                    label.push_str(if desc { " ↓" } else { " ↑" })
                }
                let w = width(p, &label, 11.5, active) + if compact { 12. } else { 20. };
                x -= w;
                if button(ui, rect(x, bar_y - 13., w, 26.), &label, active) {
                    self.sort = Some((n, if active { !desc } else { n == 1 || n == 2 }))
                }
                x -= 5.;
            }
            x -= 3.;
            line(p, pos2(x, bar_y - 7.), pos2(x, bar_y + 7.), gray(53));
            x -= 11.;
            let bw = ((x - r.left() - 20.) / 3.).clamp(20., 54.);
            x -= bw * 3. + 4.;
            shape(
                p,
                rect(x, bar_y - 13., bw * 3. + 4., 26.),
                7,
                gray(35),
                gray(57),
            );
            for (j, (s, m)) in [
                ("大窗", Mode::Large),
                ("小窗", Mode::Small),
                ("列表", Mode::List),
            ]
            .into_iter()
            .enumerate()
            {
                let b = rect(x + 3. + j as f32 * bw, bar_y - 10., bw - 2., 20.);
                let resp = ui
                    .interact(b, Id::new(("mode", j)), Sense::click())
                    .on_hover_cursor(CursorIcon::PointingHand);
                let active = self.mode == m;
                if active || resp.hovered() {
                    p.rect_filled(b, 5, gray(if active { 71 } else { 46 }));
                }
                let c = gray(if active { 255 } else { 158 });
                let show = bw > 47.;
                grid(p, b.center() - vec2(if show { 13. } else { 0. }, 0.), m, c);
                if show {
                    center(p, b.center() + vec2(8., 0.), tr(s), 11., c, active);
                }
                if resp.clicked() {
                    self.mode = m;
                }
            }
        }
        if narrow {
            x = first
        }
        let mut left = r.left() + 16.;
        if back {
            if button(ui, rect(left, y - 13., 28., 26.), "←", false) {
                self.action = Some(Action::Back)
            }
            left += 35.;
        }
        let at = pos2(left + 7., y);
        if search {
            p.circle_stroke(at - vec2(1., 1.), 4.5, Stroke::new(1.5_f32, gray(205)));
            line(p, at + vec2(2., 2.), at + vec2(6., 6.), gray(205));
        } else if self.tags.iter().any(|t| t.name == title) {
            p.circle_filled(at, 7., color(&self.tags, title));
        } else if self.linked {
            folder(p, at, 13., gray(195))
        } else {
            grid(p, at, Mode::Large, gray(209))
        }
        left += 23.;
        let title = if search {
            tr("全盘极速搜索")
        } else {
            tr(title)
        };
        let title_w = width(p, &title, 14., true).min((x - left - 10.).max(0.));
        clipped(
            p,
            rect(left, y - 11., title_w + 1., 22.),
            &title,
            14.,
            gray(243),
            true,
        );
        left += title_w + 9.;
        let mut stats = format!("{} {}", items.len(), tr("个"));
        if !search {
            let total = items.iter().fold(0u64, |acc, i| acc.saturating_add(i.size));
            if total > 0 {
                stats += &format!(" · {}", bytes(total));
            }
        }
        let sw = width(p, &stats, 11., false) + 14.;
        if !self.directory.blocked() && left + sw < x - 4. {
            p.rect_filled(rect(left, y - 8., sw, 17.), 9, gray(43));
            center(p, pos2(left + sw / 2., y), stats, 11., gray(157), false);
        }
        let mut top = bar_y + 26.;
        line(p, pos2(r.left(), top), pos2(r.right(), top), gray(45));
        if search {
            left = r.left() + 14.;
            top += 7.;
            for (i, s) in FILTERS.iter().enumerate() {
                let label = tr(s);
                let w = width(p, &label, 11.5, false) + 18.;
                if left + w > r.right() - 14. {
                    left = r.left() + 14.;
                    top += 28.;
                }
                let b = rect(left, top, w, 24.);
                let a = self.filter == i;
                let res = ui
                    .interact(b, Id::new(("filter", i)), Sense::click())
                    .on_hover_cursor(CursorIcon::PointingHand);
                if a || res.hovered() {
                    shape(
                        p,
                        b,
                        6,
                        gray(if a { 55 } else { 44 }),
                        gray(if a { 86 } else { 44 }),
                    );
                }
                center(
                    p,
                    b.center(),
                    label,
                    11.5,
                    gray(if a { 255 } else { 155 }),
                    a,
                );
                if res.clicked() {
                    self.filter = i;
                    self.action = Some(Action::Filter);
                    self.clear_selection();
                }
                left += w + 4.;
            }
            clipped(
                p,
                rect(left + 6., top, r.right() - left - 17., 24.),
                &self.status,
                11.,
                gray(136),
                false,
            );
            top += 31.;
            line(p, pos2(r.left(), top), pos2(r.right(), top), gray(43));
        }
        top
    }
    #[cfg(windows)]
    fn inline_player(
        &mut self,
        ui: &Ui,
        thumb: Rect,
        item: &Item,
        hover: bool,
        list: bool,
    ) -> bool {
        use crate::preview::media::Playback;
        let same = self
            .inline
            .as_ref()
            .is_some_and(|(path, _)| path == &item.path);
        if !same && !hover || item.is_dir || !ui.is_rect_visible(thumb) {
            return false;
        }
        let Some(kind) = crate::preview::media_kind(&ext(&item.path)) else {
            return false;
        };
        let p = ui.painter().with_clip_rect(thumb);
        let mid = thumb.center();
        let mut playing = false;
        if let Some((_, media)) = self.inline.as_mut().filter(|(path, _)| *path == item.path) {
            self.inline_visible = true;
            media.poll(ui.ctx());
            if let Some(frame) = &media.picture {
                photo(&p, thumb, frame, true);
            }
            let state = &media.data;
            playing = state.playing;
            if !list {
                let base = thumb.bottom() - 10.;
                p.rect_filled(
                    rect(thumb.left(), base - 10., thumb.width(), 20.),
                    0,
                    Color32::from_black_alpha(170),
                );
                if state.failed {
                    center(
                        &p,
                        pos2(mid.x, base),
                        "点击重试 · 双击打开",
                        10.,
                        gray(225),
                        false,
                    );
                } else {
                    let stamp = playback_time(state);
                    let size = width(&p, &stamp, 9., false);
                    let range = rect(
                        thumb.left() + 8.,
                        base - 1.5,
                        (thumb.width() - size - 25.).max(12.),
                        3.,
                    );
                    timeline(
                        ui,
                        &p,
                        media,
                        range,
                        ui.id().with(("card-seek", &item.path)),
                        true,
                    );
                    text(&p, range.right() + 8., base, stamp, 9., gray(238), false);
                }
            }
        }
        if hover && self.look.is_none() && self.menu.is_none() && self.groups.panel.is_none() {
            let d = if list {
                22.
            } else if self.mode == Mode::Large {
                40.
            } else {
                34.
            };
            let hit = ui
                .interact(
                    Rect::from_center_size(mid, Vec2::splat(d)),
                    ui.id().with(("play-card", &item.path)),
                    Sense::click(),
                )
                .on_hover_cursor(CursorIcon::PointingHand);
            p.circle(
                mid,
                d / 2.,
                Color32::from_black_alpha(196),
                Stroke::new(1_f32, gray(if hit.hovered() { 196 } else { 131 })),
            );
            let size = d * 0.16;
            if playing {
                for off in [-0.75, 0.25] {
                    p.rect_filled(
                        rect(mid.x + size * off, mid.y - size, size / 2., size * 2.),
                        1,
                        gray(246),
                    );
                }
            } else {
                p.add(Shape::convex_polygon(
                    vec![
                        mid + vec2(-size * 0.75, -size),
                        mid + vec2(size * 1.12, 0.),
                        mid + vec2(-size * 0.75, size),
                    ],
                    gray(246),
                    Stroke::NONE,
                ));
            }
            if hit.clicked() {
                let start = || {
                    Playback::start(
                        ui.ctx(),
                        item.path.clone(),
                        kind,
                        crate::preview::media::VideoView::Card,
                    )
                };
                if !same {
                    self.inline = Some((item.path.clone(), start()));
                }
                self.inline_visible = true;
                if let Some((_, player)) = &mut self.inline {
                    player.toggle(start);
                }
                ui.ctx().request_repaint();
            }
        }
        same
    }
    #[allow(clippy::too_many_arguments)]
    fn card(
        &mut self,
        ui: &Ui,
        r: Rect,
        ent: &Item,
        apps: bool,
        search: bool,
        hover: bool,
        mark: Option<FileColor>,
    ) {
        let p = ui.painter();
        let selected = self.selected.contains(&ent.path);
        let multi = self.selected.len() > 1;
        let name = filename(ent);
        if search {
            if selected || hover {
                shape(
                    p,
                    r,
                    8,
                    gray(if selected { 49 } else { 40 }),
                    gray(if selected { 79 } else { 40 }),
                );
            }
            let icon = rect(r.left() + 10., r.center().y - 13., 26., 26.);
            shape(p, icon, 6, gray(45), gray(59));
            if ent.is_dir {
                folder(p, icon.center(), 12., gray(228))
            } else {
                center(
                    p,
                    icon.center(),
                    label(ent).chars().take(4).collect::<String>(),
                    9.,
                    gray(184),
                    true,
                );
            }
            paint_file_color(p, icon.right_top() + vec2(-2., 2.), mark);
            let x = r.left() + 46.;
            let right = r.right() - if hover || selected { 147. } else { 10. };
            let avail = (right - x - if r.width() > 540. { 156. } else { 8. }).max(4.);
            let y = r.center().y;
            let line_box = rect(x, y - 17., avail, 17.);
            let cp = p.with_clip_rect(line_box);
            let mut job = text::LayoutJob::default();
            let hay = name.to_ascii_lowercase();
            let mut marks = Vec::new();
            for key in self.query.split_whitespace().take(12) {
                if let Some(s) = hay.find(&key.to_ascii_lowercase()) {
                    marks.push((s, s + key.len()));
                }
            }
            marks.sort_unstable();
            let normal = TextFormat::simple(font(12.5, false), gray(242));
            let mut start = 0;
            for (s, end) in marks {
                if s < start {
                    continue;
                }
                job.append(&name[start..s], 0., normal.clone());
                job.append(
                    &name[s..end],
                    0.,
                    TextFormat {
                        color: Color32::from_rgb(254, 240, 138),
                        background: Color32::from_rgba_unmultiplied(250, 204, 21, 60),
                        ..normal.clone()
                    },
                );
                start = end;
            }
            job.append(&name[start..], 0., normal);
            let galley = cp.layout_job(job);
            let end = x + galley.size().x + 7.;
            cp.galley(line_box.min, galley, gray(242));
            if !ent.tag.is_empty() && end + 60. < line_box.right() {
                cp.circle_filled(pos2(end + 4., y - 8.), 3., color(&self.tags, &ent.tag));
                text(&cp, end + 11., y - 8., &ent.tag, 10., gray(180), false);
            }
            clipped(
                p,
                rect(x, y + 1., avail, 16.),
                &ent.path
                    .parent()
                    .unwrap_or_else(|| std::path::Path::new(""))
                    .to_string_lossy(),
                10.5,
                gray(140),
                false,
            );
            if r.width() > 540. {
                text(p, right - 141., y, details(ent), 11., gray(145), false);
                text(p, right - 80., y, date(ent.modified), 11., gray(145), false);
            }
            return;
        }
        let list = self.mode == Mode::List;
        if !apps || selected || hover {
            shape(
                p,
                r,
                if list { 10 } else { 11 },
                gray(if selected {
                    40
                } else if hover && (list || apps) {
                    35
                } else {
                    26
                }),
                gray(if selected {
                    174
                } else if hover {
                    84
                } else {
                    47
                }),
            );
        }
        let thumb = if list {
            rect(r.left() + 8., r.top() + 7., 56., 38.)
        } else {
            rect(
                r.left() + 1.,
                r.top() + 1.,
                r.width() - 2.,
                r.height()
                    - if apps {
                        24.
                    } else if self.mode == Mode::Small {
                        46.
                    } else {
                        51.
                    },
            )
        };
        if !apps {
            p.rect_filled(
                thumb,
                CornerRadius {
                    nw: if list { 7 } else { 10 },
                    ne: if list { 7 } else { 10 },
                    sw: if list { 7 } else { 0 },
                    se: if list { 7 } else { 0 },
                },
                gray(22),
            );
        }
        thumbnail(
            p,
            thumb,
            ent,
            self.cache.request(
                ent,
                None,
                if hover || selected && ui.is_rect_visible(r) {
                    Priority::Hovered
                } else if ui.is_rect_visible(r) {
                    Priority::Visible
                } else {
                    Priority::Nearby
                },
            ),
            self.mode == Mode::Large,
        );
        #[cfg(windows)]
        let inline = self.inline_player(ui, thumb, ent, hover, list);
        #[cfg(windows)]
        let audio_only = inline
            && self.inline.as_ref().is_some_and(|(_, player)| {
                !player.data.failed && player.data.video_issue.is_some()
            });
        #[cfg(not(windows))]
        let (inline, audio_only) = (false, false);
        if selected && multi {
            let at = thumb.min + vec2(13., 13.);
            p.circle_filled(at, 8., gray(246));
            line(p, at + vec2(-4., 0.), at + vec2(-1., 3.), gray(24));
            line(p, at + vec2(-1., 3.), at + vec2(4., -3.), gray(24));
        } else if !self.linked && (!apps || hover) {
            let at = thumb.min + Vec2::splat(if list { 8. } else { 13. });
            let radius = if list || apps { 4. } else { 6. };
            p.circle(at, radius + 1., gray(22), Stroke::new(1_f32, gray(82)));
            p.circle_filled(at, radius - 0.5, color(&self.tags, &ent.tag));
        }
        let marker = if list {
            thumb.left_bottom() + vec2(8., -7.)
        } else {
            thumb.left_top()
                + vec2(
                    if selected && multi || !self.linked && (!apps || hover) {
                        32.
                    } else {
                        13.
                    },
                    13.,
                )
        };
        paint_file_color(p, marker, mark);
        if list {
            let y = r.center().y;
            clipped(
                p,
                rect(
                    r.left() + 75.,
                    y - 11.,
                    r.width() - if hover { 362. } else { 285. },
                    22.,
                ),
                &name,
                12.,
                gray(239),
                true,
            );
            let x = r.right() - if hover { 272. } else { 196. };
            if audio_only {
                text(p, x, y, "仅音频 · 双击外部打开", 10.5, gray(200), false);
            } else if r.width() > 402. && !(hover && crate::preview::html(&ent.path)) {
                clipped(
                    p,
                    rect(x, y - 9., 44., 18.),
                    &label(ent),
                    10.,
                    gray(161),
                    true,
                );
                text(p, x + 47., y, details(ent), 10.5, gray(136), false);
                text(p, x + 106., y, date(ent.modified), 10.5, gray(136), false);
            }
        } else if apps {
            app_caption(p, r, thumb.bottom() + 1., &name);
        } else {
            let kind = label(ent);
            let size = details(ent);
            let date = date(ent.modified);
            let sw = width(p, &kind, 9.5, true) + 12.;
            let badge = rect(thumb.right() - sw - 7., thumb.bottom() - 21., sw, 15.);
            if !(inline || hover && crate::preview::html(&ent.path)) {
                p.rect_filled(badge, 4, Color32::from_black_alpha(181));
                center(p, badge.center(), kind, 9.5, gray(214), true);
            }
            let side = if self.mode == Mode::Small { 9. } else { 11. };
            clipped(
                p,
                rect(
                    r.left() + side,
                    thumb.bottom() + 5.,
                    r.width() - 2. * side,
                    18.,
                ),
                &name,
                if self.mode == Mode::Small { 11.5 } else { 12. },
                gray(239),
                true,
            );
            let y = r.bottom() - 15.;
            if audio_only {
                text(
                    p,
                    r.left() + side,
                    y,
                    "仅音频 · 双击外部打开",
                    10.5,
                    gray(200),
                    false,
                );
                return;
            }
            text(p, r.left() + side, y, &size, 10.5, gray(136), false);
            if width(p, &size, 10.5, false) + width(p, &date, 10.5, false) + 2. * side + 5.
                < r.width()
            {
                p.text(
                    pos2(r.right() - side, y),
                    Align2::RIGHT_CENTER,
                    date,
                    font(10.5, false),
                    gray(136),
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn ui(
        &mut self,
        ui: &mut Ui,
        r: Rect,
        title: &str,
        items: &[Item],
        library: &Library,
        search: bool,
        can_back: bool,
    ) -> Option<Action> {
        self.inline_visible = false;
        let mut visible = 0;
        let pending = self.action.take();
        let tags = &library.tags;
        if !self
            .tags
            .iter()
            .map(|t| (&t.name, t.color))
            .eq(tags.iter().map(|t| (&t.name, t.color)))
        {
            self.tags = tags.to_vec();
        }
        let signature = format!(
            "{}-{search}-{title}-{}-{}",
            self.linked,
            self.filter,
            if search { self.query.as_str() } else { "" }
        );
        if self.signature != signature {
            self.clear_selection();
            self.select_first_result = search;
            self.groups.panel = None;
            self.mark = None;
            self.signature = signature;
        }
        let mut top = self.header(ui, r, title, items, search, can_back);
        if !items.is_empty() && matches!(self.directory, DirectoryState::Partial(_)) {
            clipped(
                ui.painter(),
                rect(r.left() + 16., top + 6., r.width() - 104., 22.),
                &self.directory.message(),
                12.,
                Color32::from_rgb(235, 185, 113),
                false,
            );
            if button(
                ui,
                rect(r.right() - 74., top + 5., 58., 24.),
                &tr("重试"),
                false,
            ) {
                self.action = Some(Action::Refresh);
            }
            top += 34.;
        }
        let mut sorted = if search {
            items.iter().collect()
        } else {
            self.order.sorted(items, self.sort.unwrap_or((1, true)))
        };
        let apps =
            !search && self.mode != Mode::List && (self.order.mostly_apps || title == tr("应用"));
        let grouping = apps && !self.linked && !can_back;
        let tiles = if grouping {
            self.groups.fold(&mut sorted)
        } else {
            groups::Tiles::new()
        };
        if self.group_selection_changed(&tiles) {
            self.clear_selection();
            self.menu = None;
            self.mark = None;
        }
        let selected_count = self.selected.len();
        if self.selected.len() == 1 {
            self.selected
                .retain(|p| sorted.iter().any(|i| i.path == *p));
        } else if !self.selected.is_empty() {
            let valid: HashSet<_> = sorted.iter().map(|i| &i.path).collect();
            self.selected.retain(|p| valid.contains(p));
        }
        if self
            .range_end
            .as_ref()
            .is_some_and(|p| !self.selected.contains(p))
        {
            self.range_end = None;
        }
        if self
            .anchor
            .as_ref()
            .is_some_and(|p| !self.selected.contains(p))
        {
            self.anchor = self.range_end.take();
        }
        // A background refresh can remove the focused row between key-down
        // and dispatch. Never redirect the action to another file or subset.
        let lost_selection = search && self.selected.len() != selected_count;
        if lost_selection {
            self.clear_selection();
        }
        if self.select_first_result && !sorted.is_empty() {
            self.selection(0, &sorted, Modifiers::NONE);
            self.select_first_result = false;
        }
        let footer = r.bottom() - 33.;
        let body = rect(r.left() + 2., top + 1., r.width() - 4., footer - top - 2.);
        let mut area = ui.new_child(UiBuilder::new().max_rect(body).id_salt("file-body"));
        area.set_clip_rect(body.intersect(ui.clip_rect()));
        let (pad, gap, min) = if search {
            (6., 2., 0.)
        } else if apps {
            if self.mode == Mode::Large {
                (14., 8., 92.)
            } else {
                (14., 6., 80.)
            }
        } else {
            match self.mode {
                Mode::Small => (14., 10., 156.),
                Mode::Large => (14., 15., 238.),
                Mode::List => (14., 6., 0.),
            }
        };
        let cols = if min == 0. {
            1
        } else {
            (((body.width() - pad * 2. + gap) / (min + gap)).floor() as usize).max(1)
        };
        let w = (body.width() - pad * 2. - gap * (cols - 1) as f32) / cols as f32;
        let h = if search {
            48.
        } else if apps {
            if self.mode == Mode::Large {
                82.
            } else {
                76.
            }
        } else if self.mode == Mode::List {
            52.
        } else {
            (w - 2.) * 0.625 + if self.mode == Mode::Small { 46. } else { 51. }
        };
        let (pointer, mods, pressed, released) = ui.input(|i| {
            (
                i.pointer.interact_pos(),
                i.modifiers,
                i.pointer.primary_pressed(),
                i.pointer.primary_released(),
            )
        });
        if ui.is_enabled() && ui.input(|i| i.key_pressed(Key::Escape)) {
            self.drag_paths.clear();
        }
        let was_dragging = self.dragging();
        let external =
            ui.input(|i| !i.raw.hovered_files.is_empty() || !i.raw.dropped_files.is_empty());
        let group_drag = grouping
            && was_dragging
            && self.target.is_none()
            && self.folder_target.is_none()
            && self.drag_paths.iter().all(|p| app(p));
        // Only the content area may accept a drop. Refine this default after
        // hit-testing the actual cards, before dispatching either drag source.
        self.panel_drop = if (external || was_dragging)
            && !self.directory.blocked()
            && body.shrink2(vec2(8., 1.)).contains(self.drop_position)
        {
            PanelDrop::Blank
        } else {
            PanelDrop::Blocked
        };
        // Raw egui input is shared even when a modal has disabled this panel.
        let enabled = ui.is_enabled()
            && !lost_selection
            && self.look.is_none()
            && self.menu.is_none()
            && self.groups.panel.is_none();
        let key = |k| enabled && ui.input(|i| i.key_pressed(k));
        if enabled
            && !was_dragging
            && !ui.ctx().wants_keyboard_input()
            && mods.is_none()
            && ui.input(|i| {
                i.events.iter().any(|e| {
                    matches!(
                        e,
                        Event::Key {
                            key: Key::Delete,
                            pressed: true,
                            repeat: false,
                            ..
                        }
                    )
                })
            })
            && self.recycle_count(&tiles, None).is_some()
        {
            self.action = Some(Action::Recycle(self.selected.iter().cloned().collect()));
        }
        let mut scroll = None;
        if !sorted.is_empty() {
            let step = if key(Key::ArrowUp) {
                -(cols as isize)
            } else if key(Key::ArrowDown) {
                cols as isize
            } else if !search && key(Key::ArrowLeft) {
                -1
            } else if !search && key(Key::ArrowRight) {
                1
            } else {
                0
            };
            if step != 0 {
                let idx = self
                    .focus_index(&sorted)
                    .map_or(0, |i| i.saturating_add_signed(step))
                    .min(sorted.len() - 1);
                self.selection(idx, &sorted, mods);
                scroll = Some(idx);
            }
            if !search && key(Key::A) && mods.command {
                self.selected = sorted.iter().map(|i| i.path.clone()).collect();
            }
            if key(Key::Enter) {
                if let Some(path) = self.focus_path() {
                    if let Some(tile) = tiles.get(path) {
                        self.groups.open(tile, false);
                    } else {
                        self.action = Some(Action::Open(path.clone()));
                    }
                }
            }
        }
        let mut hover_idx = None;
        if sorted.is_empty() {
            let p = area.painter();
            let x = body.center().x;
            if self.directory != DirectoryState::Ready {
                let y = body.top() + 94.;
                center(
                    p,
                    pos2(x, y),
                    self.directory.message(),
                    13.,
                    gray(204),
                    false,
                );
                if self.directory != DirectoryState::Loading
                    && button(&area, rect(x - 37., y + 19., 74., 28.), &tr("重试"), false)
                {
                    self.action = Some(Action::Refresh);
                }
            } else if search {
                center(
                    p,
                    pos2(x, body.top() + 58.),
                    if self.search_loading {
                        self.status.clone()
                    } else {
                        crate::skin::t("searchEmpty")
                    },
                    12.,
                    gray(138),
                    false,
                );
            } else {
                let y = body.top() + 94.;
                let tile = Rect::from_center_size(pos2(x, y), Vec2::splat(44.));
                shape(p, tile, 12, gray(35), gray(51));
                folder(p, tile.center(), 16., gray(124));
                center(
                    p,
                    pos2(x, y + 41.),
                    format!("「{}」{}", tr(title), tr("里还没有文件")),
                    13.,
                    gray(204),
                    false,
                );
                let msg = tr(if self.linked {
                    "此本地文件夹为空，可直接把文件拖到这里放入该目录。"
                } else {
                    "直接把桌面或文件夹中的文件拖到这里，或者点右上角「添文件」/ 左下角「一键整理桌面」即可收纳。"
                });
                let mut job = text::LayoutJob::simple(
                    msg,
                    font(11.5, false),
                    gray(127),
                    380_f32.min(body.width() - 20.),
                );
                job.halign = Align::Center;
                let galley = p.layout_job(job);
                p.galley(pos2(x, y + 59.), galley, gray(127));
            }
        } else {
            let scroll_id = if search { "results" } else { title };
            ScrollArea::vertical()
                .auto_shrink([false, false])
                .drag_to_scroll(false)
                .id_salt((scroll_id, self.filter))
                .show_viewport(&mut area, |ui, viewport| {
                    let origin = ui.max_rect().min;
                    let row_count = sorted.len().div_ceil(cols);
                    ui.set_min_height(row_count as f32 * (h + gap) + pad * 2. - gap);
                    let bounds = |i: usize| {
                        rect(
                            origin.x + pad + (i % cols) as f32 * (w + gap),
                            origin.y + pad + (i / cols) as f32 * (h + gap),
                            w,
                            h,
                        )
                    };
                    if let Some(i) = scroll {
                        ui.scroll_to_rect(bounds(i), None);
                    }
                    let start = ((viewport.min.y - pad) / (h + gap)).floor().max(0.) as usize;
                    let end = (viewport.max.y / (h + gap)).ceil() as usize + 1;
                    for i in (start * cols)..(end * cols).min(sorted.len()) {
                        let item = sorted[i];
                        let cell = bounds(i);
                        if !self.linked && cell.intersects(body) {
                            if let Some(old) = self.visible_paths.get_mut(visible) {
                                if old != &item.path {
                                    old.clone_from(&item.path);
                                }
                            } else {
                                self.visible_paths.push(item.path.clone());
                            }
                            visible += 1;
                        }
                        let resp = ui
                            .interact(cell, ui.id().with(&item.path), Sense::click_and_drag())
                            .on_hover_cursor(CursorIcon::PointingHand);
                        let over = resp.contains_pointer();
                        if over {
                            hover_idx = Some(i);
                        }
                        let cell = if over && !search && self.mode != Mode::List {
                            cell.translate(vec2(0., -2.))
                        } else {
                            cell
                        };
                        let tile = tiles.get(&item.path);
                        if let Some(t) = tile {
                            self.tile(ui, cell, t, over, self.selected.contains(&item.path));
                        } else {
                            self.card(
                                ui,
                                cell,
                                item,
                                apps,
                                search,
                                over,
                                library.file_color(&item.path),
                            );
                        }
                        if !enabled {
                            continue;
                        }
                        if (external || was_dragging)
                            && body.intersect(cell).contains(self.drop_position)
                        {
                            if !item.is_dir
                                || tile.is_some()
                                || self.drag_paths.contains(&item.path)
                                || self.directory.blocked()
                            {
                                self.panel_drop = PanelDrop::Blocked;
                            } else {
                                self.panel_drop = PanelDrop::Folder(item.path.clone());
                                shape(
                                    ui.painter(),
                                    cell,
                                    11,
                                    Color32::from_rgba_unmultiplied(33, 139, 255, 42),
                                    Color32::from_rgb(89, 174, 255),
                                );
                            }
                        }
                        if group_drag
                            && app(&item.path)
                            && !item.is_dir
                            && !self.drag_paths.contains(&item.path)
                            && !self.selected.contains(&item.path)
                            && pointer.is_some_and(|pos| {
                                body.contains(pos)
                                    && cell.shrink2(vec2(cell.width() * 0.14, 6.)).contains(pos)
                            })
                        {
                            shape(
                                ui.painter(),
                                cell,
                                11,
                                Color32::from_white_alpha(25),
                                gray(167),
                            );
                            if released && self.groups.merge(&item.path, &self.drag_paths) {
                                self.clear_selection();
                                ui.ctx().request_repaint();
                            }
                        }
                        if (resp.drag_started() || resp.secondary_clicked() && tile.is_none())
                            && !self.selected.contains(&item.path)
                        {
                            self.selection(i, &sorted, Modifiers::NONE);
                        }
                        if resp.drag_started() {
                            let paths = groups::expand(&self.selected, &tiles);
                            if mods.alt {
                                self.action = Some(Action::Drag(paths));
                            } else {
                                self.drag_paths = paths;
                            }
                        }
                        if let Some(t) = tile {
                            if resp.secondary_clicked()
                                || resp.clicked() && !mods.ctrl && !mods.shift && !mods.command
                            {
                                self.groups.open(t, resp.secondary_clicked());
                                self.clear_selection();
                            } else if resp.clicked() {
                                self.selection(i, &sorted, mods);
                            }
                            resp.on_hover_text(format!(
                                "{}\n单击打开分组 · 右键重命名或解散",
                                t.name
                            ));
                            continue;
                        }
                        if resp.clicked() {
                            self.selection(i, &sorted, mods)
                        }
                        if resp.double_clicked() {
                            self.action = Some(Action::Open(item.path.clone()));
                        }
                        if resp.secondary_clicked() {
                            self.show_menu(item, pointer.unwrap_or(cell.center()), false);
                        }
                        if search && (over || self.selected.contains(&item.path)) {
                            for (idx, title) in ["打开", "定位", "预览"].iter().enumerate() {
                                if button(
                                    ui,
                                    rect(
                                        cell.right() - 50. - 44. * idx as f32,
                                        cell.center().y - 11.,
                                        40.,
                                        22.,
                                    ),
                                    &tr(title),
                                    false,
                                ) {
                                    match idx {
                                        0 => self.action = Some(Action::Open(item.path.clone())),
                                        1 => self.action = Some(Action::Reveal(item.path.clone())),
                                        _ => self.preview(i, &sorted),
                                    }
                                }
                            }
                        } else if !search {
                            let list = self.mode == Mode::List;
                            let loc = if list {
                                cell.min + vec2(16., 15.)
                            } else {
                                cell.min + vec2(14., 14.)
                            };
                            if !self.linked
                                && (!apps || over)
                                && self.selected.len() <= 1
                                && ui
                                    .interact(
                                        Rect::from_center_size(loc, Vec2::splat(16.)),
                                        ui.id().with(("color", i)),
                                        Sense::click(),
                                    )
                                    .clicked()
                            {
                                self.show_menu(item, loc, true);
                            }
                            if over {
                                let b = rect(
                                    cell.right() - 31.,
                                    if list {
                                        cell.center().y - 12.
                                    } else {
                                        cell.top() + 7.
                                    },
                                    24.,
                                    24.,
                                );
                                if button(ui, b, "⋯", false) {
                                    self.show_menu(item, b.left_bottom(), false);
                                }
                                if !apps && button(ui, b.translate(vec2(-28., 0.)), "⌕", false) {
                                    self.preview(i, &sorted);
                                }
                                let grab = b.translate(vec2(if apps { -28. } else { -56. }, 0.));
                                let drag = ui
                                    .interact(grab, ui.id().with(("export", i)), Sense::drag())
                                    .on_hover_cursor(CursorIcon::Grab)
                                    .on_hover_text("拖出到桌面或其他软件");
                                shape(ui.painter(), grab, 7, gray(36), gray(74));
                                center(ui.painter(), grab.center(), "↗", 13., gray(219), false);
                                if drag.drag_started() {
                                    if !self.selected.contains(&item.path) {
                                        self.selection(i, &sorted, Modifiers::NONE);
                                    }
                                    self.action =
                                        Some(Action::Drag(groups::expand(&self.selected, &tiles)));
                                }
                            }
                        }
                        if !item.is_dir
                            && !apps
                            && !search
                            && over
                            && !was_dragging
                            && crate::preview::html(&item.path)
                        {
                            let b = if self.mode == Mode::List {
                                rect(cell.right() - 191., cell.center().y - 12., 94., 24.)
                            } else {
                                rect(cell.center().x - 47., cell.bottom() - 74., 94., 24.)
                            };
                            if button(ui, b, "在浏览器预览", true) {
                                self.action = Some(Action::Browser(item.path.clone()));
                            }
                        }
                        if over {
                            resp.on_hover_text(item.path.to_string_lossy().into_owned());
                        }
                    }
                    if enabled
                        && !search
                        && pressed
                        && hover_idx.is_none()
                        && pointer.is_some_and(|p| body.shrink2(vec2(8., 1.)).contains(p))
                        && ui.rect_contains_pointer(body)
                    {
                        if !mods.command && !mods.ctrl {
                            self.clear_selection();
                        }
                        self.mark =
                            Some((pointer.unwrap() - origin.to_vec2(), self.selected.clone()));
                    }
                    if let (Some((start, keep)), Some(at)) = (&self.mark, pointer) {
                        let range = Rect::from_two_pos(*start + origin.to_vec2(), at);
                        self.selected = keep.clone();
                        let mut last = None;
                        for (i, it) in sorted.iter().enumerate() {
                            if range.intersects(bounds(i)) {
                                self.selected.insert(it.path.clone());
                                last = Some(&it.path);
                            }
                        }
                        if let Some(path) = last {
                            self.anchor = Some(path.clone());
                            self.range_end = None;
                        }
                        shape(
                            ui.painter(),
                            range,
                            5,
                            Color32::from_white_alpha(33),
                            gray(191),
                        );
                        if at.y < body.top() + 15. || at.y > body.bottom() - 15. {
                            ui.scroll_to_rect(Rect::from_center_size(at, vec2(2., 64.)), None);
                        }
                    }
                });
        }
        if was_dragging && r.contains(self.drop_position) {
            self.folder_target = match &self.panel_drop {
                PanelDrop::Folder(path) => Some(path.clone()),
                PanelDrop::Blank => self.folder_target.take(),
                PanelDrop::Blocked => None,
            };
        }
        if was_dragging && enabled {
            if released {
                if let Some(folder) = &self.folder_target {
                    self.action = Some(Action::Move(self.drag_paths.clone(), folder.clone()));
                } else if let Some(target) = &self.target {
                    self.action = Some(Action::Tag(self.drag_paths.clone(), target.clone()));
                }
            } else if let Some(pos) = pointer {
                let p = ui
                    .ctx()
                    .layer_painter(LayerId::new(Order::Tooltip, Id::new("tag-drag")));
                if self.drag_area.is_some_and(|r| !r.contains(pos))
                    && ui.input(|i| i.pointer.primary_down())
                {
                    self.action = Some(Action::Drag(std::mem::take(&mut self.drag_paths)));
                }
                let count = self.drag_paths.len();
                if count != 0 {
                    let msg = if let Some(folder) = &self.folder_target {
                        format!("移动 {count} 项到 {}", crate::leaf(folder))
                    } else if let Some(t) = &self.target {
                        format!("更改标签 · {count} → {t}")
                    } else {
                        format!("{count} {}", tr("个"))
                    };
                    let b = rect(
                        pos.x + 13.,
                        pos.y + 8.,
                        width(&p, &msg, 12., true) + 24.,
                        28.,
                    );
                    shape(&p, b, 10, gray(45), gray(129));
                    center(&p, b.center(), msg, 12., gray(245), true);
                }
            }
        }
        if released || !ui.input(|i| i.pointer.primary_down()) {
            self.mark = None;
        }
        if key(Key::Space) && (!search || !ui.ctx().wants_keyboard_input()) {
            if let Some(i) = hover_idx.or_else(|| self.focus_index(&sorted)) {
                if let Some(tile) = sorted.get(i).and_then(|item| tiles.get(&item.path)) {
                    self.groups.open(tile, false);
                } else {
                    self.preview(i, &sorted);
                }
                ui.input_mut(|input| {
                    input.consume_key(mods, Key::Space);
                });
            }
        }
        let p = ui.painter();
        line(p, pos2(r.left(), footer), pos2(r.right(), footer), gray(44));
        let x = r.left() + 16.;
        let y = footer + 17.;
        self.remember_groups(&tiles);
        if let Some(message) = &self.groups.error {
            clipped(
                p,
                rect(x, y - 10., r.width() - 32., 20.),
                message,
                11.,
                Color32::LIGHT_RED,
                false,
            );
        } else if self.selected.len() > 1 {
            let stat = tr("已选 {n} 项").replace("{n}", &self.selected.len().to_string());
            text(p, x, y, stat, 11., gray(245), true);
            if button(ui, rect(x + 84., y - 11., 78., 22.), &tr("取消选择"), false) {
                self.clear_selection();
            }
            if !self.linked
                && !search
                && button(
                    ui,
                    rect(x + 170., y - 11., 104., 22.),
                    &tr("移至标签 ▾"),
                    false,
                )
            {
                if let Some(item) = sorted.iter().find(|i| self.selected.contains(&i.path)) {
                    self.show_menu(item, pos2(x + 170., y), true);
                }
            }
            if !self.selected_groups.is_empty() {
                clipped(
                    p,
                    rect(x + 286., y - 9., r.width() - 318., 18.),
                    GROUP_DELETE_HINT,
                    11.,
                    gray(183),
                    false,
                );
            }
        } else {
            let mode = if search {
                String::new()
            } else if self.linked {
                tr("本地映射")
            } else if self.subfolders {
                tr("按标签分文件夹")
            } else {
                tr("单目录标签索引")
            };
            let hint = tr(if self.directory.blocked() {
                "读入目录后可以添加文件夹和拖入文件"
            } else if search {
                "↑↓ 选择 · 回车打开 · 空格快速预览 · 拖动任意行直接拖入微信 / 桌面 / 软件"
            } else if !self.selected_groups.is_empty() {
                GROUP_DELETE_HINT
            } else if grouping {
                "空白处拖动可框选多个 · 拖到另一应用中间合并分组 · 拖到左侧标签跨分类移动 · 双击启动"
            } else {
                "拖到文件夹移动 · 拖到标签分类 · 空格预览 · Delete 删除"
            });
            let space = width(p, &mode, 11., false);
            clipped(
                p,
                rect(x, y - 9., r.width() - 44. - space, 18.),
                &hint,
                11.,
                gray(133),
                false,
            );
            text(p, r.right() - space - 16., y, mode, 11., gray(133), false);
        }
        if released || !ui.input(|i| i.pointer.primary_down()) {
            self.drag_paths.clear();
        }
        if enabled
            && (self.linked || can_back)
            && !self.directory.blocked()
            && !search
            && !was_dragging
            && hover_idx.is_none()
            && self.menu.is_none()
            && ui.input(|i| i.pointer.button_clicked(PointerButton::Secondary))
        {
            if let Some(at) =
                pointer.filter(|pos| body.contains(*pos) && ui.rect_contains_pointer(body))
            {
                self.menu = Some(Menu {
                    at,
                    file: None,
                    page: MenuPage::Actions,
                });
            }
        }
        if ui.is_enabled() {
            self.popup(ui, r, &sorted, search, &tiles, library);
            self.expanded_group(ui, r, &tiles);
        }
        self.visible_paths.truncate(visible);
        let action = pending.or_else(|| self.action.take());
        #[cfg(windows)]
        if !self.inline_visible
            || self.groups.panel.is_some()
            || self.look.is_some()
            || matches!((&action, &self.inline), (Some(Action::Open(file)), Some((playing, _))) if file == playing)
        {
            self.inline = None;
        }
        action
    }
    fn popup(
        &mut self,
        ui: &Ui,
        r: Rect,
        sorted: &[&Item],
        search: bool,
        tiles: &groups::Tiles<'_>,
        library: &Library,
    ) {
        let Some(mut menu) = self.menu.take() else {
            return;
        };
        let mut close = false;
        if ui.input(|i| i.key_pressed(Key::Escape)) {
            return;
        }
        let can_tag = !self.linked && !search;
        let batch = self.selected.len() > 1
            && menu
                .file
                .as_ref()
                .is_some_and(|f| self.selected.contains(&f.path));
        // Restore and Forget target one exact record, never a parent directory
        // or the first member of a batch. Legacy records can lack a restore ID.
        let record = menu
            .file
            .as_ref()
            .filter(|_| !batch && matches!(menu.page, MenuPage::Actions))
            .filter(|file| library.has_record(&file.path));
        let can_restore = record.is_some_and(|item| library.has_origin(&item.path));
        // Only existing records can lose a tag. Named tags also accept
        // unrecorded children, and create references for them.
        let can_untag = matches!(menu.page, MenuPage::Tags)
            && if batch {
                let records: HashSet<_> = library
                    .items
                    .iter()
                    .map(|i| crate::library::path_key(&i.path))
                    .collect();
                self.selected.iter().all(|path| {
                    records.contains(&crate::library::path_key(path))
                        && tiles.get(path).is_none_or(|tile| {
                            tile.children
                                .iter()
                                .all(|i| records.contains(&crate::library::path_key(&i.path)))
                        })
                })
            } else {
                menu.file
                    .as_ref()
                    .is_some_and(|i| library.has_record(&i.path))
            };
        let html = menu
            .file
            .as_ref()
            .is_some_and(|file| !file.is_dir && crate::preview::html(&file.path));
        let h = if menu.file.is_none() {
            45.
        } else {
            match menu.page {
                MenuPage::Tags => (self.tags.len() + usize::from(can_untag)) as f32 * 28. + 18.,
                MenuPage::FileColors => (FILE_COLORS.len() + 1) as f32 * 27. + 18.,
                MenuPage::Actions => {
                    let extra = [html, can_tag, can_restore, record.is_some()];
                    189. + 27. * extra.into_iter().filter(|show| *show).count() as f32
                        + if can_tag || record.is_some() { 6. } else { 0. }
                }
            }
        };
        let at = pos2(
            menu.at.x.min(r.right() - 203.).max(r.left()),
            menu.at.y.min(r.bottom() - h).max(r.top()),
        );
        let response = Area::new(Id::new("file-menu"))
            .order(Order::Foreground)
            .fixed_pos(at)
            .movable(false)
            .show(ui.ctx(), |ui| {
                Frame::popup(ui.style())
                    .corner_radius(11)
                    .fill(gray(35))
                    .stroke(Stroke::new(1_f32, gray(64)))
                    .show(ui, |ui| {
                        ui.set_width(183.);
                        ui.spacing_mut().item_spacing.y = 1.;
                        let row = |ui: &mut Ui, label: &str, dot: Option<Color32>, danger: bool| {
                            let (b, res) = ui.allocate_exact_size(vec2(183., 26.), Sense::click());
                            if res.hovered() {
                                ui.painter().rect_filled(b, 6, gray(57));
                            }
                            if let Some(c) = dot {
                                ui.painter()
                                    .circle_filled(b.left_center() + vec2(13., 0.), 5., c);
                            }
                            clipped(
                                ui.painter(),
                                rect(
                                    b.left() + if dot.is_some() { 26. } else { 10. },
                                    b.top(),
                                    151.,
                                    26.,
                                ),
                                label,
                                12.,
                                if danger {
                                    Color32::from_rgb(255, 127, 118)
                                } else {
                                    gray(229)
                                },
                                false,
                            );
                            res.on_hover_cursor(CursorIcon::PointingHand).clicked()
                        };
                        let Some(path) = menu.file.as_ref().map(|file| file.path.clone()) else {
                            if row(ui, &tr("新建文件夹"), None, false) {
                                self.action = Some(Action::NewFolder);
                                close = true;
                            }
                            return;
                        };
                        let marked_batch = || {
                            if batch {
                                groups::expand(&self.selected, tiles)
                            } else {
                                vec![path.clone()]
                            }
                        };
                        if matches!(menu.page, MenuPage::FileColors) {
                            ScrollArea::vertical()
                                .max_height(r.height().min(237.))
                                .show(ui, |ui| {
                                    for (mark, name, swatch) in FILE_COLORS {
                                        if row(ui, &tr(name), Some(swatch), false) {
                                            self.action =
                                                Some(Action::ColorMark(marked_batch(), Some(mark)));
                                            close = true;
                                        }
                                    }
                                    if row(ui, &tr("清除颜色标记"), None, false) {
                                        self.action = Some(Action::ColorMark(marked_batch(), None));
                                        close = true;
                                    }
                                });
                        } else if matches!(menu.page, MenuPage::Tags) {
                            ScrollArea::vertical()
                                .max_height(r.height().min(352.))
                                .show(ui, |ui| {
                                    for name in self
                                        .tags
                                        .iter()
                                        .map(|t| t.name.as_str())
                                        .chain(can_untag.then_some(""))
                                    {
                                        if row(
                                            ui,
                                            &tr(if name.is_empty() { "未归类" } else { name }),
                                            Some(color(&self.tags, name)),
                                            false,
                                        ) {
                                            self.action =
                                                Some(Action::Tag(marked_batch(), name.to_owned()));
                                            close = true;
                                        }
                                    }
                                });
                        } else {
                            if row(ui, &tr("打开"), None, false) {
                                self.action = Some(Action::Open(path.clone()));
                                close = true;
                            }
                            if html && row(ui, "在浏览器预览", None, false) {
                                self.action = Some(Action::Browser(path.clone()));
                                close = true;
                            }
                            if row(ui, &tr("在资源管理器中定位"), None, false) {
                                self.action = Some(Action::Reveal(path.clone()));
                                close = true;
                            }
                            if row(ui, &tr("快速预览（空格）"), None, false) {
                                if let Some(i) = sorted.iter().position(|i| i.path == path) {
                                    self.preview(i, sorted);
                                }
                                close = true;
                            }
                            if row(ui, &tr("复制完整路径"), None, false) {
                                ui.ctx().copy_text(path.to_string_lossy().into_owned());
                                close = true;
                            }
                            if row(
                                ui,
                                &tr("颜色标记…"),
                                library.file_color(&path).map(file_color_swatch),
                                false,
                            ) {
                                menu.page = MenuPage::FileColors;
                            }
                            if can_tag || record.is_some() {
                                ui.separator();
                                if can_tag && row(ui, &tr("移至标签 ▾"), None, false) {
                                    menu.page = MenuPage::Tags;
                                }
                                if can_restore && row(ui, &tr("还原到原位置"), None, false) {
                                    self.action = Some(Action::Restore(path.clone()));
                                    close = true;
                                }
                                if record.is_some() && row(ui, &tr("仅从收纳箱移除"), None, false)
                                {
                                    self.action = Some(Action::Forget(path.clone()));
                                    close = true;
                                }
                            }
                            ui.separator();
                            if let Some(count) = self.recycle_count(tiles, Some(&path)) {
                                let label = if count > 1 {
                                    format!("删除 {count} 项到回收站…")
                                } else {
                                    "删除到回收站…   Del".into()
                                };
                                if row(ui, &label, None, true) {
                                    self.action = Some(Action::Recycle(if count > 1 {
                                        self.selected.iter().cloned().collect()
                                    } else {
                                        vec![path]
                                    }));
                                    close = true;
                                }
                            } else {
                                ui.add_enabled(
                                    false,
                                    Label::new(RichText::new(GROUP_DELETE_HINT).size(11.)),
                                );
                            }
                        }
                    });
            });
        if !close && !response.response.clicked_elsewhere() {
            self.menu = Some(menu);
        }
    }
    pub fn overlay(&mut self, ui: &mut Ui, screen: Rect) -> bool {
        if !ui.is_enabled() {
            return false;
        }
        let Some(mut look) = self.look.take() else {
            return false;
        };
        let mut close = ui.input(|i| i.key_pressed(Key::Escape) || i.key_pressed(Key::Space));
        let w = (screen.width() - 64.).clamp(280., 920.);
        let h = (screen.height() - 64.).clamp(200., 680.);
        let pos = screen.center() - vec2(w, h) / 2.;
        let id = Id::new("quick-look");
        let modal = Modal::new(id)
            .area(
                Area::new(id)
                    .fixed_pos(pos)
                    .movable(false)
                    .order(Order::Foreground),
            )
            .frame(
                Frame::NONE
                    .fill(gray(32))
                    .corner_radius(16)
                    .stroke(Stroke::new(1_f32, gray(68))),
            )
            .show(ui.ctx(), |ui| {
                let (panel, _) = ui.allocate_exact_size(vec2(w, h), Sense::hover());
                let p = ui.painter();
                let y = panel.top() + 24.;
                let x = panel.right() - 14.;
                if button(ui, rect(x - 26., y - 13., 26., 26.), "×", false) {
                    close = true;
                }
                let prev = button(ui, rect(x - 243., y - 13., 26., 26.), "‹", false)
                    || ui.input(|i| i.key_pressed(Key::ArrowLeft));
                let next = button(ui, rect(x - 166., y - 13., 26., 26.), "›", false)
                    || ui.input(|i| i.key_pressed(Key::ArrowRight));
                let len = look.files.len();
                if next || prev {
                    look.index = (look.index + if next { 1 } else { len - 1 }) % len;
                    look.page = 0;
                    #[cfg(windows)]
                    {
                        look.media = None;
                    }
                }
                let file = &look.files[look.index];
                center(
                    p,
                    pos2(x - 192., y),
                    format!("{} / {}", look.index + 1, len),
                    11.,
                    gray(158),
                    false,
                );
                if button(ui, rect(x - 136., y - 13., 50., 26.), &tr("打开"), false) {
                    self.action = Some(Action::Open(file.path.clone()));
                    close |= file.is_dir;
                    #[cfg(windows)]
                    if look.media.is_some() {
                        close = true;
                    }
                }
                if button(ui, rect(x - 81., y - 13., 50., 26.), &tr("定位"), false) {
                    self.action = Some(Action::Reveal(file.path.clone()));
                }
                p.circle_filled(
                    pos2(panel.left() + 20., y),
                    6.,
                    color(&self.tags, &file.tag),
                );
                let title = filename(file);
                let avail = w - 306.;
                clipped(
                    p,
                    rect(panel.left() + 34., y - 12., avail, 24.),
                    &title,
                    13.5,
                    gray(242),
                    true,
                );
                let start = width(p, &title, 13.5, true) + 44.;
                if start + 90. < w - 263. {
                    text(
                        p,
                        panel.left() + start,
                        y,
                        format!("{} · {}", label(file), details(file)),
                        11.,
                        gray(140),
                        false,
                    );
                }
                let stage = rect(panel.left() + 1., panel.top() + 48., w - 2., h - 49.);
                p.rect_filled(
                    stage,
                    CornerRadius {
                        sw: 15,
                        se: 15,
                        ..Default::default()
                    },
                    gray(20),
                );
                let inner = stage.shrink(12.);
                #[cfg(windows)]
                if !file.is_dir {
                    if let Some(kind) = crate::preview::media_kind(&ext(&file.path)) {
                        use crate::preview::media::Playback;
                        let start = || {
                            Playback::start(
                                ui.ctx(),
                                file.path.clone(),
                                kind,
                                crate::preview::media::VideoView::QuickLook,
                            )
                        };
                        let media = look.media.get_or_insert_with(start);
                        media.poll(ui.ctx());
                        let video_box = rect(
                            inner.left(),
                            inner.top(),
                            inner.width(),
                            inner.height() - 45.,
                        );
                        let data = &media.data;
                        let bar_y = inner.bottom() - 16.;
                        let notice = if data.failed {
                            Some("无法播放此文件")
                        } else {
                            data.video_issue.map(|issue| issue.notice())
                        };
                        if let Some(message) = notice {
                            let mid = video_box.center();
                            center(p, mid - vec2(0., 21.), message, 12., gray(205), false);
                            if button(
                                ui,
                                Rect::from_center_size(mid + vec2(0., 15.), vec2(132., 28.)),
                                "用系统播放器打开",
                                false,
                            ) {
                                self.action = Some(Action::Open(file.path.clone()));
                                close = true;
                            }
                        } else if let Some(pic) = &media.picture {
                            photo(p, video_box, pic, false)
                        } else {
                            let thumb =
                                Rect::from_center_size(video_box.center(), vec2(250., 150.));
                            thumbnail(p, thumb, file, self.cache.get(file, None), true);
                        }
                        if button(
                            ui,
                            rect(inner.left() + 8., bar_y - 13., 56., 26.),
                            &tr(if data.failed {
                                "重试"
                            } else if data.playing {
                                "暂停"
                            } else {
                                "播放"
                            }),
                            false,
                        ) {
                            media.toggle(start);
                            ui.ctx().request_repaint();
                        }
                        if media.data.failed {
                            return;
                        }
                        let track = rect(inner.left() + 80., bar_y - 3., inner.width() - 203., 6.);
                        timeline(ui, p, media, track, Id::new("media-timeline"), false);
                        center(
                            p,
                            pos2(inner.right() - 57., bar_y),
                            playback_time(&media.data),
                            11.,
                            gray(183),
                            false,
                        );
                        return;
                    }
                }
                let paused = self.cache.web_paused(file);
                let content = self.cache.get(file, Some(look.page));
                let notice = match content {
                    Some(Content::Directory {
                        truncated: true,
                        partial: true,
                        ..
                    }) => Some(("仅检查前 500 项，部分项目无法读取", true)),
                    Some(Content::Directory { partial: true, .. }) => {
                        Some(("部分项目无法读取，稍后自动重试", true))
                    }
                    Some(Content::Directory {
                        truncated: true, ..
                    }) => Some(("已显示前 500 项，打开文件夹可查看全部", false)),
                    Some(Content::Retrying | Content::Unavailable) => None,
                    _ if paused => Some(("网页截图已暂停，文件变化后将重新生成", true)),
                    _ => None,
                };
                let mut retry = false;
                let mut inner = inner;
                if let Some((msg, allow_retry)) = notice {
                    let y = inner.top();
                    let width = inner.width() - if allow_retry { 72. } else { 0. };
                    clipped(
                        p,
                        rect(inner.left() + 4., y, width, 26.),
                        msg,
                        12.,
                        gray(189),
                        false,
                    );
                    retry = allow_retry
                        && button(
                            ui,
                            rect(inner.right() - 60., y, 60., 26.),
                            &tr("重试"),
                            false,
                        );
                    inner.min.y += 32.;
                }
                match content {
                    Some(Content::Picture(tex, n)) => {
                        look.page = crate::preview::preview_page(look.page, *n);
                        if *n > 1 {
                            let base = inner.center_bottom() - vec2(0., 14.);
                            if button(ui, rect(base.x - 70., base.y - 12., 26., 24.), "‹", false)
                                || ui.input(|i| i.key_pressed(Key::PageUp))
                            {
                                look.page = look.page.saturating_sub(1);
                            }
                            if button(ui, rect(base.x + 44., base.y - 12., 26., 24.), "›", false)
                                || ui.input(|i| i.key_pressed(Key::PageDown))
                            {
                                look.page = (look.page + 1).min(n - 1);
                            }
                            center(
                                p,
                                base,
                                format!("{} / {}", look.page + 1, n),
                                11.,
                                gray(198),
                                false,
                            );
                            photo(
                                p,
                                rect(
                                    inner.left(),
                                    inner.top(),
                                    inner.width(),
                                    inner.height() - 36.,
                                ),
                                tex,
                                false,
                            );
                        } else {
                            photo(p, inner, tex, false)
                        }
                    }
                    Some(Content::Text(contents) | Content::Directory { text: contents, .. }) => {
                        let paper =
                            !file.is_dir && matches!(ext(&file.path).as_str(), "docx" | "pptx");
                        let bounds = if paper {
                            Rect::from_center_size(
                                inner.center(),
                                vec2(inner.width().min(680.), inner.height()),
                            )
                        } else {
                            inner
                        };
                        if paper {
                            p.rect_filled(bounds, 5, gray(248));
                        }
                        let mut child = ui.new_child(
                            UiBuilder::new()
                                .id_salt(&file.path)
                                .max_rect(bounds.shrink(if paper { 25. } else { 6. })),
                        );
                        ScrollArea::vertical()
                            .auto_shrink([false, false])
                            .show(&mut child, |ui| {
                                let msg = if contents.is_empty() {
                                    tr(if file.is_dir {
                                        "空文件夹"
                                    } else {
                                        "空文件"
                                    })
                                } else {
                                    contents.clone()
                                };
                                ui.add(
                                    Label::new(
                                        RichText::new(msg)
                                            .color(if paper { gray(27) } else { gray(228) })
                                            .size(14.),
                                    )
                                    .wrap()
                                    .selectable(true),
                                );
                            });
                    }
                    Some(Content::Sheet(rows)) => {
                        let mut child =
                            ui.new_child(UiBuilder::new().id_salt(&file.path).max_rect(inner));
                        let cols = rows.iter().map(Vec::len).max().unwrap_or(1);
                        child.spacing_mut().item_spacing = Vec2::ZERO;
                        ScrollArea::both().show_rows(&mut child, 27., rows.len(), |ui, range| {
                            for i in range {
                                let (line, _) = ui.allocate_exact_size(
                                    vec2(133. * cols as f32, 27.),
                                    Sense::hover(),
                                );
                                for j in 0..cols {
                                    let cell =
                                        rect(line.left() + 133. * j as f32, line.top(), 133., 27.);
                                    if !ui.is_rect_visible(cell) {
                                        continue;
                                    }
                                    let strong = i == 0;
                                    shape(
                                        ui.painter(),
                                        cell,
                                        0,
                                        if strong {
                                            Color32::from_rgb(31, 110, 69)
                                        } else if i % 2 == 0 {
                                            gray(235)
                                        } else {
                                            gray(247)
                                        },
                                        gray(205),
                                    );
                                    if let Some(val) = rows[i].get(j) {
                                        clipped(
                                            ui.painter(),
                                            cell.shrink(6.),
                                            val,
                                            12.,
                                            gray(if strong { 255 } else { 25 }),
                                            strong,
                                        );
                                        ui.interact(cell, ui.id().with((i, j)), Sense::hover())
                                            .on_hover_text(val);
                                    }
                                }
                            }
                        });
                    }
                    Some(Content::BlankWeb) => {
                        let mid = inner.center();
                        center(p, mid - vec2(0., 38.), "静态预览为空", 18., gray(217), true);
                        center(
                            &p.with_clip_rect(inner.shrink(12.)),
                            mid - vec2(0., 4.),
                            "网页可能需要脚本或外部资源才能显示内容。",
                            12.,
                            gray(162),
                            false,
                        );
                        if button(
                            ui,
                            rect(mid.x - 66., mid.y + 19., 132., 32.),
                            "在浏览器预览",
                            true,
                        ) {
                            self.action = Some(Action::Browser(file.path.clone()));
                        }
                    }
                    Some(Content::Retrying | Content::Unavailable) => {
                        let mid = inner.center();
                        let msg = if matches!(content, Some(Content::Retrying)) {
                            "文件暂时无法读取，稍后自动重试"
                        } else {
                            "无法读取，请检查路径和访问权限"
                        };
                        center(p, mid - vec2(0., 18.), msg, 13., gray(196), false);
                        retry = button(
                            ui,
                            rect(mid.x - 37., mid.y + 8., 74., 28.),
                            &tr("重试"),
                            false,
                        );
                    }
                    Some(Content::Other) => {
                        center(
                            p,
                            inner.center() - vec2(0., 24.),
                            label(file),
                            22.,
                            gray(167),
                            true,
                        );
                        center(
                            p,
                            inner.center() + vec2(0., 8.),
                            tr("此格式暂不支持快速预览，请使用「打开」查看。"),
                            12.,
                            gray(162),
                            false,
                        );
                    }
                    None => {
                        if let Some(texture) = self.cache.first_page_thumbnail(file, look.page) {
                            photo(p, inner, texture, false);
                        } else {
                            center(p, inner.center(), tr("正在加载…"), 13., gray(162), false);
                        }
                    }
                }
                if retry {
                    self.cache.retry_now(file, look.page);
                    ui.ctx().request_repaint();
                }
            });
        if !close && !modal.backdrop_response.clicked() {
            self.look = Some(look);
        }
        if self.action.is_some() {
            ui.ctx().request_repaint();
        }
        true
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    // Exercise the same raw keyboard events as the file panel under a dialog.
    fn panel_key(
        files: &mut Files,
        items: &[Item],
        search: bool,
        enabled: bool,
        key: Key,
    ) -> Option<Action> {
        panel_input(files, items, search, false, enabled, key, Modifiers::NONE)
    }

    fn panel_input(
        files: &mut Files,
        items: &[Item],
        search: bool,
        back: bool,
        enabled: bool,
        key: Key,
        modifiers: Modifiers,
    ) -> Option<Action> {
        let bounds = rect(0., 0., 960., 640.);
        let input = RawInput {
            screen_rect: Some(bounds),
            modifiers,
            events: vec![Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers,
            }],
            ..Default::default()
        };
        let mut action = None;
        let ctx = panel_context();
        let _ = ctx.run(input, |ctx| {
            CentralPanel::default().show(ctx, |ui| {
                if !enabled {
                    ui.disable();
                }
                action = files.ui(ui, bounds, "test", items, &Library::default(), search, back);
            });
        });
        action
    }

    fn panel_context() -> Context {
        let ctx = Context::default();
        let mut fonts = FontDefinitions::default();
        fonts.families.insert(
            FontFamily::Name("bold".into()),
            fonts.families[&FontFamily::Proportional].clone(),
        );
        ctx.set_fonts(fonts);
        ctx
    }

    #[test]
    fn empty_search_only_reports_no_matches_when_checks_finish() {
        let mut files = Files::default();
        let ctx = panel_context();
        let bounds = rect(0., 0., 960., 640.);
        let empty = crate::skin::t("searchEmpty");
        for (status, loading) in [("Indexing", true), ("Checking", true), ("Done", false)] {
            files.configure(false, false, "report", status, loading);
            let out = ctx.run(
                RawInput {
                    screen_rect: Some(bounds),
                    ..Default::default()
                },
                |ctx| {
                    CentralPanel::default().show(ctx, |ui| {
                        files.ui(ui, bounds, "test", &[], &Library::default(), true, false);
                    });
                },
            );
            let labels: Vec<_> = out
                .shapes
                .iter()
                .filter_map(|s| match &s.shape {
                    Shape::Text(t) => Some(t.galley.text()),
                    _ => None,
                })
                .collect();
            assert_eq!(labels.contains(&empty.as_str()), !loading, "{labels:?}");
            if loading {
                assert!(
                    labels.iter().filter(|&&s| s == status).count() >= 2,
                    "{labels:?}"
                );
            }
        }
    }

    #[test]
    fn fallback_media_icons_draw_a_triangle_for_every_video_suffix() {
        let ctx = panel_context();
        for suffix in crate::library::VIDEOS
            .split_ascii_whitespace()
            .chain(["FLV", "m4V", "WMV", "mp3", "txt", "mp4x"])
        {
            let item = Item {
                path: format!("sample.{suffix}").into(),
                ..Item::default()
            };
            let out = ctx.run(RawInput::default(), |ctx| {
                CentralPanel::default().show(ctx, |ui| {
                    thumbnail(ui.painter(), rect(0., 0., 100., 100.), &item, None, false);
                });
            });
            let triangle = out.shapes.iter().any(
                |s| matches!(&s.shape,Shape::Path(path) if path.closed && path.points.len()==3),
            );
            assert_eq!(
                triangle,
                !matches!(suffix, "mp3" | "txt" | "mp4x"),
                "{suffix}"
            );
        }
    }

    #[test]
    fn only_body_whitespace_and_folder_cards_accept_mapped_drops() {
        let bounds = rect(0., 0., 960., 640.);
        let mapped = PathBuf::from("mapped");
        let folder = mapped.join("folder");
        let mut row = Item {
            path: folder.clone(),
            is_dir: true,
            ..Default::default()
        };
        for external in [false, true] {
            for (point, directory, expected) in [
                (pos2(931., 26.), true, PanelDrop::Blocked), // close button
                (pos2(782., 26.), true, PanelDrop::Blocked), // toolbar
                (pos2(330., 620.), true, PanelDrop::Blocked), // footer
                (pos2(90., 125.), false, PanelDrop::Blocked), // regular file
                (pos2(90., 125.), true, PanelDrop::Folder(folder.clone())),
                (pos2(750., 490.), true, PanelDrop::Blank),
            ] {
                row.is_dir = directory;
                let ctx = panel_context();
                let mut files = Files {
                    linked: true,
                    ..Default::default()
                };
                let mut moved = None;
                for pressed in [true, false] {
                    let mut input = RawInput {
                        screen_rect: Some(bounds),
                        ..Default::default()
                    };
                    let at = if pressed { pos2(650., 440.) } else { point };
                    input.events.push(Event::PointerMoved(at));
                    if external {
                        if !pressed {
                            input.dropped_files.push(DroppedFile {
                                path: Some("source".into()),
                                ..Default::default()
                            });
                        }
                    } else {
                        input.events.push(Event::PointerButton {
                            pos: at,
                            button: PointerButton::Primary,
                            pressed,
                            modifiers: Modifiers::NONE,
                        });
                        if !pressed {
                            files.drag_paths = vec!["source".into()];
                        }
                    }
                    let _ = ctx.run(input, |ctx| {
                        CentralPanel::default().show(ctx, |ui| {
                            files.drag_target(None, Some(mapped.clone()), bounds, at);
                            if let Some(Action::Move(_, path)) = files.ui(
                                ui,
                                bounds,
                                "mapped",
                                std::slice::from_ref(&row),
                                &Library::default(),
                                false,
                                false,
                            ) {
                                moved = Some(path);
                            }
                        });
                    });
                }
                assert_eq!(files.panel_drop, expected, "{point:?} external={external}");
                let wanted = match expected {
                    PanelDrop::Folder(p) if !external => Some(p),
                    PanelDrop::Blank if !external => Some(mapped.clone()),
                    _ => None,
                };
                assert_eq!(moved, wanted, "{point:?} external={external}");
            }
        }
    }

    #[test]
    fn unavailable_folder_accepts_retry_without_creating_a_folder_or_collecting() {
        let ctx = panel_context();
        let mut files = Files {
            directory: DirectoryState::Failed(std::io::ErrorKind::NotFound),
            linked: true,
            ..Default::default()
        };
        let bounds = rect(0., 0., 960., 640.);
        let pos = pos2(480., 180.);
        let mut action = None;
        for pressed in [None, Some(true), Some(false)] {
            let mut input = RawInput {
                screen_rect: Some(bounds),
                events: vec![Event::PointerMoved(pos)],
                ..Default::default()
            };
            if let Some(pressed) = pressed {
                input.events.push(Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                });
            }
            let _ = ctx.run(input, |ctx| {
                CentralPanel::default().show(ctx, |ui| {
                    action = files.ui(
                        ui,
                        bounds,
                        "offline",
                        &[],
                        &Library::default(),
                        false,
                        false,
                    );
                });
            });
        }
        assert!(matches!(action, Some(Action::Refresh)));
    }

    #[test]
    fn directory_failure_and_partial_results_clear_only_after_a_successful_read() {
        use crate::library::DirectoryListing;
        use std::io::ErrorKind;
        let mut state = DirectoryState::Loading;
        assert!(state.blocked());
        for kind in [
            ErrorKind::PermissionDenied,
            ErrorKind::NotFound,
            ErrorKind::Other,
        ] {
            let items = state.accept(Err(kind.into()));
            assert!(items.is_empty() && state.blocked());
            assert_eq!(state, DirectoryState::Failed(kind));
            assert!(!state.message().is_empty());
        }
        for count in 0..=1 {
            let items = state.accept(Ok(DirectoryListing {
                items: vec![Item::default(); count],
                skipped: 2,
            }));
            assert_eq!(items.len(), count);
            assert_eq!(state, DirectoryState::Partial(2));
            assert!(state.message().contains('2'));
        }
        assert!(state
            .accept(Ok(DirectoryListing {
                items: vec![],
                skipped: 0
            }))
            .is_empty());
        assert_eq!(state, DirectoryState::Ready);
        assert!(!state.blocked());
    }

    #[test]
    fn search_folder_uses_directory_navigation_and_back_keeps_the_query_and_filter() {
        let mut files = Files {
            filter: 1,
            ..Default::default()
        };
        let view = crate::View::Search;
        let root = Item {
            path: "match".into(),
            is_dir: true,
            ..Item::default()
        };
        let child = Item {
            path: root.path.join("report.pdf"),
            ..Item::default()
        };
        let mut path = Vec::new();
        files.configure(false, true, "match", "", false);
        for _ in 0..2 {
            let results = view.search_results(&path);
            assert!(results);
            assert!(matches!(
                panel_key(&mut files, std::slice::from_ref(&root), results, true, Key::Enter),
                Some(Action::Open(p)) if p == root.path
            ));
            path.push(root.path.clone());
            let results = view.search_results(&path);
            assert!(!results);
            files.configure(true, true, "match", "", false);
            // Opening a directory must not automatically select its first entry
            // as if it were a global search match.
            assert!(panel_input(
                &mut files,
                std::slice::from_ref(&child),
                results,
                true,
                true,
                Key::Enter,
                Modifiers::NONE
            )
            .is_none());
            path.pop();
            files.configure(false, true, "match", "", false);
            assert_eq!(files.query, "match");
            assert_eq!(files.search_filter(), "文件夹");
        }
    }

    #[test]
    fn shift_arrows_extend_reverse_and_follow_the_moving_path_across_sort() {
        let items = ["a.txt", "b.txt", "c.txt", "d.txt"].map(|p| Item {
            path: p.into(),
            ..Default::default()
        });
        let mut files = Files {
            mode: Mode::List,
            sort: Some((0, false)),
            ..Default::default()
        };
        panel_key(&mut files, &items, false, true, Key::ArrowDown);
        let shift = |files: &mut Files, key| {
            panel_input(files, &items, false, false, true, key, Modifiers::SHIFT);
        };
        for (key, expected) in [(Key::ArrowDown, 2), (Key::ArrowDown, 3), (Key::ArrowUp, 2)] {
            shift(&mut files, key);
            let paths: HashSet<_> = items[..expected].iter().map(|i| i.path.clone()).collect();
            assert_eq!(files.selected, paths);
            assert_eq!(files.anchor.as_ref(), Some(&items[0].path));
            assert_eq!(files.focus_path(), Some(&items[expected - 1].path));
        }
        files.sort = Some((0, true));
        shift(&mut files, Key::ArrowUp);
        assert_eq!(files.selected.len(), 3);
        assert!(matches!(
            panel_key(&mut files, &items, false, true, Key::Enter),
            Some(Action::Open(p)) if p == items[2].path
        ));
        // Losing the moving endpoint falls back to the fixed anchor.
        assert!(matches!(
            panel_key(&mut files, &items[..2], false, true, Key::Enter),
            Some(Action::Open(p)) if p == items[0].path
        ));
    }

    #[test]
    fn folding_a_selected_shortcut_never_expands_or_partially_keeps_the_batch() {
        crate::library::tests::fixture(|dir| {
            let items = ["a.lnk", "b.lnk", "c.lnk", "d.lnk"].map(|name| Item {
                path: dir.join(name),
                ..Default::default()
            });
            let mut files = Files {
                sort: Some((0, false)),
                ..Default::default()
            };
            files.set_dir(dir);
            let [a, b, c, d] = items.each_ref().map(|i| &i.path);
            assert!(files.groups.merge(a, std::slice::from_ref(b)));
            // Cover both the tile's representative and the hidden member.
            for member in [a, b] {
                files.mode = Mode::List;
                panel_key(&mut files, &items, false, true, Key::F9);
                files.selected.extend([member.clone(), c.clone()]);
                panel_key(&mut files, &items, false, true, Key::F9);
                assert_eq!(files.selected.len(), 2);
                files.mode = Mode::Small;
                panel_key(&mut files, &items, false, true, Key::F9);
                assert!(files.selected.is_empty());
            }
            panel_key(&mut files, &items, false, true, Key::ArrowDown);
            assert!(files.selected.contains(a));
            files.mode = Mode::Large;
            panel_key(&mut files, &items, false, true, Key::F9);
            assert!(
                files.selected.contains(a),
                "same members should stay selected"
            );
            assert!(files.groups.merge(a, std::slice::from_ref(d)));
            panel_key(&mut files, &items, false, true, Key::F9);
            assert!(files.selected.is_empty(), "tile gained a new member");
        });
    }

    #[test]
    fn mixed_group_selection_cannot_delete_only_some_shortcuts() {
        crate::library::tests::fixture(|dir| {
            let items = ["a.lnk", "b.lnk", "c.lnk", "d.lnk"].map(|name| Item {
                path: dir.join(name),
                ..Default::default()
            });
            let mut files = Files {
                sort: Some((0, false)),
                ..Default::default()
            };
            files.set_dir(dir);
            let [a, b, c, d] = items.each_ref().map(|item| &item.path);
            assert!(files.groups.merge(a, std::slice::from_ref(b)));
            let tiles = files.groups.fold(&mut items.iter().collect());
            panel_key(&mut files, &items, false, true, Key::ArrowDown);
            assert!(files.selected.contains(a));
            assert_eq!(files.recycle_count(&tiles, None), None);
            files.selected.insert(c.clone());
            assert_eq!(files.recycle_count(&tiles, Some(c)), None);
            assert!(panel_key(&mut files, &items, false, true, Key::Delete).is_none());
            assert_eq!(files.selected.len(), 2);
            // The ellipsis on an unrelated file still acts on that file alone.
            assert_eq!(files.recycle_count(&tiles, Some(d)), Some(1));
            let click_delete = |files: &mut Files| {
                click_menu(
                    &Library::default(),
                    false,
                    files,
                    &items[2],
                    MenuPage::Actions,
                    &tiles,
                    195.,
                )
            };
            assert!(click_delete(&mut files).is_none());
            files.menu = None;
            files.mode = Mode::List;
            assert!(panel_key(&mut files, &items, false, true, Key::Delete).is_none());
            assert!(files.selected.is_empty());
            files.mode = Mode::Small;
            files.selected.extend([c.clone(), d.clone()]);
            assert_eq!(files.recycle_count(&tiles, Some(c)), Some(2));
            assert!(matches!(
                click_delete(&mut files),
                Some(Action::Recycle(paths)) if paths.len() == 2 && paths.contains(c) && paths.contains(d)
            ));
            assert!(matches!(
                panel_key(&mut files, &items, false, true, Key::Delete),
                Some(Action::Recycle(paths)) if paths.len() == 2 && paths.contains(c) && paths.contains(d)
            ));
        });
    }

    #[test]
    fn disabled_panel_leaves_keys_to_the_dialog() {
        let items = ["a.lnk", "b.lnk"].map(|name| Item {
            path: name.into(),
            ..Default::default()
        });
        let mut files = Files {
            linked: true,
            sort: Some((0, false)),
            ..Default::default()
        };
        panel_key(&mut files, &items, false, true, Key::ArrowDown);
        assert!(files.selected.contains(&items[0].path));
        for key in [Key::Enter, Key::ArrowRight, Key::Space, Key::Delete] {
            assert!(panel_key(&mut files, &items, false, false, key).is_none());
            assert!(files.look.is_none());
            assert!(files.selected.contains(&items[0].path));
        }
        assert!(matches!(
            panel_key(&mut files, &items, false, true, Key::Enter),
            Some(Action::Open(p)) if p == items[0].path
        ));
    }

    #[test]
    fn keyboard_follows_selected_path_through_sort_and_refresh() {
        let items = ["a.txt", "b.txt", "c.txt"].map(|name| Item {
            path: name.into(),
            ..Default::default()
        });
        let mut files = Files {
            sort: Some((0, false)),
            ..Default::default()
        };
        panel_key(&mut files, &items, false, true, Key::ArrowDown);
        files.sort = Some((0, true));
        assert!(matches!(
            panel_key(&mut files, &items, false, true, Key::Enter),
            Some(Action::Open(p)) if p == items[0].path
        ));
        panel_key(&mut files, &items, false, true, Key::Space);
        let look = files.look.take().unwrap();
        assert_eq!(look.files[look.index].path, items[0].path);
        let reversed: Vec<_> = items.iter().rev().collect();
        files.selection(1, &reversed, Modifiers::SHIFT);
        assert_eq!(
            files.selected,
            HashSet::from([items[0].path.clone(), items[1].path.clone()])
        );
        files.selection(2, &reversed, Modifiers::NONE);
        assert!(panel_key(&mut files, &items[1..], false, true, Key::Enter).is_none());
        assert!(files.selected.is_empty());
        assert!(files.anchor.is_none());
    }

    #[test]
    fn disappearing_search_selection_never_retargets_keys_or_a_partial_batch() {
        let items = ["first", "next"].map(|name| Item {
            path: name.into(),
            ..Item::default()
        });
        for key in [Key::Enter, Key::Delete, Key::Space] {
            let mut files = Files::default();
            files.configure(false, false, "query", "", false);
            panel_key(&mut files, &[], true, true, Key::F9);
            panel_key(&mut files, &items, true, true, Key::ArrowDown);
            assert!(files.selected.contains(&items[1].path));
            for rows in [&items[..1], &[], &items[..]] {
                assert!(panel_key(&mut files, rows, true, true, key).is_none());
                assert!(files.selected.is_empty() && files.look.is_none());
            }
            files.configure(false, false, "different", "", false);
            panel_key(&mut files, &items, true, true, Key::F9);
            assert_eq!(files.focus_path(), Some(&items[0].path));
            files.selection(1, &items.iter().collect::<Vec<_>>(), Modifiers::SHIFT);
            assert_eq!(files.selected.len(), 2);
            assert!(panel_key(&mut files, &items[..1], true, true, key).is_none());
            assert!(files.selected.is_empty());
        }
    }

    #[test]
    fn search_navigation_survives_reordered_results() {
        let mut items = ["first", "next"].map(|name| Item {
            path: name.into(),
            ..Default::default()
        });
        let mut files = Files::default();
        panel_key(&mut files, &items, true, true, Key::ArrowDown);
        assert!(files.selected.contains(&items[1].path));
        items.reverse();
        assert!(matches!(
            panel_key(&mut files, &items, true, true, Key::Enter),
            Some(Action::Open(p)) if p == items[0].path
        ));
    }

    fn click_menu(
        library: &Library,
        search: bool,
        files: &mut Files,
        entry: &Item,
        page: MenuPage,
        tiles: &groups::Tiles<'_>,
        y: f32,
    ) -> Option<Action> {
        let ctx = Context::default();
        let origin = pos2(100., 100.);
        let bounds = rect(0., 0., 780., 600.);
        files.menu = Some(Menu {
            at: origin,
            file: Some(entry.clone()),
            page,
        });
        let cursor = origin + vec2(80., y);
        let mut frame = |events| {
            let _ = ctx.run(
                RawInput {
                    screen_rect: Some(bounds),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    CentralPanel::default().show(ctx, |ui| {
                        files.popup(ui, bounds, &[], search, tiles, library);
                    });
                },
            );
        };
        frame(vec![Event::PointerMoved(cursor)]);
        frame(vec![]);
        for pressed in [true, false] {
            frame(vec![Event::PointerButton {
                pos: cursor,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            }]);
        }
        files.action.take()
    }

    #[test]
    fn opening_a_folder_closes_quick_look_before_navigation() {
        let folder = Item {
            path: "folder".into(),
            is_dir: true,
            ..Default::default()
        };
        let mut files = Files::default();
        files.preview(0, &[&folder]);
        let ctx = panel_context();
        let bounds = rect(0., 0., 960., 640.);
        let pos = pos2(803., 56.);
        let mut frame = |events| {
            let _ = ctx.run(
                RawInput {
                    screen_rect: Some(bounds),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    CentralPanel::default().show(ctx, |ui| {
                        files.overlay(ui, bounds);
                    });
                },
            );
        };
        frame(vec![Event::PointerMoved(pos)]);
        frame(vec![]);
        for pressed in [true, false] {
            frame(vec![Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            }]);
        }
        assert!(matches!(files.action, Some(Action::Open(path)) if path == folder.path));
        assert!(files.look.is_none());
    }

    #[test]
    fn untagged_is_only_offered_for_fully_recorded_targets() {
        crate::library::tests::fixture(|dir| {
            let mut lib = Library::load(&dir.join("cfg"), &dir.join("vault"));
            let folder = dir.join("folder");
            std::fs::create_dir(&folder).unwrap();
            for name in ["a.lnk", "b.lnk", "c.lnk"] {
                std::fs::write(folder.join(name), b"sample").unwrap();
            }
            let moved = lib.collect(&folder, None, false, false).unwrap();
            let items = ["a.lnk", "b.lnk", "c.lnk"].map(|name| Item::from_path(&moved.join(name)));
            let [a, b, c] = items.each_ref().map(|i| &i.path);
            let mut files = Files {
                tags: lib.tags.clone(),
                ..Default::default()
            };
            files.set_dir(dir);
            let click =
                |lib: &Library, files: &mut Files, row: usize, tiles: &groups::Tiles<'_>| {
                    click_menu(
                        lib,
                        false,
                        files,
                        &items[0],
                        MenuPage::Tags,
                        tiles,
                        20. + row as f32 * 27.,
                    )
                };
            let untagged = files.tags.len();
            let single = groups::Tiles::new();
            assert!(click(&lib, &mut files, untagged, &single).is_none());
            assert!(matches!(click(&lib, &mut files, 0, &single),
                Some(Action::Tag(paths, name)) if paths == [a.clone()] && !name.is_empty()));
            let tag = lib.tags[0].name.clone();
            lib.tag_reference(a, &tag).unwrap();
            assert!(matches!(click(&lib, &mut files, untagged, &single),
                Some(Action::Tag(paths, name)) if paths == [a.clone()] && name.is_empty()));
            files.selected.extend([a.clone(), c.clone()]);
            assert!(click(&lib, &mut files, untagged, &single).is_none());
            lib.tag_reference(c, &tag).unwrap();
            assert!(matches!(click(&lib, &mut files, untagged, &single),
                Some(Action::Tag(paths, name)) if paths.len() == 2 && name.is_empty()));
            assert!(files.groups.merge(a, std::slice::from_ref(b)));
            let tiles = files.groups.fold(&mut items.iter().collect());
            assert!(click(&lib, &mut files, untagged, &tiles).is_none());
            lib.tag_reference(b, &tag).unwrap();
            assert!(matches!(click(&lib, &mut files, untagged, &tiles),
                Some(Action::Tag(paths, name)) if paths.len() == 3 && name.is_empty()));
        });
    }

    #[test]
    fn menu_actions_follow_exact_collection_records_across_views() {
        crate::library::tests::fixture(|dir| {
            let mut lib = Library::load(&dir.join("cfg"), &dir.join("vault"));
            let folder = dir.join("folder");
            std::fs::create_dir(&folder).unwrap();
            std::fs::write(folder.join("child.txt"), b"child").unwrap();
            let moved = lib.collect(&folder, None, false, false).unwrap();
            let source = dir.join("source.txt");
            std::fs::write(&source, b"keep").unwrap();
            let copied = lib.collect(&source, None, true, false).unwrap();
            lib.tag_reference(&source, "重要工作").unwrap();
            let child = moved.join("child.txt");
            let click = |lib: &Library, path: &PathBuf, linked, search, y| {
                let mut files = Files {
                    linked,
                    ..Default::default()
                };
                click_menu(
                    lib,
                    search,
                    &mut files,
                    &Item::from_path(path),
                    MenuPage::Actions,
                    &groups::Tiles::new(),
                    y,
                )
            };
            // Click the actual rows. An unavailable operation must disappear,
            // moving the next valid action up in its place.
            assert!(
                matches!(click(&lib, &moved, false, false, 188.), Some(Action::Restore(p)) if p == moved)
            );
            assert!(
                matches!(click(&lib, &moved, false, false, 215.), Some(Action::Forget(p)) if p == moved)
            );
            for path in [&source, &copied] {
                assert!(
                    matches!(click(&lib, path, false, false, 188.), Some(Action::Forget(p)) if p == *path)
                );
                assert!(matches!(
                    click(&lib, path, false, false, 222.),
                    Some(Action::Recycle(_))
                ));
            }
            assert!(matches!(
                click(&lib, &child, false, false, 195.),
                Some(Action::Recycle(_))
            ));
            for (linked, search) in [(true, false), (false, true)] {
                assert!(matches!(
                    click(&lib, &child, linked, search, 161.),
                    Some(Action::Recycle(_))
                ));
                assert!(
                    matches!(click(&lib, &source, linked, search, 161.), Some(Action::Forget(p)) if p == source)
                );
            }
            lib.forget(&source).unwrap();
            assert!(matches!(
                click(&lib, &source, true, false, 161.),
                Some(Action::Recycle(_))
            ));
            assert!(child.exists() && source.exists() && copied.exists());
        });
    }

    #[test]
    fn menu_does_not_target_only_one_member_of_a_batch() {
        crate::library::tests::fixture(|dir| {
            let mut lib = Library::load(&dir.join("cfg"), &dir.join("vault"));
            let mut files = Files::default();
            let entries = ["one.txt", "two.txt", "three.txt"].map(|name| {
                let path = dir.join(name);
                std::fs::write(&path, b"keep").unwrap();
                Item::from_path(&lib.collect(&path, None, false, false).unwrap())
            });
            files
                .selected
                .extend(entries[..2].iter().map(|entry| entry.path.clone()));
            let mut click = |i: usize, y| {
                click_menu(
                    &lib,
                    false,
                    &mut files,
                    &entries[i],
                    MenuPage::Actions,
                    &groups::Tiles::new(),
                    y,
                )
            };
            assert!(matches!(click(0, 195.), Some(Action::Recycle(paths)) if paths.len() == 2));
            // The ellipsis of an unrelated entry acts on that entry alone.
            assert!(matches!(click(2, 188.), Some(Action::Restore(p)) if p == entries[2].path));
        });
    }

    #[test]
    fn color_menu_marks_selection_and_can_clear_it() {
        fn click_swatch(files: &mut Files, entry: &Item, row: usize) -> Action {
            click_menu(
                &Library::default(),
                false,
                files,
                entry,
                MenuPage::FileColors,
                &groups::Tiles::new(),
                19. + 27. * row as f32,
            )
            .expect("color menu action")
        }

        let entries = ["one.txt", "two.txt", "other.txt"].map(|name| Item {
            path: name.into(),
            ..Item::default()
        });
        let mut files = Files::default();
        let selected: HashSet<_> = entries[..2].iter().map(|item| item.path.clone()).collect();
        files.selected = selected.clone();
        let Action::ColorMark(paths, Some(FileColor::Red)) =
            click_swatch(&mut files, &entries[0], 0)
        else {
            panic!("expected red file color");
        };
        assert_eq!(paths.into_iter().collect::<HashSet<_>>(), selected);
        let Action::ColorMark(paths, None) =
            click_swatch(&mut files, &entries[2], FILE_COLORS.len())
        else {
            panic!("expected clear file color");
        };
        assert_eq!(paths, vec![entries[2].path.clone()]);
        assert_eq!(files.selected, selected);
    }
    #[test]
    fn cached_order_matches_fresh_sort_after_changes() {
        let mut entries: Vec<_> = ["一.LNK", "A.txt", "b.txt", "c.exe", "a.TXT", "篇.doc"]
            .iter()
            .map(|&p| Item {
                path: p.into(),
                ..Item::default()
            })
            .collect();
        let mut order = FileOrder::default();
        for field in 0..4 {
            for step in 0..32 {
                entries.rotate_left(1);
                entries[0].size = step % 3;
                entries[1].modified = step;
                entries[2].is_dir = step % 2 == 0;
                let mut expected: Vec<_> = entries.iter().collect();
                match field {
                    0 => expected.sort_by_key(|i| filename(i).to_lowercase()),
                    1 => expected.sort_by_key(|i| i.modified),
                    2 => expected.sort_by_key(|i| i.size),
                    _ => expected.sort_by_key(|i| label(i)),
                }
                for desc in [false, true] {
                    if desc {
                        expected.reverse();
                    }
                    let got = order.sorted(&entries, (field, desc));
                    assert!(got
                        .iter()
                        .map(|i| &i.path)
                        .eq(expected.iter().map(|i| &i.path)));
                }
            }
        }
    }
    #[test]
    fn sizes() {
        assert_eq!(bytes(73), "73 B");
        assert_eq!(bytes(65536), "64.0 KB");
    }
    #[test]
    fn range_and_toggle() {
        let items = ["a", "b", "c"].map(|p| Item {
            path: p.into(),
            ..Default::default()
        });
        let entries: Vec<_> = items.iter().collect();
        let mut files = Files::default();
        for start in 0..entries.len() {
            for end in 0..entries.len() {
                files.selection(start, &entries, Modifiers::NONE);
                files.selection(end, &entries, Modifiers::SHIFT);
                let expected: HashSet<_> = entries[start.min(end)..=start.max(end)]
                    .iter()
                    .map(|it| it.path.clone())
                    .collect();
                assert_eq!(files.selected, expected);
                for (index, item) in entries.iter().enumerate() {
                    files.selection(index, &entries, Modifiers::CTRL);
                    assert_ne!(
                        files.selected.contains(&item.path),
                        expected.contains(&item.path)
                    );
                    files.selection(index, &entries, Modifiers::CTRL);
                    assert_eq!(files.selected, expected);
                }
            }
        }
    }
}
