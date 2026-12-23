use egui::*;
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicUsize, Ordering},
        OnceLock,
    },
};
pub const LANG: [&str; 8] = ["auto", "zh-CN", "zh-TW", "en", "ja", "ko", "de", "es"];
pub const NAMES: [&str; 8] = [
    "跟随系统 (Auto)",
    "简体中文",
    "繁體中文",
    "English",
    "日本語",
    "한국어",
    "Deutsch",
    "Español",
];
type Dict = HashMap<String, String>;
static CURRENT: AtomicUsize = AtomicUsize::new(1);
fn dicts() -> &'static HashMap<String, Dict> {
    static D: OnceLock<HashMap<String, Dict>> = OnceLock::new();
    D.get_or_init(|| serde_json::from_str(include_str!("../assets/i18n.json")).unwrap())
}
pub fn set_lang(id: usize) -> &'static str {
    let l = match id {
        0 => match unsafe { GetUserDefaultUILanguage() } {
            0x404 | 0xc04 | 0x1404 => 2,
            x => match x & 0x3ff {
                4 => 1,
                17 => 4,
                18 => 5,
                7 => 6,
                10 => 7,
                _ => 3,
            },
        },
        1..=7 => id,
        _ => 1,
    };
    CURRENT.store(l, Ordering::Relaxed);
    LANG[l]
}
#[link(name = "kernel32")]
extern "system" {
    fn GetUserDefaultUILanguage() -> u16;
}
pub fn t(k: &str) -> String {
    let d = dicts();
    d[LANG[CURRENT.load(Ordering::Relaxed)]]
        .get(k)
        .or_else(|| d["zh-CN"].get(k))
        .map_or_else(|| k.to_string(), Clone::clone)
}
pub fn tr(s: &str) -> String {
    static REV: OnceLock<Dict> = OnceLock::new();
    let map = REV.get_or_init(|| {
        dicts()["zh-CN"]
            .iter()
            .map(|(k, v)| (v.clone(), k.clone()))
            .collect()
    });
    map.get(s).map_or_else(|| s.to_string(), |k| t(k))
}
pub fn fonts(ctx: &Context) {
    let mut defs = FontDefinitions::default();
    let folder =
        std::path::PathBuf::from(std::env::var_os("WINDIR").unwrap_or_default()).join("Fonts");
    for (key, file, scale, index) in [
        ("latin", "segoeui.ttf", 1.0, 0),
        ("latinbold", "seguisb.ttf", 1.0, 0),
        ("han", "msyh.ttc", 1.0, 1),
        ("hanbold", "msyhbd.ttc", 1.0, 1),
        ("hangul", "malgun.ttf", 1.0, 0),
        ("symbol", "seguisym.ttf", 1.0, 0),
    ] {
        if let Ok(bytes) = std::fs::read(folder.join(file)) {
            let mut f = FontData::from_owned(bytes);
            f.index = index;
            f.tweak.scale = scale;
            defs.font_data.insert(key.into(), f.into());
        }
    }
    let default = defs.families[&FontFamily::Proportional].clone();
    for (f, keys) in [
        (
            FontFamily::Proportional,
            ["latin", "han", "hangul", "symbol"],
        ),
        (
            FontFamily::Name("bold".into()),
            ["latinbold", "hanbold", "hangul", "symbol"],
        ),
    ] {
        let mut names: Vec<String> = keys
            .iter()
            .filter(|k| defs.font_data.contains_key(**k))
            .map(|s| s.to_string())
            .collect();
        names.extend(default.clone());
        defs.families.insert(f, names);
    }
    ctx.set_fonts(defs);
    ctx.style_mut(|s| {
        s.visuals = Visuals::dark();
        s.visuals.widgets.inactive.bg_fill = gray(36);
        s.visuals.widgets.hovered.bg_fill = gray(52);
        s.visuals.widgets.active.bg_fill = gray(63);
        s.visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, gray(56));
        s.visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, gray(89));
        s.visuals.selection.bg_fill = gray(74);
        s.visuals.selection.stroke = Stroke::new(1.0_f32, gray(240));
        s.visuals.extreme_bg_color = gray(21);
        s.visuals.window_fill = gray(31);
        s.spacing.scroll.bar_width = 5.;
        s.spacing.item_spacing = vec2(6., 6.);
        s.spacing.interact_size.y = 24.;
        s.animation_time = 0.14;
    });
}
pub fn font(size: f32, bold: bool) -> FontId {
    FontId::new(
        size,
        if bold {
            FontFamily::Name("bold".into())
        } else {
            FontFamily::Proportional
        },
    )
}
pub fn gray(n: u8) -> Color32 {
    Color32::from_gray(n)
}
pub fn white(n: u8) -> Color32 {
    Color32::from_rgba_premultiplied(n, n, n, n)
}
pub fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
    Rect::from_min_size(pos2(x, y), vec2(w, h))
}
pub fn at(p: Pos2, w: f32, h: f32) -> Rect {
    Rect::from_center_size(p, vec2(w, h))
}
pub fn text_width(ui: &Ui, s: &str, size: f32) -> f32 {
    ui.painter()
        .layout_no_wrap(s.to_owned(), font(size, false), Color32::WHITE)
        .size()
        .x
}
// Use the same baseline, font lookup and grayscale conversion at every alignment.
macro_rules! aligned_text {
    ($draw:ident,$anchor:ident) => {
        pub fn $draw(
            p: &Painter,
            at: Pos2,
            label: impl ToString,
            size: f32,
            bold: bool,
            shade: u8,
        ) -> Rect {
            p.text(at, Align2::$anchor, label, font(size, bold), gray(shade))
        }
    };
}
aligned_text!(left_text, LEFT_CENTER);
aligned_text!(center_text, CENTER_CENTER);
aligned_text!(right_text, RIGHT_CENTER);

