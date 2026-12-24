//! Application groups are a view over existing library entries. Never use a
//! path read from groups.json to launch, move or open a file directly.
use super::*;
use crate::library::{path_key, relative_to, same_or_child, same_path, JsonSnapshot};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, fs, io, path::Path};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Record {
    name: String,
    members: Vec<PathBuf>,
}

// Committed in library.json with each confirmed file operation. A snapshot
// bridges the two atomic writes, even if a batch reuses a previous name.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) enum Change {
    Move(PathBuf, PathBuf),
    Remove(PathBuf),
    Snapshot {
        before: Vec<Record>,
        after: Vec<Record>,
    },
}

fn updated(records: &[Record], changes: &[Change]) -> Result<Vec<Record>, String> {
    let mut next = records.to_vec();
    for change in changes {
        if let Change::Snapshot { before, after } = change {
            if next != *before && next != *after {
                return Err("应用分组已被其他程序修改，请核对分组备份".into());
            }
            next.clone_from(after);
            continue;
        }
        for group in &mut next {
            group.members.retain_mut(|path| match change {
                Change::Remove(src) => !same_or_child(path, src),
                Change::Move(src, dest) => {
                    if let Some(rest) = relative_to(path, src) {
                        *path = if rest.as_os_str().is_empty() {
                            dest.clone()
                        } else {
                            dest.join(rest)
                        };
                        app(path)
                    } else {
                        !same_or_child(path, dest)
                    }
                }
                Change::Snapshot { .. } => unreachable!(),
            });
        }
        next.retain(|r| r.members.len() >= 2);
    }
    Ok(next)
}

#[derive(Default)]
pub(super) struct Store {
    path: Option<PathBuf>,
    snapshot: JsonSnapshot,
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
            && r.members.iter().all(|p| app(p) && seen.insert(path_key(p)))
    })
}

