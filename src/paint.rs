//! Explicit scene primitives for the file browser. GPUI owns glyph shaping,
//! path tessellation, compositing, image atlas lifetime, and device scaling.
//! Shared preview jobs only exchange pixel buffers and repaint notifications.
use crate::scene::Context;
use ecolor::Color32;
use emath::{pos2, vec2, Pos2, Rangef, Rect, Vec2};
use gpui::{point, px, size, Bounds, Corners, Pixels, Point, RenderImage};
use std::sync::{Arc, Mutex};

#[path = "paint_text.rs"]
mod labels;
pub use labels::*;

#[derive(Clone, Debug, PartialEq)]
pub struct ColorImage {
    pub size: [usize; 2],
    pub pixels: Vec<Color32>,
}
impl ColorImage {
    #[cfg(test)]
    pub fn new(size: [usize; 2], color: Color32) -> Self {
        Self {
            size,
            pixels: vec![color; size[0] * size[1]],
        }
    }

    pub fn from_rgba_premultiplied(size: [usize; 2], rgba: &[u8]) -> Self {
        assert_eq!(rgba.len(), size[0] * size[1] * 4);
        Self {
            size,
            pixels: bytemuck::cast_slice(rgba).to_vec(),
        }
    }

    // GDI and tiny-skia premultiply sRGB bytes. The 1.x thumbnail cache instead
    // stores ecolor's linear-light premultiplication. Keep these formats distinct.
    pub fn from_device_rgba(size: [usize; 2], rgba: &[u8]) -> Self {
        assert_eq!(rgba.len(), size[0] * size[1] * 4);
        let pixels = rgba
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&[r, g, b, a]| {
                if a == 255 {
                    return Color32::from_rgb(r, g, b);
                }
                if a == 0 {
                    return Color32::TRANSPARENT;
                }
                let up =
                    |v: u8| ((u32::from(v) * 255 + u32::from(a) / 2) / u32::from(a)).min(255) as u8;
                Color32::from_rgba_unmultiplied(up(r), up(g), up(b), a)
            })
            .collect();
        Self { size, pixels }
    }
    pub fn from_rgba_unmultiplied(size: [usize; 2], rgba: &[u8]) -> Self {
        assert_eq!(rgba.len(), size[0] * size[1] * 4);
        let pixels = rgba
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&[r, g, b, a]| Color32::from_rgba_unmultiplied(r, g, b, a))
            .collect();
        Self { size, pixels }
    }
    pub fn as_raw(&self) -> &[u8] {
        bytemuck::cast_slice(&self.pixels)
    }

    // The on-disk preview cache is premultiplied RGBA; GPUI's bitmap atlas
    // expects straight BGRA. Convert when a decoded frame reaches the GPU.
    fn into_image(mut self) -> Arc<RenderImage> {
        for pixel in &mut self.pixels {
            let [r, g, b, a] = if pixel.a() == 255 {
                pixel.to_array()
            } else {
                pixel.to_srgba_unmultiplied()
            };
            *pixel = Color32::from_rgba_premultiplied(b, g, r, a);
        }
        let bytes = bytemuck::cast_slice(&self.pixels).to_vec();
        bitmap(self.size, bytes)
    }
}
impl std::ops::Index<(usize, usize)> for ColorImage {
    type Output = Color32;
    fn index(&self, (x, y): (usize, usize)) -> &Color32 {
        &self.pixels[y * self.size[0] + x]
    }
}

fn bitmap([w, h]: [usize; 2], bytes: Vec<u8>) -> Arc<RenderImage> {
    let buffer = image::RgbaImage::from_raw(w as u32, h as u32, bytes)
        .expect("a decoded frame must contain all RGBA channels");
    Arc::new(RenderImage::new(vec![image::Frame::new(buffer)]))
}
#[derive(Clone, Copy)]
pub enum TextureOptions {
    Linear,
}
impl TextureOptions {
    pub const LINEAR: Self = Self::Linear;
}