pub fn panel(p: &Painter, r: Rect, round: u8, fill: Color32, border: u8) {
    p.rect(
        r,
        round,
        fill,
        Stroke::new(1.0_f32, white(border)),
        StrokeKind::Inside,
    );
}
pub fn shadow(p: &Painter, r: Rect, round: u8, blur: u8) {
    p.add(
        epaint::Shadow {
            offset: [0, 24],
            blur,
            spread: 0,
            color: Color32::from_black_alpha(165),
        }
        .as_shape(r, CornerRadius::same(round)),
    );
}
pub const BLUE: Color32 = Color32::from_rgb(40, 119, 227);
pub fn check(p: &Painter, c: Pos2, on: bool, mixed: bool) {
    panel(
        p,
        at(c, 16., 16.),
        5,
        if on || mixed { BLUE } else { gray(30) },
        if on || mixed { 20 } else { 84 },
    );
    if mixed {
        p.line_segment([c - vec2(4., 0.), c + vec2(4., 0.)], (1.7, Color32::WHITE));
    } else if on {
        p.add(Shape::line(
            vec![c + vec2(-4., 0.), c + vec2(-1., 3.), c + vec2(4., -3.)],
            (1.7, Color32::WHITE),
        ));
    }
}
pub fn primary(ui: &mut Ui, r: Rect, id: &str, label: &str, enabled: bool) -> bool {
    let resp = enabled.then(|| hit(ui, r, id));
    let color = match &resp {
        None => gray(48),
        Some(r) if button_pressed(r) => Color32::from_rgb(30, 93, 180),
        Some(r) if r.hovered() => Color32::from_rgb(54, 137, 243),
        _ => BLUE,
    };
    panel(ui.painter(), r, 9, color, 20);
    center_text(
        ui.painter(),
        r.center(),
        label,
        13.,
        true,
        if enabled { 255 } else { 120 },
    );
    resp.is_some_and(|r| button_activated(&r))
}
pub fn clip_text(p: &Painter, r: Rect, label: &str, size: f32, bold: bool, ink: Color32) {
    let mut job = egui::text::LayoutJob::simple_singleline(label.to_owned(), font(size, bold), ink);
    job.wrap = egui::text::TextWrapping::truncate_at_width(r.width().max(1.));
    let g = p.layout_job(job);
    p.with_clip_rect(r.intersect(p.clip_rect())).galley(
        r.left_center() - vec2(0., g.size().y * 0.5),
        g,
        ink,
    );
}
pub fn hit(ui: &Ui, r: Rect, id: impl std::hash::Hash) -> Response {
    ui.interact(r, ui.make_persistent_id(id), Sense::click())
        .on_hover_cursor(CursorIcon::PointingHand)
}
fn inside_button(resp: &Response) -> bool {
    resp.interact_pointer_pos()
        .is_some_and(|p| resp.interact_rect.contains(p))
}
pub fn button_pressed(resp: &Response) -> bool {
    resp.enabled()
        && resp.is_pointer_button_down_on()
        && resp.ctx.input(|i| i.pointer.primary_down())
        && inside_button(resp)
}
pub fn button_activated(resp: &Response) -> bool {
    // egui can still classify a short drag just past an edge as a click.
    // A keyboard or accessibility activation has no pointer to check.
    resp.enabled()
        && resp.clicked()
        && (!resp.clicked_by(PointerButton::Primary) || inside_button(resp))
}
pub fn button(ui: &mut Ui, r: Rect, id: impl std::hash::Hash, s: &str, active: bool) -> bool {
    let resp = hit(ui, r, id);
    let down = button_pressed(&resp);
    let hover = resp.hovered();
    panel(
        ui.painter(),
        r,
        8,
        if down {
            gray(72)
        } else if active {
            gray(52)
        } else if hover {
            gray(47)
        } else {
            white(13)
        },
        if down {
            102
        } else if hover || active {
            62
        } else {
            31
        },
    );
    center_text(
        ui.painter(),
        r.center(),
        s,
        12.,
        false,
        if down || hover || active { 255 } else { 223 },
    );
    button_activated(&resp)
}
pub struct Icons(HashMap<String, TextureHandle>);
impl Icons {
    pub fn new(ctx: &Context) -> Self {
        let mut icons = HashMap::new();
        let svg: Dict = serde_json::from_str(include_str!("../assets/icons.json")).unwrap();
        for (key, s) in svg {
            if let Ok(tree) = resvg::usvg::Tree::from_str(&s, &Default::default()) {
                let mut img = resvg::tiny_skia::Pixmap::new(64, 64).unwrap();
                let z = 64. / tree.size().width();
                resvg::render(
                    &tree,
                    resvg::tiny_skia::Transform::from_scale(z, z),
                    &mut img.as_mut(),
                );
                icons.insert(
                    key.clone(),
                    ctx.load_texture(
                        key,
                        ColorImage::from_rgba_premultiplied([64, 64], img.data()),
                        TextureOptions::LINEAR,
                    ),
                );
            }
        }
        let icon = image::load_from_memory(include_bytes!("../assets/app-icon.png"))
            .unwrap()
            .resize_exact(96, 96, image::imageops::FilterType::Lanczos3)
            .to_rgba8();
        icons.insert(
            "logo".into(),
            ctx.load_texture(
                "logo",
                ColorImage::from_rgba_unmultiplied([96, 96], &icon),
                TextureOptions::LINEAR,
            ),
        );
        Self(icons)
    }
    pub fn paint(&self, p: &Painter, key: &str, c: Pos2, size: f32, tint: u8) {
        if let Some(tex) = self.0.get(key) {
            p.image(
                tex.id(),
                at(c, size, size),
                rect(0., 0., 1., 1.),
                gray(tint),
            );
        }
    }
}
pub fn bubble(p: &Painter, r: Rect, edge: usize, pos: f32) {
    shadow(p, r, 16, 56);
    let bg = Color32::from_rgba_unmultiplied(26, 26, 26, 245);
    panel(p, r, 16, bg, 36);
    let (origin, v, d) = match edge {
        1 => (
            pos2(r.right() - 0.5, pos.clamp(r.top() + 64., r.bottom() - 64.)),
            vec2(0., 1.),
            vec2(1., 0.),
        ),
        2 => (
            pos2(pos.clamp(r.left() + 64., r.right() - 64.), r.top() + 0.5),
            vec2(1., 0.),
            vec2(0., -1.),
        ),
        _ => (
            pos2(r.left() + 0.5, pos.clamp(r.top() + 64., r.bottom() - 64.)),
            vec2(0., 1.),
            vec2(-1., 0.),
        ),
    };
    let mut mesh = Mesh::default();
    let mut path = vec![];
    for i in 0..=44 {
        let s = (i as f32 - 22.) / 22.;
        let t = s.abs();
        let a = 1. - t;
        let off = (3. * a * a * t * 14.28 + 3. * a * t * t * 22.68 + t * t * t * 42.) * s.signum();
        let point = origin + v * off;
        let point2 = point + d * 16. * (a * a * a + 3. * a * a * t);
        path.push(point2);
        mesh.colored_vertex(point - d, gray(26));
        mesh.colored_vertex(point2, gray(26));
        if i > 0 {
            let n = i * 2;
            mesh.add_triangle(n - 2, n - 1, n);
            mesh.add_triangle(n, n - 1, n + 1);
        }
    }
    p.add(Shape::mesh(mesh));
    p.add(Shape::line(path, Stroke::new(1.0_f32, white(36))));
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn press_is_immediate_release_commits_once_and_drag_off_cancels() {
        let ctx = Context::default();
        let bounds = rect(20., 20., 148., 31.);
        let frame = |point: Pos2, down: Option<bool>| {
            let mut input = RawInput {
                screen_rect: Some(rect(0., 0., 320., 120.)),
                ..Default::default()
            };
            input.events.push(Event::PointerMoved(point));
            if let Some(pressed) = down {
                input.events.push(Event::PointerButton {
                    pos: point,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                });
            }
            let mut state = (false, false);
            let _ = ctx.run(input, |ctx| {
                CentralPanel::default().frame(Frame::NONE).show(ctx, |ui| {
                    let resp = hit(ui, bounds, "organize");
                    state = (button_pressed(&resp), button_activated(&resp));
                });
            });
            state
        };
        let middle = bounds.center();
        assert_eq!(frame(middle, None), (false, false));
        assert_eq!(frame(middle, Some(true)), (true, false));
        assert_eq!(frame(middle, None), (true, false));
        assert_eq!(frame(middle, Some(false)), (false, true));
        assert_eq!(frame(middle, None), (false, false));
        // A two-point drag does not exceed egui's usual click threshold.
        let edge = bounds.right_center();
        let step = vec2(1., 0.);
        assert_eq!(frame(edge - step, Some(true)), (true, false));
        assert_eq!(frame(edge + step, None), (false, false));
        assert_eq!(frame(edge + step, Some(false)), (false, false));
    }
    #[test]
    fn all_languages_have_the_same_keys() {
        let d = dicts();
        for lang in &LANG[1..] {
            for key in d["zh-CN"].keys() {
                assert!(d[*lang].contains_key(key), "{lang}: {key}")
            }
        }
    }
}
