//! Typography for the native scene. Byte-indexed spans let the search
//! highlighter share GPUI's text cache with the same line without highlights.
use super::{location, ClippedShape, Painter, Shape, TextShape};
use crate::scene::Context;
use ecolor::Color32;
use emath::{pos2, vec2, Align, Align2, Pos2, Rect, Vec2};
use gpui::{px, TextRun, WindowTextSystem};
use std::{cell::RefCell, ops::Range, rc::Weak, sync::Arc};

thread_local! {
    // Layout and paint may only use the current window on the foreground
    // thread. Workers can send decoded data without retaining a window.
    static TEXT:RefCell<Weak<WindowTextSystem>>=const {RefCell::new(Weak::new())};
}
pub fn begin_frame(window: &gpui::Window) {
    TEXT.with_borrow_mut(|w| *w = std::rc::Rc::downgrade(window.text_system()));
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum FontFamily {
    Proportional,
    Name(Arc<str>),
}
#[derive(Clone, Debug)]
pub struct FontId {
    pub size: f32,
    pub family: FontFamily,
}
impl FontId {
    pub fn new(size: f32, family: FontFamily) -> Self {
        Self { size, family }
    }
    pub fn proportional(size: f32) -> Self {
        Self::new(size, FontFamily::Proportional)
    }
    fn native(&self, text: &str) -> gpui::Font {
        let mut f = gpui::font(if text.is_ascii() {
            "Segoe UI"
        } else {
            "Microsoft YaHei UI"
        });
        if matches!(&self.family,FontFamily::Name(n) if n.as_ref()=="bold") {
            f.weight = gpui::FontWeight::SEMIBOLD
        }
        f
    }
}
#[derive(Clone)]
pub struct TextFormat {
    pub font_id: FontId,
    pub color: Color32,
    pub background: Color32,
}
impl TextFormat {
    pub fn simple(font_id: FontId, color: Color32) -> Self {
        Self {
            font_id,
            color,
            background: Color32::TRANSPARENT,
        }
    }
}
pub mod text {
    use super::*;
    pub struct TextWrapping {
        pub max_width: f32,
        pub max_rows: usize,
        pub break_anywhere: bool,
    }
    impl Default for TextWrapping {
        fn default() -> Self {
            Self {
                max_width: f32::INFINITY,
                max_rows: usize::MAX,
                break_anywhere: false,
            }
        }
    }
    impl TextWrapping {
        pub fn truncate_at_width(w: f32) -> Self {
            Self {
                max_width: w,
                max_rows: 1,
                break_anywhere: true,
            }
        }
    }
    #[derive(Default)]
    pub struct LayoutJob {
        pub text: String,
        pub(super) spans: Vec<(Range<usize>, TextFormat)>,
        pub wrap: TextWrapping,
        pub halign: Align,
        pub line_height: Option<f32>,
    }
    impl LayoutJob {
        pub fn simple_singleline(text: String, font: FontId, c: Color32) -> Self {
            let end = text.len();
            Self {
                text,
                spans: vec![(0..end, TextFormat::simple(font, c))],
                wrap: TextWrapping::truncate_at_width(f32::INFINITY),
                halign: Align::Min,
                line_height: None,
            }
        }
        pub fn simple(text: String, font: FontId, c: Color32, width: f32) -> Self {
            Self {
                wrap: TextWrapping {
                    max_width: width,
                    ..Default::default()
                },
                ..Self::simple_singleline(text, font, c)
            }
        }
        pub fn append(&mut self, text: &str, _indent: f32, format: TextFormat) {
            if text.is_empty() {
                return;
            }
            let start = self.text.len();
            self.text.push_str(text);
            self.spans.push((start..self.text.len(), format));
        }
    }
}
#[derive(Clone)]
pub struct Galley {
    text: String,
    spans: Vec<(Range<usize>, TextFormat)>,
    lines: Vec<(Range<usize>, f32)>,
    font: FontId,
    line_height: f32,
    size: Vec2,
}
impl Galley {
    pub fn line_count(&self) -> usize {
        self.lines.len()
    }
    pub fn line_rects(&self) -> impl Iterator<Item = Rect> + '_ {
        self.lines.iter().enumerate().map(|(i, (r, x))| {
            let w = fit(&self.text[r.clone()], &self.font, f32::INFINITY).0;
            Rect::from_min_size(
                pos2(*x, i as f32 * self.line_height),
                vec2(w, self.line_height),
            )
        })
    }
    pub fn size(&self) -> Vec2 {
        self.size
    }
    #[cfg(test)]
    pub fn text(&self) -> &str {
        &self.text
    }
    pub(super) fn paint(
        &self,
        origin: Pos2,
        op: &ClippedShape,
        window: &mut gpui::Window,
        cx: &mut gpui::App,
    ) {
        let mut runs = Vec::with_capacity(self.spans.len().min(8));
        for (i, (range, x)) in self.lines.iter().enumerate() {
            let pos = origin + vec2(*x, i as f32 * self.line_height);
            if range.is_empty() || pos.y + self.line_height < op.clip_rect.top() {
                continue;
            }
            if pos.y > op.clip_rect.bottom() {
                break;
            }
            let content = &self.text[range.clone()];
            let font = self.font.native(content);
            runs.clear();
            let mut highlight = false;
            for (span, style) in &self.spans {
                let start = span.start.max(range.start);
                let end = span.end.min(range.end);
                if start >= end {
                    continue;
                }
                let bg = (style.background.a() > 0).then(|| op.ink(style.background));
                highlight |= bg.is_some();
                runs.push(TextRun {
                    len: end - start,
                    font: font.clone(),
                    color: op.ink(style.color),
                    background_color: bg,
                    ..Default::default()
                });
            }
            if runs.is_empty() {
                continue;
            }
            let line = window.text_system().shape_line(
                content.to_owned().into(),
                px(self.font.size),
                &runs,
                None,
            );
            if highlight {
                let _ = line.paint_background(
                    location(pos),
                    px(self.line_height),
                    gpui::TextAlign::Left,
                    None,
                    window,
                    cx,
                );
            }
            let _ = line.paint(
                location(pos),
                px(self.line_height),
                gpui::TextAlign::Left,
                None,
                window,
                cx,
            );
        }
    }
}