impl Store {
    pub fn load(dir: &Path) -> Self {
        let path = dir.join("groups.json");
        let read = || -> io::Result<(Vec<Record>, JsonSnapshot)> {
            match fs::symlink_metadata(&path) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Default::default()),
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
            let (records, snapshot) = JsonSnapshot::load::<Vec<Record>>(&path)?;
            if !check(&records) {
                return Err(io::ErrorKind::InvalidData.into());
            }
            Ok((records, snapshot))
        };
        match read() {
            Ok((records, snapshot)) => Self {
                path: Some(path),
                records,
                snapshot,
                ..Self::default()
            },
            Err(e) => Self {
                error: Some(format!("无法读取应用分组，已保留原文件。{e}")),
                ..Self::default()
            },
        }
    }
    fn sync(&mut self, lib: &mut Library) -> Result<(), String> {
        if self.path.is_none() {
            return Err(self
                .error
                .clone()
                .unwrap_or_else(|| "无法读取应用分组".into()));
        }
        let next = updated(&self.records, &lib.group_changes)?;
        if next != self.records {
            lib.save_group_changes(vec![Change::Snapshot {
                before: self.records.clone(),
                after: next.clone(),
            }])?;
            if !self.commit(next) {
                return Err(self.error.clone().unwrap_or_else(|| "保存分组失败".into()));
            }
            self.panel = None;
        }
        lib.save_group_changes(vec![])
    }

    fn commit(&mut self, next: Vec<Record>) -> bool {
        let Some(path) = self.path.as_ref() else {
            return false;
        };
        if !check(&next) {
            self.error = Some("请使用 1 至 40 个字符的分组名称。".into());
            return false;
        }
        let result = (|| -> io::Result<()> {
            let json = serde_json::to_vec_pretty(&next)?;
            if json.len() > 8 << 20 {
                return Err(io::ErrorKind::InvalidData.into());
            }
            self.snapshot.save(path, json)
        })();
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
                slots.insert(path_key(path), id);
            }
        }
        let mut visible: HashMap<usize, Vec<&'a Item>> = HashMap::new();
        items.retain(|item| {
            if !item.is_dir {
                if let Some(id) = slots.get(&path_key(&item.path)) {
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
        if !app(target)
            || sources.is_empty()
            || sources.iter().any(|p| same_path(p, target) || !app(p))
        {
            return false;
        }
        let mut next = self.records.clone();
        let existing = next
            .iter()
            .position(|r| r.members.iter().any(|p| same_path(p, target)));
        let Record { name, mut members } =
            existing
                .map(|index| next.remove(index))
                .unwrap_or_else(|| Record {
                    name: tr("应用分组"),
                    members: vec![target.to_owned()],
                });
        let mut affected: HashSet<_> = members.iter().map(|p| path_key(p)).collect();
        members.extend(
            sources
                .iter()
                .filter(|p| affected.insert(path_key(p)))
                .cloned(),
        );
        for rec in &mut next {
            rec.members.retain(|p| !affected.contains(&path_key(p)));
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
            rec.members.retain(|p| !same_path(p, path));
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
    pub(crate) fn sync_groups(&mut self, lib: &mut Library) {
        if lib.group_changes.is_empty() || self.groups.path.is_none() {
            return;
        }
        // A restored backup or an external edit may have replaced groups.json
        // since the drawer opened. Never overwrite it from an old in-memory view.
        let current = Store::load(&lib.data_root());
        if current.path.is_some() && self.groups.snapshot != current.snapshot {
            self.groups = Store {
                error: Some("检测到外部分组修改，已暂停分组。请重启后核对。".into()),
                ..Store::default()
            };
            return;
        }
        self.groups = current;
        if let Err(e) = self.groups.sync(lib) {
            self.groups = Store {
                error: Some(format!("已暂停分组，重启后重试。{e}")),
                ..Store::default()
            };
        }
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
    fn grouping_follows_the_confirmed_destination_and_releases_old_paths() {
        use crate::organize::{FileIdentity, Outcome};
        fixture(|base| {
            let dir = base.join("config");
            let root = base.join("vault");
            let sub = root.join("tools");
            fs::create_dir(&dir).unwrap();
            fs::create_dir_all(&sub).unwrap();
            let items = ["A.lnk", "B.lnk", "C.lnk", "D.lnk"].map(|name| root.join(name));
            for p in &items {
                fs::write(p, b"shortcut").unwrap();
            }
            let [a, b, c, d] = &items;
            fs::write(sub.join("A.lnk"), b"keep").unwrap();
            let mut lib = Library::load(&dir, &root);
            lib.tag_references(&items, "应用").unwrap();
            let mut files = Files::default();
            files.set_dir(&dir);
            assert!(files.groups.merge(a, &items[1..]));
            let Outcome::Moved(dest) = lib
                .move_to_checked(
                    a,
                    &sub,
                    &FileIdentity::read(a).unwrap(),
                    FileIdentity::directory_id(&sub).unwrap(),
                )
                .unwrap()
            else {
                panic!()
            };
            assert_ne!(dest, sub.join("A.lnk"));
            // Simulate a restart before the UI receives the transfer result.
            let mut lib = Library::load(&dir, &root);
            files.sync_groups(&mut lib);
            assert_eq!(Store::load(&dir).records[0].members[0], dest);
            assert!(Library::load(&dir, &root).group_changes.is_empty());
            fs::write(a, b"unrelated").unwrap();
            lib.tag_references(std::slice::from_ref(a), "应用").unwrap();
            let mut refs = lib.items.iter().collect();
            let tiles = files.groups.fold(&mut refs);
            assert_eq!(refs.len(), 2);
            assert!(!tiles.contains_key(a));
            assert_eq!(tiles.values().next().unwrap().children.len(), 4);
            fs::remove_file(b).unwrap();
            lib.reconcile(std::slice::from_ref(b)).unwrap();
            lib.forget(c).unwrap();
            files.sync_groups(&mut lib);
            assert_eq!(Store::load(&dir).records[0].members, [dest, d.clone()]);
            let outside = base.join("outside");
            fs::create_dir(&outside).unwrap();
            assert!(matches!(
                lib.move_to_checked(
                    d,
                    &outside,
                    &FileIdentity::read(d).unwrap(),
                    FileIdentity::directory_id(&outside).unwrap()
                )
                .unwrap(),
                Outcome::Moved(_)
            ));
            files.sync_groups(&mut lib);
            assert!(Store::load(&dir).records.is_empty());
            assert_eq!(fs::read(a).unwrap(), b"unrelated");
        });
    }

    #[test]
    fn group_update_survives_locked_file_and_interrupted_acknowledgement() {
        fixture(|dir| {
            let mut lib = Library::load(dir, &dir.join("vault"));
            let mut store = Store::load(dir);
            let [a, b, c] = apps();
            assert!(store.merge(&a.path, &[b.path]));
            lib.group_changes
                .push(Change::Move(a.path.clone(), c.path.clone()));
            let original = fs::read(dir.join("groups.json")).unwrap();
            store.path = Some(dir.join("blocked"));
            fs::create_dir(dir.join("blocked")).unwrap();
            assert!(store.sync(&mut lib).is_err());
            assert_eq!(fs::read(dir.join("groups.json")).unwrap(), original);
            let mut restart = Library::load(dir, &dir.join("vault"));
            let mut store = Store::load(dir);
            let snapshot = restart.group_changes.clone();
            assert!(matches!(&snapshot[..], [Change::Snapshot { .. }]));
            store.sync(&mut restart).unwrap();
            assert_eq!(store.records[0].members[0], c.path);
            restart.group_changes = snapshot;
            store.sync(&mut restart).unwrap();
            assert_eq!(store.records[0].members[0], c.path);
            assert!(restart.group_changes.is_empty());
        });
    }

    #[test]
    fn all_group_edits_reject_a_restored_file() {
        fixture(|dir| {
            let mut store = Store::load(dir);
            let [a, b, c] = apps();
            assert!(store.merge(&a.path, &[b.path]));
            let mut restored = Store::load(dir);
            assert!(restored.merge(&c.path, &["another.lnk".into()]));
            let path = dir.join("groups.json");
            let original = fs::read(&path).unwrap();
            assert!(!store.rename(0, "new"));
            assert!(!store.remove(0, None));
            assert!(!store.merge(&a.path, &[c.path]));
            assert!(store.error.unwrap().contains("外部修改"));
            assert_eq!(fs::read(path).unwrap(), original);
            assert_eq!(Store::load(dir).records.len(), 2);
        });
    }

    #[test]
    fn external_edit_is_not_overwritten_from_a_stale_store() {
        fixture(|dir| {
            let mut lib = Library::load(dir, &dir.join("vault"));
            let mut files = Files::default();
            files.set_dir(dir);
            let mut external = Store::load(dir);
            let [a, b, c] = apps();
            assert!(external.merge(&a.path, &[b.path]));
            let original = fs::read(dir.join("groups.json")).unwrap();
            lib.save_group_changes(vec![Change::Move(a.path, c.path.clone())])
                .unwrap();
            files.sync_groups(&mut lib);
            assert!(files.groups.error.is_some());
            // Reloading another view must not silently resume conflict handling.
            files.sync_groups(&mut lib);
            assert_eq!(fs::read(dir.join("groups.json")).unwrap(), original);
            let mut lib = Library::load(dir, &dir.join("vault"));
            assert_eq!(lib.group_changes.len(), 1);
            files.set_dir(dir);
            files.sync_groups(&mut lib);
            assert_eq!(Store::load(dir).records[0].members[0], c.path);
        });
    }

    #[test]
    fn rebased_group_keeps_children_and_respects_directory_boundaries() {
        let before = vec![Record {
            name: "工具".into(),
            members: vec![r"D:\Tools\App.lnk".into(), r"D:\Tools2\B.exe".into()],
        }];
        let after = updated(
            &before,
            &[Change::Move(r"d:\tools".into(), r"D:\New".into())],
        )
        .unwrap();
        assert_eq!(
            after[0].members,
            [
                PathBuf::from(r"D:\New\App.lnk"),
                PathBuf::from(r"D:\Tools2\B.exe")
            ]
        );
        let change = Change::Snapshot { before, after };
        assert!(updated(&[], &[change]).is_err());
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
