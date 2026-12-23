//! Application groups are a view over existing library entries. Never use a
//! path read from groups.json to launch, move or open a file directly.
use super::*;
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, fs, io, path::Path};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Record {
    name: String,
    members: Vec<PathBuf>,
}

#[derive(Default)]
pub(super) struct Store {
    path: Option<PathBuf>,
    records: Vec<Record>,
    pub error: Option<String>,
    pub panel: Option<Panel>,
}
pub(super) struct Panel {
    id: usize,
    editing: Option<String>,
    focus: bool,
}
pub(super) struct Tile<'a> {
    pub id: usize,
    pub name: String,
    pub children: Vec<&'a Item>,
}
pub(super) type Tiles<'a> = HashMap<PathBuf, Tile<'a>>;

fn check(records: &[Record]) -> bool {
    let mut seen = HashSet::new();
    records.iter().all(|r| {
        !r.name.trim().is_empty()
            && r.name.chars().count() <= 40
            && !r.name.chars().any(char::is_control)
            && r.members.len() >= 2
            && r.members.iter().all(|p| app(p) && seen.insert(p))
    })
}

impl Store {
    pub fn load(dir: &Path) -> Self {
        let path = dir.join("groups.json");
        let read = || -> io::Result<Vec<Record>> {
            match fs::symlink_metadata(&path) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
                Ok(info)
                    if !info.is_file()
                        || crate::library::is_link(&info)
                        || info.len() > 8 << 20 =>
                {
                    return Err(io::ErrorKind::InvalidData.into())
                }
                Err(e) => return Err(e),
                _ => (),
            }
            let records: Vec<Record> = serde_json::from_slice(&fs::read(&path)?)?;
            if !check(&records) {
                return Err(io::ErrorKind::InvalidData.into());
            }
            Ok(records)
        };
        match read() {
            Ok(records) => Self {
                path: Some(path),
                records,
                ..Self::default()
            },
            Err(e) => Self {
                error: Some(format!("无法读取应用分组，已保留原文件。{e}")),
                ..Self::default()
            },
        }
    }
    fn commit(&mut self, next: Vec<Record>) -> bool {
        let Some(path) = self.path.as_ref() else {
            return false;
        };
        if !check(&next) {
            self.error = Some("请使用 1 至 40 个字符的分组名称。".into());
            return false;
        }
        let result = crate::library::atomic_write(path, |out| {
            let json = serde_json::to_vec_pretty(&next)?;
            if json.len() > 8 << 20 {
                return Err(io::ErrorKind::InvalidData.into());
            }
            std::io::Write::write_all(out, &json)
        });
        match result {
            Err(e) => {
                self.error = Some(format!("未保存应用分组。{e}"));
                false
            }
            Ok(()) => {
                self.error = None;
                self.records = next;
                true
            }
        }
    }
    // A group can be incomplete in a filtered view, e.g. after moving an
    // app to another tag. Only coalesce two or more visible shortcuts.
    pub fn fold<'a>(&self, items: &mut Vec<&'a Item>) -> Tiles<'a> {
        if self.records.is_empty() {
            return Tiles::new();
        }
        let mut slots = HashMap::new();
        for (id, rec) in self.records.iter().enumerate() {
            for path in &rec.members {
                slots.insert(path, id);
            }
        }
        let mut visible: HashMap<usize, Vec<&'a Item>> = HashMap::new();
        items.retain(|item| {
            if !item.is_dir {
                if let Some(id) = slots.get(&item.path) {
                    let group = visible.entry(*id).or_default();
                    group.push(item);
                    return group.len() == 1;
                }
            }
            true
        });
        visible
            .into_iter()
            .filter(|(_, children)| children.len() > 1)
            .map(|(id, children)| {
                (
                    children[0].path.clone(),
                    Tile {
                        id,
                        name: self.records[id].name.clone(),
                        children,
                    },
                )
            })
            .collect()
    }
    pub fn merge(&mut self, target: &Path, sources: &[PathBuf]) -> bool {
        if !app(target) || sources.is_empty() || sources.iter().any(|p| p == target || !app(p)) {
            return false;
        }
        let mut next = self.records.clone();
        let existing = next
            .iter()
            .position(|r| r.members.iter().any(|p| p == target));
        let Record { name, mut members } =
            existing
                .map(|index| next.remove(index))
                .unwrap_or_else(|| Record {
                    name: tr("应用分组"),
                    members: vec![target.to_owned()],
                });
        let mut affected: HashSet<_> = members.iter().cloned().collect();
        members.extend(
            sources
                .iter()
                .filter(|p| affected.insert((*p).clone()))
                .cloned(),
        );
        for rec in &mut next {
            rec.members.retain(|p| !affected.contains(p));
        }
        next.retain(|r| r.members.len() >= 2);
        next.push(Record { name, members });
        self.commit(next)
    }
    fn rename(&mut self, id: usize, name: &str) -> bool {
        let mut next = self.records.clone();
        let Some(rec) = next.get_mut(id) else {
            return false;
        };
        rec.name = name.trim().to_owned();
        self.commit(next)
    }
    fn remove(&mut self, id: usize, member: Option<&Path>) -> bool {
        let mut next = self.records.clone();
        let Some(rec) = next.get_mut(id) else {
            return false;
        };
        if let Some(path) = member {
            rec.members.retain(|p| p != path);
        }
        if member.is_none() || rec.members.len() < 2 {
            next.remove(id);
        }
        self.commit(next)
    }
    pub fn open(&mut self, tile: &Tile<'_>, rename: bool) {
        self.panel = Some(Panel {
            id: tile.id,
            editing: rename.then(|| tile.name.clone()),
            focus: rename,
        });
    }
}
pub(super) fn expand(set: &HashSet<PathBuf>, tiles: &Tiles<'_>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for p in set {
        if let Some(tile) = tiles.get(p) {
            out.extend(tile.children.iter().map(|i| i.path.clone()));
        } else {
            out.push(p.clone());
        }
    }
    out
}
impl Files {
    pub fn set_dir(&mut self, dir: &Path) {
        self.groups = Store::load(dir);
        self.cache.use_disk(dir.join("preview-cache-v1"));
    }
    pub(super) fn tile(&mut self, ui: &Ui, r: Rect, tile: &Tile<'_>, over: bool, selected: bool) {
        let p = ui.painter();
        if over || selected {
            shape(
                p,
                r,
                11,
                gray(if selected { 53 } else { 40 }),
                gray(if selected { 160 } else { 55 }),
            );
        }
        let tile_box = Rect::from_center_size(r.center() - vec2(0., 10.), Vec2::splat(44.));
        shape(p, tile_box, 11, gray(46), gray(79));
        for i in 0..4 {
            let b = rect(
                tile_box.left() + 5. + (i % 2) as f32 * 18.5,
                tile_box.top() + 5. + (i / 2) as f32 * 18.5,
                15.5,
                15.5,
            );
            p.rect_filled(b, 4, gray(58));
            if let Some(kid) = tile.children.get(i) {
                if let Some(Content::Picture(pic, _)) = self.cache.get(kid, None) {
                    photo(p, b, pic, false);
                } else {
                    grid(p, b.center(), Mode::Large, gray(176));
                }
            }
        }
        let count = tile.children.len().to_string();
        let badge = Rect::from_center_size(
            tile_box.right_bottom() - vec2(2., 3.),
            vec2((width(p, &count, 9.5, true) + 8.).max(16.), 16.),
        );
        shape(p, badge, 8, gray(46), gray(100));
        center(p, badge.center(), count, 9.5, gray(239), true);
        let width = width(p, &tile.name, 11., false).min(r.width() - 5.);
        clipped(
            p,
            rect(r.center().x - width / 2., r.bottom() - 21., width + 1., 16.),
            &tile.name,
            11.,
            gray(228),
            false,
        );
    }
    pub(super) fn expanded_group(&mut self, ui: &Ui, body: Rect, tiles: &Tiles<'_>) {
        let Some(mut panel) = self.groups.panel.take() else {
            return;
        };
        let Some(tile) = tiles.values().find(|t| t.id == panel.id) else {
            return;
        };
        let w = 520_f32.min(body.width() * 0.92);
        let cols = (((w - 26.) / 88.) as usize).max(2);
        let rows = tile.children.len().div_ceil(cols);
        let h = (73. + rows as f32 * 84.).min(body.height() * 0.82);
        let id = Id::new("app-folder");
        let mut close = false;
        let mut eject = None;
        let esc = ui.input(|i| i.key_pressed(Key::Escape));
        let result = Modal::new(id)
            .area(
                Area::new(id)
                    .fixed_pos(body.center() - vec2(w, h) / 2.)
                    .order(Order::Foreground)
                    .movable(false),
            )
            .backdrop_color(Color32::from_black_alpha(105))
            .frame(
                Frame::NONE
                    .fill(gray(32))
                    .corner_radius(20)
                    .stroke(Stroke::new(1_f32, gray(67))),
            )
            .show(ui.ctx(), |ui| {
                let (frame, _) = ui.allocate_exact_size(vec2(w, h), Sense::hover());
                let x = frame.left() + 16.;
                let y = frame.top() + 25.;
                let title = rect(x, y - 13., (w - 247.).max(56.), 26.);
                let mut apply = None;
                let mut cancel = false;
                if let Some(value) = &mut panel.editing {
                    let edit = ui.put(
                        title,
                        TextEdit::singleline(value)
                            .char_limit(40)
                            .font(font(14., true)),
                    );
                    if panel.focus {
                        edit.request_focus();
                        panel.focus = false;
                    }
                    if esc {
                        cancel = true
                    } else if ui.input(|i| i.key_pressed(Key::Enter))
                        || button(
                            ui,
                            rect(title.right() + 6., y - 12., 58., 24.),
                            &tr("完成"),
                            false,
                        )
                    {
                        apply = Some(value.clone());
                    }
                } else {
                    if esc {
                        close = true;
                    }
                    let click = ui
                        .interact(title, id.with("title"), Sense::click())
                        .on_hover_cursor(CursorIcon::PointingHand)
                        .on_hover_text("点击重命名分组");
                    if click.hovered() {
                        ui.painter().rect_filled(title, 6, gray(52));
                    }
                    clipped(ui.painter(), title, &tile.name, 14., gray(245), true);
                    text(
                        ui.painter(),
                        title.right() + 7.,
                        y,
                        format!("{} {}", tile.children.len(), tr("个应用")),
                        11.,
                        gray(151),
                        false,
                    );
                    if click.clicked() {
                        panel.editing = Some(tile.name.clone());
                        panel.focus = true;
                    }
                }
                if let Some(value) = apply {
                    cancel = self.groups.rename(tile.id, &value);
                }
                if cancel {
                    panel.editing = None;
                    self.groups.error = None;
                }
                if button(
                    ui,
                    rect(frame.right() - 133., y - 13., 80., 26.),
                    &tr("解散分组"),
                    false,
                ) {
                    close = self.groups.remove(tile.id, None);
                }
                if button(ui, rect(frame.right() - 45., y - 13., 26., 26.), "×", false) {
                    close = true;
                }
                line(
                    ui.painter(),
                    frame.left_top() + vec2(0., 50.),
                    frame.right_top() + vec2(0., 50.),
                    gray(54),
                );
                let mut area = ui.new_child(
                    UiBuilder::new()
                        .max_rect(rect(x, frame.top() + 60., w - 32., h - 68.))
                        .id_salt("group-members"),
                );
                area.spacing_mut().item_spacing.y = 0.;
                ScrollArea::vertical().show_rows(&mut area, 84., rows, |ui, range| {
                    let step = (w - 32.) / cols as f32;
                    for row in range {
                        let (strip, _) = ui.allocate_exact_size(vec2(w - 32., 84.), Sense::hover());
                        for col in 0..cols {
                            let Some(kid) = tile.children.get(row * cols + col) else {
                                break;
                            };
                            let b = rect(
                                strip.left() + step * col as f32,
                                strip.top(),
                                step - 4.,
                                80.,
                            );
                            let res = ui
                                .interact(b, id.with(&kid.path), Sense::click_and_drag())
                                .on_hover_cursor(CursorIcon::PointingHand);
                            if res.contains_pointer() {
                                ui.painter().rect_filled(b, 10, gray(50));
                            }
                            let thumb = Rect::from_center_size(
                                b.center() - vec2(0., 10.),
                                Vec2::splat(48.),
                            );
                            if let Some(Content::Picture(pic, _)) = self.cache.get(kid, None) {
                                photo(ui.painter(), thumb.shrink(4.), pic, false);
                            } else {
                                grid(ui.painter(), thumb.center(), Mode::Large, gray(186));
                            }
                            app_caption(ui.painter(), b, b.bottom() - 23., &filename(kid));
                            if res.double_clicked() {
                                self.action = Some(Action::Open(kid.path.clone()));
                            }
                            if res.drag_started() {
                                self.action = Some(Action::Drag(vec![kid.path.clone()]));
                            }
                            if res.contains_pointer()
                                && button(
                                    ui,
                                    rect(b.right() - 36., b.top() + 1., 35., 20.),
                                    &tr("移出"),
                                    false,
                                )
                            {
                                eject = Some(kid.path.clone());
                            }
                            res.on_hover_text(format!("{}\n双击启动", kid.path.display()));
                        }
                    }
                });
                if let Some(err) = &self.groups.error {
                    clipped(
                        ui.painter(),
                        rect(x, frame.bottom() - 22., w - 32., 18.),
                        err,
                        11.,
                        Color32::LIGHT_RED,
                        false,
                    );
                }
            });
        if let Some(p) = eject {
            if self.groups.remove(tile.id, Some(&p)) {
                close = tile.children.len() <= 2;
            }
        }
        if !close && !result.backdrop_response.clicked() {
            self.groups.panel = Some(panel);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::tests::fixture;
    fn apps() -> [Item; 3] {
        ["A.lnk", "B.exe", "C.url"].map(|p| Item {
            path: p.into(),
            ..Item::default()
        })
    }
    #[test]
    fn group_metadata_roundtrip_and_filtered_visibility() {
        fixture(|dir| {
            let mut store = Store::load(dir);
            let [a, b, c] = apps();
            assert!(store.merge(&a.path, std::slice::from_ref(&b.path)));
            assert!(store.rename(0, "常用工具"));
            assert!(store.merge(&b.path, std::slice::from_ref(&c.path)));
            let mut loaded = Store::load(dir);
            let mut entries = vec![&b, &a, &c];
            let tiles = loaded.fold(&mut entries);
            assert_eq!(entries.len(), 1);
            assert_eq!(tiles[&b.path].name, "常用工具");
            assert_eq!(expand(&HashSet::from([b.path.clone()]), &tiles).len(), 3);
            let mut just_one = vec![&c];
            assert!(loaded.fold(&mut just_one).is_empty());
            assert_eq!(just_one.len(), 1);
            assert!(loaded.remove(0, Some(&c.path)));
            assert_eq!(Store::load(dir).records[0].members.len(), 2);
            assert!(loaded.remove(0, None));
            assert!(Store::load(dir).records.is_empty());
            assert_eq!(fs::read_dir(dir).unwrap().count(), 1);
        });
    }
    #[test]
    fn folding_preserves_exact_visible_members() {
        let mut items = apps();
        let records = vec![Record {
            name: "group".into(),
            members: items.iter().map(|i| i.path.clone()).collect(),
        }];
        let store = Store {
            records,
            ..Store::default()
        };
        for _ in 0..items.len() {
            items.rotate_left(1);
            for mask in 0..8 {
                let mut rows: Vec<_> = items
                    .iter()
                    .enumerate()
                    .filter_map(|(i, item)| (mask & (1 << i) != 0).then_some(item))
                    .collect();
                let expected: Vec<_> = rows.iter().map(|it| it.path.clone()).collect();
                let tiles = store.fold(&mut rows);
                let selected = rows.iter().map(|it| it.path.clone()).collect();
                assert_eq!(expand(&selected, &tiles), expected);
            }
        }
    }
    #[test]
    fn malformed_input_and_non_app_rejected() {
        fixture(|dir| {
            let file = dir.join("groups.json");
            fs::write(&file, b"bad").unwrap();
            let mut store = Store::load(dir);
            let [a, b, _] = apps();
            assert!(store.error.is_some());
            assert!(!store.merge(&a.path, &[b.path]));
            assert_eq!(fs::read(file).unwrap(), b"bad");
            assert!(!store.merge(&a.path, &["not-an-app.txt".into()]));
        });
    }
}