// Return advance and the byte boundary before the first overflowing cluster.
// Unit tests can drive the same scene without a native window.
fn fit(text: &str, font: &FontId, width: f32) -> (f32, usize) {
    if text.is_empty() {
        return (0., 0);
    }
    if let Some(system) = TEXT.with_borrow(Weak::upgrade) {
        let run = TextRun {
            len: text.len(),
            font: font.native(text),
            ..Default::default()
        };
        let line = system.layout_line(text, px(font.size), &[run], None);
        return (
            line.width.into(),
            line.index_for_x(px(width)).unwrap_or(text.len()),
        );
    }
    let mut x = 0.;
    let mut count = text.len();
    for (i, ch) in text.char_indices() {
        x += font.size * if ch.is_ascii() { 0.54 } else { 1. };
        if x > width {
            count = count.min(i);
        }
    }
    (x, count)
}
fn advance(text: &str, font: &FontId) -> f32 {
    fit(text, font, f32::INFINITY).0
}

/// Pull the preceding character onto the next line with Chinese closing
/// punctuation. Keep one full character on even the narrowest line.
pub(crate) fn wrap_before_pair(s: &str, start: usize, end: usize) -> usize {
    if end <= start || end >= s.len() {
        return end;
    }
    let (i, prev) = s[start..end].char_indices().next_back().unwrap();
    if i > 0
        && ("（【《“‘「『〈".contains(prev)
            || s[end..].starts_with(|ch| "。！？、，；：）】》”’」』〉".contains(ch)))
    {
        start + i
    } else {
        end
    }
}
fn build(mut job: text::LayoutJob) -> Arc<Galley> {
    let font = job
        .spans
        .first()
        .map(|(_, style)| style.font_id.clone())
        .unwrap_or_else(|| FontId::proportional(13.));
    let line_height = job.line_height.unwrap_or_else(|| (font.size * 1.3).ceil());
    let width = job.wrap.max_width.max(0.);
    if job.wrap.max_rows == 1 {
        // Keep byte offsets for highlights intact when flattening line breaks.
        if job.text.contains(['\n', '\r']) {
            job.text = job.text.replace(['\n', '\r'], " ");
        }
        if width.is_finite() && advance(&job.text, &font) > width {
            let ellipsis = advance("…", &font);
            let end = fit(&job.text, &font, (width - ellipsis).max(0.)).1;
            job.text.truncate(end);
            if width >= ellipsis {
                job.text.push('…');
            }
            job.spans.retain(|(r, _)| r.start < end || r.start == 0);
            if let Some((r, _)) = job.spans.last_mut() {
                r.end = job.text.len();
            }
        }
    }
    let mut lines = Vec::new();
    let mut max_width = 0_f32;
    let mut base = 0;
    for raw in job.text.split('\n') {
        let mut rest = raw.trim_end_matches('\r');
        let mut start = base;
        loop {
            // Bound layout work for long notes and text file previews. The
            // cache then only holds a few display lines per source slice.
            let sample_len = if width.is_finite() && job.wrap.max_rows != 1 {
                let bytes = ((width / font.size * 8.).ceil() as usize).max(32);
                rest.floor_char_boundary(bytes.min(rest.len()))
            } else {
                rest.len()
            };
            let sample = &rest[..sample_len];
            let (measured, mut n) = fit(sample, &font, width);
            if job.wrap.max_rows == 1 {
                n = sample.len()
            }
            if n < rest.len() && !job.wrap.break_anywhere {
                if let Some((i, ch)) = rest[..n]
                    .char_indices()
                    .rev()
                    .find(|(_, ch)| ch.is_whitespace())
                {
                    n = i + ch.len_utf8();
                }
                n = wrap_before_pair(rest, 0, n);
            }
            if n == 0 && !rest.is_empty() {
                n = rest.chars().next().unwrap().len_utf8();
            }
            let w = if n == sample.len() {
                measured
            } else {
                advance(&rest[..n], &font)
            };
            max_width = max_width.max(w);
            let x = match job.halign {
                Align::Min => 0.,
                Align::Center => -w / 2.,
                Align::Max => -w,
            };
            lines.push((start..start + n, x));
            start += n;
            rest = &rest[n..];
            if rest.is_empty() {
                break;
            }
        }
        base += raw.len() + 1;
    }
    let size = vec2(max_width, line_height * lines.len() as f32);
    Arc::new(Galley {
        text: job.text,
        spans: job.spans,
        lines,
        font,
        line_height,
        size,
    })
}
impl Painter {
    pub fn isotropic_advance(&self, text: &str, font: &FontId) -> f32 {
        advance(text, font)
    }
    pub fn layout_job(&self, job: text::LayoutJob) -> Arc<Galley> {
        build(job)
    }
    pub fn layout(&self, s: String, font: FontId, c: Color32, width: f32) -> Arc<Galley> {
        self.layout_job(text::LayoutJob::simple(s, font, c, width))
    }
    pub fn layout_no_wrap(&self, s: String, font: FontId, c: Color32) -> Arc<Galley> {
        self.layout_job(text::LayoutJob::simple_singleline(s, font, c))
    }
    pub fn galley(&self, pos: Pos2, g: Arc<Galley>, _fallback: Color32) {
        if pos.y + g.size.y >= self.clip.top() && pos.y <= self.clip.bottom() {
            self.add(Shape::Text(TextShape { pos, galley: g }));
        }
    }
    pub fn text(
        &self,
        at: Pos2,
        anchor: Align2,
        label: impl ToString,
        font: FontId,
        c: Color32,
    ) -> Rect {
        let g = self.layout_no_wrap(label.to_string(), font, c);
        let bounds = anchor.anchor_size(at, g.size());
        self.galley(bounds.min, g, c);
        bounds
    }
}
impl Context {
    pub fn fonts<R>(&self, read: impl FnOnce(&Painter) -> R) -> R {
        read(&Painter::new(self.clone(), Rect::EVERYTHING))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn truncation_keeps_highlights_on_utf8_boundaries() {
        let mut job = text::LayoutJob::default();
        let f = FontId::proportional(12.);
        job.append("计划", 0., TextFormat::simple(f.clone(), Color32::RED));
        job.append("😀工程.txt", 0., TextFormat::simple(f, Color32::WHITE));
        job.wrap = text::TextWrapping::truncate_at_width(49.);
        let g = build(job);
        assert_eq!(g.text(), "计划😀…");
        assert_eq!(&g.text()[g.spans[1].0.clone()], "😀…");
        assert!(g.size().x <= 49.);
    }
    #[test]
    fn chinese_punctuation_stays_with_its_neighbor_without_losing_utf8_bytes() {
        let s = "到傍晚的深海蓝。留给下一组照片。";
        let g = build(text::LayoutJob::simple(
            s.into(),
            FontId::proportional(12.),
            Color32::WHITE,
            84.,
        ));
        let rows = g
            .lines
            .iter()
            .map(|(r, _)| &g.text()[r.clone()])
            .collect::<Vec<_>>();
        assert_eq!(rows[0], "到傍晚的深海");
        assert!(rows[1].starts_with("蓝。"));
        assert_eq!(rows.concat(), s);
        assert_eq!(wrap_before_pair("甲（乙", 0, 6), 3);
        assert_eq!(wrap_before_pair("甲。", 0, 3), 3);
        assert_eq!(wrap_before_pair("甲乙😀。", 3, 10), 6);
    }
    #[test]
    fn tiny_layout_advances_past_multibyte_characters_and_preserves_newlines() {
        let f = FontId::proportional(12.);
        let g = build(text::LayoutJob::simple(
            "甲乙\r\n\n😀\n".into(),
            f,
            Color32::WHITE,
            0.,
        ));
        let rows = g
            .lines
            .iter()
            .map(|(r, _)| &g.text()[r.clone()])
            .collect::<Vec<_>>();
        assert_eq!(rows, ["甲", "乙", "", "😀", ""]);
    }
}