#[derive(Debug)]
struct Bitmap {
    original: Arc<RenderImage>,
    // Only icons need a persistent tint. One entry per source avoids
    // retaining a separate GPU upload for every alpha during animation.
    tint: Mutex<Option<(Color32, Arc<RenderImage>)>>,
}
#[derive(Clone, Debug)]
pub struct TextureId(Arc<Bitmap>);
impl PartialEq for TextureId {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
impl TextureId {
    fn make(frame: ColorImage) -> Self {
        Self(Arc::new(Bitmap {
            original: frame.into_image(),
            tint: Mutex::default(),
        }))
    }
    fn image(&self, tint: Color32) -> Arc<RenderImage> {
        if tint == Color32::WHITE {
            return self.0.original.clone();
        }
        let mut cache = self.0.tint.lock().unwrap();
        if let Some((c, image)) = &*cache {
            if *c == tint {
                return image.clone();
            }
        }
        let frame = &self.0.original;
        let sz = frame.size(0);
        let mut bytes = frame.as_bytes(0).expect("single image frame").to_vec();
        let [r, g, b, a] = tint.to_srgba_unmultiplied();
        let mul = |v: u8, col: u8| ((v as u16 * col as u16 + 127) / 255) as u8;
        for pixel in bytes.as_chunks_mut::<4>().0 {
            *pixel = [
                mul(pixel[0], b),
                mul(pixel[1], g),
                mul(pixel[2], r),
                mul(pixel[3], a),
            ];
        }
        let image = bitmap([sz.width.0 as usize, sz.height.0 as usize], bytes);
        *cache = Some((tint, image.clone()));
        image
    }
}
#[derive(Clone, Debug)]
pub struct TextureHandle(TextureId);
impl TextureHandle {
    pub fn id(&self) -> TextureId {
        self.0.clone()
    }
    pub fn size(&self) -> [usize; 2] {
        let sz = self.0 .0.original.size(0);
        [sz.width.0 as usize, sz.height.0 as usize]
    }
    pub fn size_vec2(&self) -> Vec2 {
        let [w, h] = self.size();
        vec2(w as f32, h as f32)
    }
    pub fn set(&mut self, image: ColorImage, _sampling: TextureOptions) {
        self.0 = TextureId::make(image)
    }
}
impl Context {
    pub fn load_texture(
        &self,
        _label: impl AsRef<str>,
        image: ColorImage,
        _sampling: TextureOptions,
    ) -> TextureHandle {
        TextureHandle(TextureId::make(image))
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct CornerRadius {
    pub nw: u8,
    pub ne: u8,
    pub sw: u8,
    pub se: u8,
}
impl CornerRadius {
    pub fn same(r: u8) -> Self {
        Self {
            nw: r,
            ne: r,
            sw: r,
            se: r,
        }
    }
    fn gpui(self, r: Rect) -> Corners<Pixels> {
        let max = r.width().min(r.height()).max(0.) * 0.5;
        let radius = |x: u8| px((x as f32).min(max));
        Corners {
            top_left: radius(self.nw),
            top_right: radius(self.ne),
            bottom_left: radius(self.sw),
            bottom_right: radius(self.se),
        }
    }
}
impl From<u8> for CornerRadius {
    fn from(r: u8) -> Self {
        Self::same(r)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Stroke {
    pub width: f32,
    pub color: Color32,
}
impl Stroke {
    pub const NONE: Self = Self {
        width: 0.,
        color: Color32::TRANSPARENT,
    };
    pub fn new(width: f32, color: Color32) -> Self {
        Self { width, color }
    }
}
impl From<(f32, Color32)> for Stroke {
    fn from((w, c): (f32, Color32)) -> Self {
        Self::new(w, c)
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StrokeKind {
    Inside,
    Middle,
}
#[derive(Clone, Copy)]
pub struct Shadow {
    pub offset: [i8; 2],
    pub blur: u8,
    pub spread: u8,
    pub color: Color32,
}
impl Shadow {
    pub fn as_shape(self, r: Rect, corner: impl Into<CornerRadius>) -> Shape {
        Shape::Shadow(r, corner.into(), self)
    }
}
#[derive(Clone)]
pub struct PathShape {
    pub points: Vec<Pos2>,
    pub closed: bool,
    fill: Color32,
    stroke: Stroke,
    dash: Option<[f32; 2]>,
}
#[derive(Clone)]
pub struct TextShape {
    pub pos: Pos2,
    pub galley: Arc<Galley>,
}
#[derive(Clone)]
pub enum Shape {
    Rect(Rect, CornerRadius, Color32, Stroke),
    Gradient(Rect, CornerRadius, f32, Color32, f32),
    Shadow(Rect, CornerRadius, Shadow),
    Path(PathShape),
    Text(TextShape),
    Image(TextureId, Rect, Rect, Color32),
}
impl Shape {
    pub fn line(points: Vec<Pos2>, stroke: impl Into<Stroke>) -> Self {
        Self::Path(PathShape {
            points,
            closed: false,
            fill: Color32::TRANSPARENT,
            stroke: stroke.into(),
            dash: None,
        })
    }
    pub fn dashed_line(
        points: &[Pos2],
        stroke: impl Into<Stroke>,
        dash: f32,
        gap: f32,
    ) -> [Self; 1] {
        [Self::Path(PathShape {
            points: points.to_vec(),
            closed: false,
            fill: Color32::TRANSPARENT,
            stroke: stroke.into(),
            dash: Some([dash, gap]),
        })]
    }
    pub fn convex_polygon(points: Vec<Pos2>, fill: Color32, stroke: impl Into<Stroke>) -> Self {
        Self::Path(PathShape {
            points,
            closed: true,
            fill,
            stroke: stroke.into(),
            dash: None,
        })
    }
}
#[derive(Clone)]
pub struct ClippedShape {
    pub clip_rect: Rect,
    pub shape: Shape,
    pub opacity: f32,
    delta: Vec2,
    literal: bool,
}
/// Transform recorded drawing commands without mutating model or pointer state.
pub fn transform(shapes: &mut [ClippedShape], delta: Vec2, opacity: f32) {
    for s in shapes {
        s.delta += delta;
        s.clip_rect = s.clip_rect.translate(delta);
        s.opacity *= opacity.clamp(0., 1.);
    }
}
#[derive(Clone)]
pub struct Painter {
    ctx: Context,
    clip: Rect,
    opacity: f32,
    literal: bool,
}
impl Painter {
    pub fn new(ctx: Context, clip: Rect) -> Self {
        Self {
            ctx,
            clip,
            opacity: 1.,
            literal: false,
        }
    }
    pub fn clip_rect(&self) -> Rect {
        self.clip
    }
    pub fn shape_count(&self) -> usize {
        self.ctx.shapes.lock().unwrap().len()
    }
    pub fn with_clip_rect(&self, r: Rect) -> Self {
        Self {
            clip: self.clip.intersect(r),
            ..self.clone()
        }
    }
    pub fn set_clip_rect(&mut self, r: Rect) {
        self.clip = r
    }
    pub fn literal(&self) -> Self {
        Self {
            literal: true,
            ..self.clone()
        }
    }
    pub fn set_opacity(&mut self, a: f32) {
        self.opacity = a.clamp(0., 1.)
    }
    pub fn add(&self, shape: Shape) {
        if self.opacity <= 0. || !self.clip.is_positive() {
            return;
        }
        let op = ClippedShape {
            clip_rect: self.clip,
            shape,
            opacity: self.opacity,
            delta: Vec2::ZERO,
            literal: self.literal,
        };
        self.ctx.shapes.lock().unwrap().push(op);
    }
    pub fn extend(&self, shapes: impl IntoIterator<Item = Shape>) {
        for s in shapes {
            self.add(s)
        }
    }
    pub fn line_segment(&self, [a, b]: [Pos2; 2], stroke: impl Into<Stroke>) {
        let stroke = stroke.into();
        if stroke.width <= 0. {
            return;
        }
        let pad = stroke.width * 0.5;
        if a.x == b.x || a.y == b.y {
            let r = Rect::from_two_pos(a, b).expand(pad);
            self.rect_filled(r, 0, stroke.color);
        } else {
            self.add(Shape::line(vec![a, b], stroke))
        }
    }
    pub fn hline(&self, x: impl Into<Rangef>, y: f32, stroke: impl Into<Stroke>) {
        let x = x.into();
        self.line_segment([pos2(x.min, y), pos2(x.max, y)], stroke);
    }
    pub fn vline(&self, x: f32, y: impl Into<Rangef>, stroke: impl Into<Stroke>) {
        let y = y.into();
        self.line_segment([pos2(x, y.min), pos2(x, y.max)], stroke)
    }
    pub fn rect(
        &self,
        r: Rect,
        round: impl Into<CornerRadius>,
        fill: Color32,
        stroke: impl Into<Stroke>,
        kind: StrokeKind,
    ) {
        let stroke = stroke.into();
        let r = if kind == StrokeKind::Middle {
            r.expand(stroke.width * 0.5)
        } else {
            r
        };
        if r.is_positive() && r.intersects(self.clip) {
            self.add(Shape::Rect(r, round.into(), fill, stroke))
        }
    }
    pub fn rect_filled(&self, r: Rect, round: impl Into<CornerRadius>, fill: Color32) {
        self.rect(r, round, fill, Stroke::NONE, StrokeKind::Inside)
    }
    pub fn rect_stroke(
        &self,
        r: Rect,
        round: impl Into<CornerRadius>,
        stroke: impl Into<Stroke>,
        kind: StrokeKind,
    ) {
        self.rect(r, round, Color32::TRANSPARENT, stroke, kind)
    }
    pub fn circle(&self, c: Pos2, radius: f32, fill: Color32, stroke: impl Into<Stroke>) {
        self.rect(
            Rect::from_center_size(c, Vec2::splat(2. * radius)),
            u8::MAX,
            fill,
            stroke,
            StrokeKind::Middle,
        );
    }
    pub fn circle_filled(&self, c: Pos2, radius: f32, fill: Color32) {
        self.circle(c, radius, fill, Stroke::NONE)
    }
    pub fn circle_stroke(&self, c: Pos2, radius: f32, stroke: impl Into<Stroke>) {
        self.circle(c, radius, Color32::TRANSPARENT, stroke)
    }
    pub fn image(&self, tex: TextureId, dest: Rect, uv: Rect, tint: Color32) {
        if dest.is_positive() && uv.is_positive() && dest.intersects(self.clip) {
            self.add(Shape::Image(tex, dest, uv, tint))
        }
    }
}

fn location(pos: Pos2) -> Point<Pixels> {
    point(px(pos.x), px(pos.y))
}
fn bounds(r: Rect) -> Bounds<Pixels> {
    Bounds::new(location(r.min), size(px(r.width()), px(r.height())))
}

impl ClippedShape {
    fn ink(&self, c: Color32) -> gpui::Hsla {
        let color = if self.literal || c.a() == 0 {
            c
        } else {
            crate::theme::adapt(c)
        };
        let mut out = gpui::rgba(u32::from_be_bytes(color.to_srgba_unmultiplied()));
        out.a *= self.opacity;
        out.into()
    }
    fn path(&self, window: &mut gpui::Window, path: &PathShape) {
        let Some(first) = path.points.first() else {
            return;
        };
        let draw = |window: &mut gpui::Window, mut b: gpui::PathBuilder, c: Color32| {
            b.move_to(location(*first + self.delta));
            for &p in path.points.iter().skip(1) {
                b.line_to(location(p + self.delta))
            }
            if path.closed {
                b.close();
            }
            if let Ok(shape) = b.build() {
                window.paint_path(shape, self.ink(c))
            }
        };
        if path.fill.a() != 0 && path.points.len() >= 3 {
            draw(window, gpui::PathBuilder::fill(), path.fill);
        }
        if path.stroke.width > 0. && path.stroke.color.a() != 0 && path.points.len() >= 2 {
            let mut b = gpui::PathBuilder::stroke(px(path.stroke.width));
            if let Some([dash, gap]) = path.dash {
                b = b.dash_array(&[px(dash), px(gap)])
            }
            draw(window, b, path.stroke.color)
        }
    }
    fn draw(&self, window: &mut gpui::Window, cx: &mut gpui::App) {
        match &self.shape {
            Shape::Rect(r, round, fill, edge) => {
                window.paint_quad(gpui::quad(
                    bounds(r.translate(self.delta)),
                    round.gpui(*r),
                    self.ink(*fill),
                    px(edge.width),
                    self.ink(edge.color),
                    gpui::BorderStyle::default(),
                ));
            }
            Shape::Gradient(r, round, angle, light, end) => {
                let color = self.ink(*light);
                let mut fade = color;
                fade.a = 0.;
                window.paint_quad(gpui::quad(
                    bounds(r.translate(self.delta)),
                    round.gpui(*r),
                    gpui::linear_gradient(
                        *angle,
                        gpui::linear_color_stop(color, 0.),
                        gpui::linear_color_stop(fade, *end),
                    ),
                    px(0.),
                    fade,
                    gpui::BorderStyle::default(),
                ));
            }
            Shape::Shadow(r, round, shadow) => {
                let [x, y] = shadow.offset;
                window.paint_drop_shadows(
                    bounds(r.translate(self.delta)),
                    round.gpui(*r),
                    &[gpui::BoxShadow {
                        offset: point(px(x as f32), px(y as f32)),
                        color: self.ink(shadow.color),
                        blur_radius: px(shadow.blur as f32),
                        spread_radius: px(shadow.spread as f32),
                        inset: false,
                    }],
                );
            }
            Shape::Path(path) => self.path(window, path),
            Shape::Text(text) => text.galley.paint(text.pos + self.delta, self, window, cx),
            Shape::Image(tex, dest, uv, tint) => {
                let dest = dest.translate(self.delta);
                // UV is the crop rectangle in normalized source coordinates.
                let full = dest.size() / uv.size();
                let image_rect = Rect::from_min_size(dest.min - uv.min.to_vec2() * full, full);
                let tint = if self.literal || *tint == Color32::WHITE {
                    *tint
                } else {
                    crate::theme::adapt(*tint)
                };
                let data = tex.image(tint.linear_multiply(self.opacity));
                let _ = window.paint_image(
                    bounds(dest),
                    bounds(image_rect),
                    Corners::default(),
                    data,
                    0,
                    false,
                );
            }
        }
    }
}
/// Draw in submission order. A single GPUI content mask is shared by adjacent
/// primitives from the same panel to keep scroll and overlay clipping local.
pub fn render(shapes: &[ClippedShape], window: &mut gpui::Window, cx: &mut gpui::App) {
    let viewport = window.viewport_size();
    let viewport = Rect::from_min_size(
        Pos2::ZERO,
        vec2(viewport.width.into(), viewport.height.into()),
    );
    for group in shapes.chunk_by(|a, b| a.clip_rect == b.clip_rect) {
        let clip = group[0].clip_rect.intersect(viewport);
        if !clip.is_positive() {
            continue;
        }
        window.with_content_mask(
            Some(gpui::ContentMask {
                bounds: bounds(clip),
            }),
            |w| {
                for item in group {
                    if item.opacity > 0. {
                        item.draw(w, cx)
                    }
                }
            },
        )
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn decoded_bytes_keep_cache_order_and_gpu_uses_straight_bgra() {
        let device = [30, 0, 100, 255, 128, 0, 0, 128];
        let source = ColorImage::from_device_rgba([2, 1], &device);
        let cache = source.as_raw();
        assert_eq!(cache, [30, 0, 100, 255, 188, 0, 0, 128]);
        let image = ColorImage::from_rgba_premultiplied([2, 1], cache);
        assert_eq!(image.as_raw(), cache);
        let data = image.into_image();
        assert_eq!(data.as_bytes(0).unwrap(), [100, 0, 30, 255, 0, 0, 255, 128]);
    }
    #[test]
    fn updated_video_frames_keep_older_draw_commands_valid() {
        let ctx = Context::default();
        let mut tex = ctx.load_texture(
            "video",
            ColorImage::new([1, 1], Color32::RED),
            TextureOptions::LINEAR,
        );
        let original = tex.id();
        tex.set(
            ColorImage::new([1, 1], Color32::GREEN),
            TextureOptions::LINEAR,
        );
        assert_ne!(original, tex.id());
        assert_eq!(
            original.image(Color32::WHITE).as_bytes(0).unwrap(),
            [0, 0, 255, 255]
        );
    }
    #[test]
    fn animation_applies_translation_to_clip_and_content_without_mutating_source() {
        let r = Rect::from_min_max(pos2(10., 20.), pos2(50., 60.));
        let mut commands = [ClippedShape {
            shape: Shape::Rect(r, 4.into(), Color32::RED, Stroke::NONE),
            opacity: 0.8,
            delta: Vec2::ZERO,
            clip_rect: r,
            literal: true,
        }];
        let d = vec2(-9., 0.);
        transform(&mut commands, d, 0.5);
        assert_eq!(commands[0].clip_rect, r.translate(d));
        assert_eq!(commands[0].opacity, 0.4);
        assert!(matches!(&commands[0].shape,Shape::Rect(origin,..) if *origin==r));
    }
}
