//! Shared color roles, in Canvas order. File pixels, color marks and note art use literal paint.
use crate::{
    scene::*,
    skin::{font, rect},
};
use std::cell::Cell;

pub const NAMES: [&str; 4] = ["晴屿", "石墨", "茶笺", "暮色"];
#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub ink: Color32,
    pub sub: Color32,
    pub line: Color32,
    pub bg: Color32,
    pub paper: Color32,
    pub wash: Color32,
    pub accent: Color32,
    pub on: Color32,
    pub soft: Color32,
    pub tone: Color32,
    pub sidebar: Color32,
    pub sky: Color32,
    pub b: Color32,
    pub c: Color32,
    pub d: Color32,
    pub sun: Color32,
    pub nink: Color32,
    pub nsub: Color32,
    pub mark: Color32,
    pub notes: [Color32; 6],
}
const fn hex(n: u32) -> Color32 {
    Color32::from_rgb((n >> 16) as u8, (n >> 8) as u8, n as u8)
}
const SET: [Palette; 4] = [
    Palette {
        ink: hex(0x19283d),
        sub: hex(0x53627a),
        line: hex(0xdce3ee),
        bg: hex(0xf8faff),
        paper: hex(0xffffff),
        wash: hex(0xedf1f8),
        accent: hex(0x2060d7),
        on: hex(0xffffff),
        soft: hex(0xdfebff),
        tone: hex(0x134eae),
        sidebar: hex(0xf3f8ff),
        sky: hex(0x93bfef),
        b: hex(0xe6efff),
        c: hex(0x5182bc),
        d: hex(0x285f94),
        sun: hex(0xfff9e2),
        nink: hex(0x222c3d),
        nsub: hex(0x4c5665),
        mark: hex(0xb22e35),
        notes: [
            hex(0xfff0b9),
            hex(0xd9f2e5),
            hex(0xffdfd1),
            hex(0xece2ff),
            hex(0xd7ebff),
            hex(0xffe1e7),
        ],
    },
    Palette {
        ink: hex(0xf5f5f5),
        sub: hex(0xb7b9c0),
        line: hex(0x424349),
        bg: hex(0x1f2024),
        paper: hex(0x2c2d32),
        wash: hex(0x35363b),
        accent: hex(0xffd66b),
        on: hex(0x2b230e),
        soft: hex(0x493f28),
        tone: hex(0xffe294),
        sidebar: hex(0x232429),
        sky: hex(0x181a25),
        b: hex(0x8c8178),
        c: hex(0x4e4c50),
        d: hex(0x171823),
        sun: hex(0xfae5b8),
        nink: hex(0xfffcf5),
        nsub: hex(0xd0cdd0),
        mark: hex(0xffa49e),
        notes: [
            hex(0x463e2c),
            hex(0x283e39),
            hex(0x48342f),
            hex(0x393448),
            hex(0x2a3a4b),
            hex(0x442f3b),
        ],
    },
    Palette {
        ink: hex(0x29372d),
        sub: hex(0x535f50),
        line: hex(0xdcdcc9),
        bg: hex(0xf8f6ed),
        paper: hex(0xfffef8),
        wash: hex(0xeaeade),
        accent: hex(0x28624d),
        on: hex(0xfffef7),
        soft: hex(0xd6e7d8),
        tone: hex(0x214e37),
        sidebar: hex(0xf7f6e9),
        sky: hex(0xaabfaf),
        b: hex(0xfff1d3),
        c: hex(0x719a83),
        d: hex(0x274a39),
        sun: hex(0xfff9d0),
        nink: hex(0x333a2b),
        nsub: hex(0x505740),
        mark: hex(0xb22e35),
        notes: [
            hex(0xf9edc4),
            hex(0xdce9cc),
            hex(0xf9dfc6),
            hex(0xede5d9),
            hex(0xd5e7e1),
            hex(0xf4dbd4),
        ],
    },
    Palette {
        ink: hex(0xfbf7ff),
        sub: hex(0xc1bdd8),
        line: hex(0x494563),
        bg: hex(0x24233c),
        paper: hex(0x33314d),
        wash: hex(0x3e3c5b),
        accent: hex(0xc8b3ff),
        on: hex(0x251442),
        soft: hex(0x4b406a),
        tone: hex(0xeee3ff),
        sidebar: hex(0x28243f),
        sky: hex(0x322950),
        b: hex(0xf2adb0),
        c: hex(0x775da1),
        d: hex(0x272048),
        sun: hex(0xffeacc),
        nink: hex(0xfff8ff),
        nsub: hex(0xded7f1),
        mark: hex(0xffafbb),
        notes: [
            hex(0x514044),
            hex(0x2c4a51),
            hex(0x57394c),
            hex(0x483869),
            hex(0x324676),
            hex(0x543550),
        ],
    },
];
thread_local! {
    static CURRENT:Cell<usize>= const{Cell::new(0)};
    static STILL:Cell<bool>=const{Cell::new(false)};
}
pub fn set(i: usize) {
    CURRENT.set(if i < SET.len() { i } else { 0 })
}
pub fn index() -> usize {
    CURRENT.get()
}
pub fn get() -> Palette {
    SET[index()]
}
pub fn reduce(value: bool) {
    STILL.set(value)
}
pub fn reduced() -> bool {
    STILL.get()
}
pub fn radius() -> u8 {
    [21, 16, 16, 25][index()]
}
pub fn card_radius() -> u8 {
    [16, 12, 9, 20][index()]
}
pub fn adapt(c: Color32) -> Color32 {
    let p = get();
    let [r, g, b, a] = c.to_array();
    if r == g && g == b {
        if a != 255 {
            if a >= 220 && (12..=55).contains(&r) {
                return if r < 34 { p.bg } else { p.paper };
            }
            return if r == a {
                p.ink.linear_multiply(a as f32 / 255.)
            } else {
                c
            };
        }
        match r {
            0 => c,
            1..=23 => p.wash,
            24..=34 => p.bg,
            35..=48 => p.paper,
            49..=58 => p.wash,
            59..=80 => p.soft,
            81..=116 => p.line,
            117..=190 => p.sub,
            _ => p.ink,
        }
    } else if a == 255 && b >= 215 && r < 80 && g > 85 && g < 165 {
        p.accent
    } else {
        c
    }
}
pub fn choices(ui: &mut Ui, r: Rect, selected: &mut usize, vertical: bool) -> bool {
    let current = get();
    let mut clicked = false;
    for (i, p) in SET.iter().enumerate() {
        let w = if vertical {
            r.width()
        } else {
            (r.width() - 24.) / 4.
        };
        let item = if vertical {
            rect(r.left(), r.top() + i as f32 * 43., w, 40.)
        } else {
            rect(r.left() + i as f32 * (w + 8.), r.top(), w, r.height())
        };
        let h = ui
            .interact(item, Id::new(("palette", vertical, i)), Sense::click())
            .on_hover_cursor(CursorIcon::PointingHand);
        let draw = ui.painter().literal();
        let active = *selected == i;
        draw.rect(
            item,
            11,
            if h.hovered() { current.wash } else { p.paper },
            (
                if active { 2. } else { 1. },
                if active { current.accent } else { current.line },
            ),
            StrokeKind::Inside,
        );
        if !vertical {
            let b = rect(
                item.left() + 7.,
                item.top() + 7.,
                w - 14.,
                item.height() - 44.,
            );
            draw.rect_filled(b, 8, p.sky);
            for j in 0..8 {
                let y = b.top() + j as f32 * b.height() / 8.;
                let fill = p.b.linear_multiply((j + 1) as f32 / 10.);
                draw.rect_filled(
                    rect(b.left() + 2., y, b.width() - 4., b.height() / 8.),
                    3,
                    fill,
                );
            }
            draw.circle_filled(b.right_top() + vec2(-14., 13.), 6., p.sun);
            let side = rect(
                b.left() + 7.,
                b.top() + 8.,
                b.width() * 0.25,
                b.height() - 16.,
            );
            draw.rect_filled(side, 4, p.sidebar);
            for (ix, c) in [p.accent, p.c, p.line, p.d].into_iter().enumerate() {
                draw.rect_filled(
                    rect(
                        side.left() + 4.,
                        side.top() + 6. + ix as f32 * 10.,
                        side.width() - 8.,
                        5.,
                    ),
                    2,
                    c,
                )
            }
            let main = Rect::from_min_max(
                side.right_top() + vec2(4., 0.),
                b.right_bottom() - vec2(7., 8.),
            );
            draw.rect_filled(main, 4, p.bg);
            let slot = (main.size() - vec2(13., 13.)) / 2.;
            for (j, &color) in p.notes.iter().take(4).enumerate() {
                let xy = main.min
                    + vec2(5., 5.)
                    + vec2((j % 2) as f32, (j / 2) as f32) * (slot + vec2(3., 3.));
                draw.rect_filled(Rect::from_min_size(xy, slot), 3, color);
            }
        }
        let y = if vertical {
            item.center().y
        } else {
            item.bottom() - 18.
        };
        let mut x = item.left() + 17.;
        for color in [p.accent, p.notes[0], p.notes[1]] {
            if w < 82. {
                x = item.left() + 2.;
                break;
            }
            draw.circle_filled(pos2(x, y), 7., color);
            x += 10.;
            if w < 110. {
                break;
            }
        }
        draw.text(
            pos2(x + 5., y),
            Align2::LEFT_CENTER,
            NAMES[i],
            font(13., active),
            if h.hovered() { current.ink } else { p.ink },
        );
        if active && w >= 110. {
            draw.text(
                pos2(item.right() - 16., y),
                Align2::CENTER_CENTER,
                "✓",
                font(13., true),
                p.accent,
            );
        }
        if h.clicked() {
            *selected = i;
            clicked = true;
            ui.ctx().request_repaint()
        }
    }
    clicked
}
pub fn popup(ui: &mut Ui, s: Rect, anchor: Rect, selected: &mut usize) -> bool {
    let r = rect(
        (anchor.right() - 206.).clamp(4., (s.right() - 214.).max(4.)),
        (anchor.bottom() + 6.).clamp(4., (s.bottom() - 194.).max(4.)),
        206.,
        186.,
    );
    let p = get();
    let draw = ui.painter().literal();
    draw.rect(
        r.expand(3.),
        16,
        Color32::from_black_alpha(28),
        Stroke::NONE,
        StrokeKind::Inside,
    );
    draw.rect(r, 14, p.bg, (1., p.line), StrokeKind::Inside);
    choices(ui, r.shrink(8.), selected, true)
        || ui.ctx().input(|i| {
            i.pointer.primary_pressed() && i.pointer.hover_pos().is_none_or(|pos| !r.contains(pos))
        })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn readable_themes_and_invalid_preferences() {
        fn luminance(c: Color32) -> f32 {
            let f = |n: u8| {
                let s = f32::from(n) / 255.;
                if s <= 0.04045 {
                    s / 12.92
                } else {
                    ((s + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * f(c.r()) + 0.7152 * f(c.g()) + 0.0722 * f(c.b())
        }
        for (i, p) in SET.iter().enumerate() {
            set(i);
            assert_eq!(adapt(Color32::from_gray(232)), p.ink);
            for (a, b) in [(p.ink, p.paper), (p.sub, p.bg), (p.on, p.accent)]
                .into_iter()
                .chain(p.notes.iter().map(|&c| (p.nink, c)))
            {
                let l = luminance(a);
                let r = luminance(b);
                assert!((l.max(r) + 0.05) / (l.min(r) + 0.05) >= 4.5, "{}", NAMES[i]);
            }
        }
        set(usize::MAX);
        assert_eq!(index(), 0)
    }
}
