//! Control composition, variable viewport scrolling and native text editing.
//! Sizes are logical GPUI pixels and indices into bound strings are UTF-8 bytes.
use super::*;

pub mod scroll_area {
    #[derive(Clone, Copy)]
    pub enum ScrollBarVisibility {
        AlwaysHidden,
    }
}

pub struct ScrollArea {
    x: bool,
    y: bool,
    key: Option<Id>,
    max: Vec2,
    shrink: [bool; 2],
    hide_bars: bool,
    pan: bool,
}
impl ScrollArea {
    pub fn both() -> Self {
        Self {
            x: true,
            y: true,
            key: None,
            max: Vec2::INFINITY,
            shrink: [true; 2],
            hide_bars: false,
            pan: true,
        }
    }
    pub fn vertical() -> Self {
        Self {
            x: false,
            ..Self::both()
        }
    }
    pub fn horizontal() -> Self {
        Self {
            y: false,
            ..Self::both()
        }
    }
    pub fn id_salt(mut self, key: impl Hash) -> Self {
        self.key = Some(Id::new(key));
        self
    }
    pub fn max_height(mut self, v: f32) -> Self {
        self.max.y = v;
        self
    }
    pub fn max_width(mut self, v: f32) -> Self {
        self.max.x = v;
        self
    }
    pub fn auto_shrink(mut self, v: [bool; 2]) -> Self {
        self.shrink = v;
        self
    }
    pub fn drag_to_scroll(mut self, v: bool) -> Self {
        self.pan = v;
        self
    }
    pub fn scroll_bar_visibility(mut self, _: scroll_area::ScrollBarVisibility) -> Self {
        self.hide_bars = true;
        self
    }
    pub fn show<R>(self, ui: &mut Ui, f: impl FnOnce(&mut Ui) -> R) -> InnerResponse<R> {
        self.show_viewport(ui, |ui, _| f(ui))
    }
    pub fn show_rows<R>(
        self,
        ui: &mut Ui,
        height: f32,
        count: usize,
        f: impl FnOnce(&mut Ui, Range<usize>) -> R,
    ) -> InnerResponse<R> {
        let pitch = (height + ui.spacing.item_spacing.y).max(1.);
        self.show_viewport(ui, |ui, view| {
            let first = ((view.top() / pitch).floor().max(0.) as usize).min(count);
            let last = ((view.bottom() / pitch).ceil() as usize + 1).min(count);
            ui.set_min_height((pitch * count as f32 - ui.spacing.item_spacing.y).max(0.));
            ui.pos.y += first as f32 * pitch;
            ui.seq = first as u64;
            f(ui, first..last)
        })
    }
    pub fn show_viewport<R>(
        self,
        ui: &mut Ui,
        f: impl FnOnce(&mut Ui, Rect) -> R,
    ) -> InnerResponse<R> {
        let id = self.key.unwrap_or_else(|| ui.next_id());
        let id = ui.id.with(("scroll", id));
        let available = ui.remaining();
        let mut size = self.max.min(available.size()).max(Vec2::ZERO);
        let mut state = ui.memory(|m| m.scrolls.get(&id).copied().unwrap_or_default());
        let area = Rect::from_min_size(available.min, size);
        let max = (state.extent - size).max(Vec2::ZERO);
        let over = ui.rect_contains_pointer(area);
        if over {
            ui.input_mut(|i| {
                if self.x && max.x > 0. {
                    let dx = if !self.y && i.scroll.x == 0. {
                        std::mem::take(&mut i.scroll.y)
                    } else {
                        std::mem::take(&mut i.scroll.x)
                    };
                    state.offset.x -= dx;
                }
                if self.y && max.y > 0. {
                    state.offset.y -= std::mem::take(&mut i.scroll.y)
                }
            });
        }
        let drag = self
            .pan
            .then(|| ui.interact(area, id.with("pan"), Sense::drag()));
        if let Some(drag) = &drag {
            if drag.dragged() {
                state.offset -= drag.drag_delta()
            }
        }
        state.offset = state.offset.max(Vec2::ZERO).min(max);
        let before = state.offset;
        let mut bounds = area.translate(-before);
        if self.y {
            bounds.max.y += before.y + 1_000_000.
        }
        if self.x {
            bounds.max.x += before.x + 1_000_000.
        }
        let mut child = ui.new_child(UiBuilder::new().max_rect(bounds).id_salt(id));
        child.set_clip_rect(area.intersect(ui.clip_rect()));
        let goal = ui.ctx.session.frame.lock().unwrap().scroll_goal.take();
        let inner = f(&mut child, Rect::from_min_size(before.to_pos2(), size));
        state.extent = child.extent.size();
        let (frame, desired) = {
            let mut s = ui.ctx.session.frame.lock().unwrap();
            let d = s.scroll_goal.take();
            s.scroll_goal = goal;
            (s.frame, d)
        };
        for axis in 0..2 {
            if self.shrink[axis] {
                size[axis] = size[axis].min(state.extent[axis])
            }
        }
        state.last_used = frame;
        state.viewport = size;
        let viewport = Rect::from_min_size(area.min, size);
        let scrolling = ui.spacing.scroll.clone();
        let thickness = scrolling.bar_width.max(3.);
        for (axis, on) in [self.x, self.y].into_iter().enumerate() {
            if !on {
                state.offset[axis] = 0.;
                continue;
            }
            let limit = (state.extent[axis] - size[axis]).max(0.);
            if let Some((target, align)) = desired {
                let delta = match align {
                    Some(Align::Center) => target.center()[axis] - viewport.center()[axis],
                    Some(Align::Min) => target.min[axis] - viewport.min[axis],
                    Some(Align::Max) => target.max[axis] - viewport.max[axis],
                    None if target.min[axis] < viewport.min[axis] => {
                        target.min[axis] - viewport.min[axis]
                    }
                    None => (target.max[axis] - viewport.max[axis]).max(0.),
                };
                state.offset[axis] += delta;
            }
            state.offset[axis] = state.offset[axis].clamp(0., limit);
            if self.hide_bars || limit <= 0. || size[axis] <= 8. {
                continue;
            }
            let other = 1 - axis;
            let mut start = viewport.min;
            let mut len = size;
            len[axis] -= 4.;
            start[axis] += 2.;
            len[other] = thickness;
            start[other] = viewport.max[other] - thickness - scrolling.bar_outer_margin;
            let track = Rect::from_min_size(start, len);
            let scroll = ui.interact(
                track.expand(2.),
                id.with(("bar", axis)),
                Sense::click_and_drag(),
            );
            let handle = (len[axis] * size[axis] / state.extent[axis])
                .clamp(20_f32.min(len[axis]), len[axis]);
            let distance = len[axis] - handle;
            if distance <= 0. {
                continue;
            }
            let mut bar = track;
            bar.min[axis] += distance * before[axis] / limit;
            bar.max[axis] = bar.min[axis] + handle;
            if let Some(p) = scroll.interact_pointer_pos() {
                if scroll.dragged() {
                    state.offset[axis] = (before[axis]
                        + scroll.drag_delta()[axis] * limit / distance)
                        .clamp(0., limit)
                } else if scroll.clicked() && !bar.contains(p) {
                    state.offset[axis] = ((p[axis] - track.min[axis] - handle / 2.) * limit
                        / distance)
                        .clamp(0., limit)
                }
            }
            ui.p.rect_filled(
                bar,
                3,
                Color32::from_white_alpha(if scroll.hovered() || scroll.dragged() {
                    125
                } else {
                    53
                }),
            );
        }
        if state.offset != before {
            ui.ctx.request_repaint()
        }
        ui.memory_mut(|m| {
            m.scrolls.insert(id, state);
        });
        ui.allocate_space(size);
        InnerResponse {
            inner,
            response: Response::passive(&ui.ctx, id, viewport),
        }
    }
}

#[derive(Clone, Copy, Default)]
pub struct Margin {
    pub left: i8,
    pub top: i8,
    pub right: i8,
    pub bottom: i8,
}
impl Margin {
    pub const ZERO: Self = Self::symmetric(0, 0);
    pub const fn symmetric(x: i8, y: i8) -> Self {
        Self {
            left: x,
            right: x,
            top: y,
            bottom: y,
        }
    }
    fn start(self) -> Vec2 {
        vec2(self.left as f32, self.top as f32)
    }
    fn end(self) -> Vec2 {
        vec2(self.right as f32, self.bottom as f32)
    }
    fn inset(self, r: Rect) -> Rect {
        Rect::from_min_max(r.min + self.start(), r.max - self.end())
    }
}
impl From<i8> for Margin {
    fn from(x: i8) -> Self {
        Self::symmetric(x, x)
    }
}

#[derive(Clone, Copy)]
pub struct Frame {
    fill: Color32,
    stroke: Option<Stroke>,
    radius: u8,
    margin: Margin,
}
impl Default for Frame {
    fn default() -> Self {
        Self::NONE
    }
}
impl Frame {
    pub const NONE: Self = Self {
        fill: Color32::TRANSPARENT,
        stroke: None,
        radius: 0,
        margin: Margin::ZERO,
    };
    pub fn new() -> Self {
        Self::NONE
    }
    pub fn popup(_: &Spacing) -> Self {
        Self::new()
            .inner_margin(8)
            .fill(Color32::from_gray(34))
            .corner_radius(10)
    }
    pub fn fill(mut self, c: Color32) -> Self {
        self.fill = c;
        self
    }
    pub fn corner_radius(mut self, r: u8) -> Self {
        self.radius = r;
        self
    }
    pub fn inner_margin(mut self, m: impl Into<Margin>) -> Self {
        self.margin = m.into();
        self
    }
    pub fn stroke(mut self, s: Stroke) -> Self {
        self.stroke = Some(s);
        self
    }
    pub fn show<R>(self, ui: &mut Ui, f: impl FnOnce(&mut Ui) -> R) -> InnerResponse<R> {
        let start = ui.ctx.shapes.lock().unwrap().len();
        let id = ui.next_id();
        let available = self.margin.inset(ui.remaining());
        let mut child = ui.new_child(UiBuilder::new().id_salt(id).max_rect(available));
        let inner = f(&mut child);
        let size = child.extent.size() + self.margin.start() + self.margin.end();
        let (_, bounds) = ui.allocate_space(size);
        if self.fill != Color32::TRANSPARENT || self.stroke.is_some() {
            let painted = ui.ctx.shapes.lock().unwrap().len();
            ui.p.rect_filled(bounds, self.radius, self.fill);
            if let Some(stroke) = self.stroke {
                ui.p.rect_stroke(bounds, self.radius, stroke, StrokeKind::Inside);
            }
            let mut list = ui.ctx.shapes.lock().unwrap();
            let extra = list.len() - painted;
            list[start..].rotate_right(extra);
        }
        InnerResponse {
            inner,
            response: Response::passive(&ui.ctx, id, bounds),
        }
    }
}

pub enum Order {
    Foreground,
}
pub struct Area {
    id: Id,
    origin: Option<Pos2>,
    layer: u8,
}
impl Area {
    pub fn new(id: Id) -> Self {
        Self {
            id,
            origin: None,
            layer: 1,
        }
    }
    pub fn fixed_pos(mut self, at: Pos2) -> Self {
        self.origin = Some(at);
        self
    }
    pub fn order(mut self, _: Order) -> Self {
        self.layer = 1;
        self
    }
    pub fn movable(self, b: bool) -> Self {
        debug_assert!(!b);
        self
    }
    pub fn show<R>(self, ctx: &Context, body: impl FnOnce(&mut Ui) -> R) -> InnerResponse<R> {
        let screen = ctx.screen_rect();
        let prior = ctx.memory(|m| m.sizes.get(&self.id).copied());
        let previous = prior.unwrap_or(vec2(460., 230.)).min(screen.size());
        let pos = self
            .origin
            .unwrap_or_else(|| screen.center() - previous * 0.5)
            .min(screen.max - previous)
            .max(screen.min);
        let bounds = Rect::from_min_max(pos, screen.max);
        let mut ui = Ui::base(ctx, self.id, bounds, self.layer);
        let start = ctx.shapes.lock().unwrap().len();
        let inside = ctx.session.frame.lock().unwrap().current.len();
        let inner = body(&mut ui);
        let area = ui.extent;
        let size = area.size();
        if prior != Some(size) {
            ctx.memory_mut(|m| {
                m.sizes.insert(self.id, size);
            });
            ctx.request_repaint()
        }
        let hit = Hit {
            id: self.id.with("surface"),
            rect: area,
            text: false,
            layer: self.layer,
        };
        let mut frame = ctx.session.frame.lock().unwrap();
        frame.current.insert(inside, hit);
        let mut shapes = ctx.shapes.lock().unwrap().split_off(start);
        frame.overlay.append(&mut shapes);
        InnerResponse {
            inner,
            response: Response::passive(ctx, self.id, area),
        }
    }
}
pub struct Modal {
    area: Area,
    frame: Frame,
    dim: Color32,
}
pub struct ModalResponse<R> {
    pub inner: R,
    pub backdrop_response: Response,
}
impl<R> ModalResponse<R> {
    pub fn should_close(&self) -> bool {
        self.backdrop_response.clicked()
            || self
                .backdrop_response
                .ctx
                .input(|i| i.key_pressed(Key::Escape))
    }
}
impl Modal {
    pub fn new(id: Id) -> Self {
        Self {
            area: Area::new(id),
            frame: Frame::new(),
            dim: Color32::from_black_alpha(127),
        }
    }
    pub fn area(mut self, a: Area) -> Self {
        self.area = a;
        self
    }
    pub fn frame(mut self, f: Frame) -> Self {
        self.frame = f;
        self
    }
    pub fn backdrop_color(mut self, c: Color32) -> Self {
        self.dim = c;
        self
    }
    pub fn show<R>(mut self, ctx: &Context, body: impl FnOnce(&mut Ui) -> R) -> ModalResponse<R> {
        self.area.layer = 2;
        let screen = ctx.screen_rect();
        ctx.session.frame.lock().unwrap().blocked_layer = 2;
        let backdrop = Ui::base(ctx, self.area.id.with("backdrop"), screen, 2);
        let response = backdrop.interact(screen, backdrop.id(), Sense::click());
        let index = ctx.shapes.lock().unwrap().len();
        backdrop.p.rect_filled(screen, 0, self.dim);
        let mut dim = ctx.shapes.lock().unwrap().split_off(index);
        ctx.session.frame.lock().unwrap().overlay.append(&mut dim);
        let inner = self
            .area
            .show(ctx, |ui| self.frame.show(ui, body).inner)
            .inner;
        ModalResponse {
            inner,
            backdrop_response: response,
        }
    }
}

pub enum AboveOrBelow {
    Above,
    Below,
}
pub enum PopupCloseBehavior {
    CloseOnClickOutside,
    CloseOnClick,
}
pub fn popup_below_widget<R>(
    ui: &Ui,
    id: Id,
    trigger: &Response,
    mode: PopupCloseBehavior,
    body: impl FnOnce(&mut Ui) -> R,
) {
    popup_above_or_below_widget(ui, id, trigger, AboveOrBelow::Below, mode, body);
}
pub fn popup_above_or_below_widget<R>(
    ui: &Ui,
    id: Id,
    trigger: &Response,
    side: AboveOrBelow,
    mode: PopupCloseBehavior,
    body: impl FnOnce(&mut Ui) -> R,
) {
    if !ui.memory_mut(|m| {
        if m.popup == Some(id) {
            m.popup_touched = true;
            true
        } else {
            false
        }
    }) {
        return;
    }
    let p = trigger.rect;
    let size = ui
        .memory(|m| m.sizes.get(&id).copied())
        .unwrap_or(vec2(p.width().max(130.), 215.));
    let candidate = if matches!(side, AboveOrBelow::Above)
        || p.bottom() + size.y > ui.ctx.screen_rect().bottom()
    {
        p.left_top() - vec2(0., size.y + 4.)
    } else {
        p.left_bottom() + vec2(0., 4.)
    };
    let mut area = Area::new(id).fixed_pos(candidate);
    area.layer = 3;
    let result = area.show(ui.ctx(), |sub| {
        sub.set_max_width(p.width().max(146.).min(sub.available_width()));
        Frame::popup(sub.style()).show(sub, body)
    });
    if !trigger.clicked()
        && (result.response.clicked_elsewhere()
            || ui.input(|i| {
                i.key_pressed(Key::Escape)
                    || (matches!(mode, PopupCloseBehavior::CloseOnClick)
                        && i.pointer.primary_clicked())
            }))
    {
        ui.memory_mut(|m| m.close_popup());
        ui.ctx.request_repaint();
    }
}

pub trait Widget {
    fn display(self, ui: &mut Ui, bounds: Option<Rect>) -> Response;
}
impl Ui {
    pub fn add(&mut self, w: impl Widget) -> Response {
        w.display(self, None)
    }
    pub fn put(&mut self, r: Rect, w: impl Widget) -> Response {
        w.display(self, Some(r))
    }
    pub fn add_enabled(&mut self, on: bool, w: impl Widget) -> Response {
        let prev = self.enabled;
        self.enabled &= on;
        let outcome = self.add(w);
        self.enabled = prev;
        outcome
    }
    pub fn button(&mut self, caption: impl Into<RichText>) -> Response {
        self.add(Button::new(caption))
    }
    pub fn label(&mut self, caption: impl Into<RichText>) -> Response {
        self.add(Label::new(caption))
    }
    pub fn selectable_label(&mut self, selected: bool, caption: impl Into<RichText>) -> Response {
        let mut b = Button::new(caption).min_size(vec2(self.available_width(), 25.));
        b.left = true;
        b.fill = if selected {
            Color32::from_rgb(37, 99, 193)
        } else {
            Color32::TRANSPARENT
        };
        self.add(b)
    }
    pub fn selectable_value<T: PartialEq>(
        &mut self,
        current: &mut T,
        value: T,
        caption: impl Into<RichText>,
    ) -> Response {
        let selected = *current == value;
        let mut response = self.selectable_label(selected, caption);
        if response.clicked() && !selected {
            *current = value;
            response.changed = true
        }
        response
    }
    pub fn separator(&mut self) {
        let (_, r) = self.allocate_space(vec2(self.available_width(), 1.));
        self.p.rect_filled(r, 0, Color32::from_white_alpha(30));
    }
    fn widget_bounds(&mut self, bounds: Option<Rect>, natural: Vec2) -> (Id, Rect) {
        if let Some(r) = bounds {
            (self.next_id(), r)
        } else {
            self.allocate_space(natural)
        }
    }
}

pub struct RichText {
    text: String,
    ink: Color32,
    font: FontId,
}
impl RichText {
    pub fn new(t: impl ToString) -> Self {
        Self {
            text: t.to_string(),
            ink: Color32::from_gray(231),
            font: FontId::proportional(13.),
        }
    }
    pub fn color(mut self, c: Color32) -> Self {
        self.ink = c;
        self
    }
    pub fn size(mut self, s: f32) -> Self {
        self.font.size = s;
        self
    }
    pub fn strong(mut self) -> Self {
        self.font.family = FontFamily::Name("bold".into());
        self
    }
}
impl From<String> for RichText {
    fn from(s: String) -> Self {
        Self::new(s)
    }
}
impl From<&str> for RichText {
    fn from(s: &str) -> Self {
        Self::new(s)
    }
}
impl From<&String> for RichText {
    fn from(s: &String) -> Self {
        Self::new(s)
    }
}

pub struct Button {
    label: RichText,
    min: Vec2,
    fill: Color32,
    radius: u8,
    left: bool,
}
impl Button {
    pub fn new(t: impl Into<RichText>) -> Self {
        Self {
            label: t.into(),
            min: vec2(26., 26.),
            fill: Color32::from_gray(53),
            radius: 6,
            left: false,
        }
    }
    pub fn min_size(mut self, v: Vec2) -> Self {
        self.min = v;
        self
    }
    pub fn fill(mut self, c: Color32) -> Self {
        self.fill = c;
        self
    }
    pub fn corner_radius(mut self, r: u8) -> Self {
        self.radius = r;
        self
    }
}
impl Widget for Button {
    fn display(self, ui: &mut Ui, bounds: Option<Rect>) -> Response {
        let RichText { text, ink, font } = self.label;
        let g = ui.p.layout_no_wrap(text, font, ink);
        let mut size = (g.size() + vec2(16., 6.)).max(self.min);
        size.x = size.x.min(ui.available_width());
        let (id, r) = ui.widget_bounds(bounds, size);
        let res = ui
            .interact(r, id, Sense::click())
            .on_hover_cursor(CursorIcon::PointingHand);
        let mut p = ui.p.with_clip_rect(r);
        if !ui.enabled {
            p.set_opacity(0.45)
        }
        p.rect_filled(r, self.radius, self.fill);
        let hover = ui
            .ctx
            .animate_bool_with_time(id.with("hover"), res.hovered(), 0.12);
        let press = ui
            .ctx
            .animate_bool_with_time(id.with("press"), res.pressed, 0.065);
        let alpha = (hover * 23. + press * 19.) as u8;
        if alpha > 0 {
            p.rect_filled(r, self.radius, Color32::from_white_alpha(alpha))
        }
        let mut origin = r.center() - g.size() / 2.;
        if self.left {
            origin.x = r.left() + 8.;
        }
        p.galley(origin, g, ink);
        res
    }
}

pub struct Label {
    label: RichText,
    truncate: bool,
    selectable: bool,
}
impl Label {
    pub fn new(t: impl Into<RichText>) -> Self {
        Self {
            label: t.into(),
            truncate: false,
            selectable: false,
        }
    }
    pub fn truncate(mut self) -> Self {
        self.truncate = true;
        self
    }
    pub fn wrap(mut self) -> Self {
        self.truncate = false;
        self
    }
    pub fn selectable(mut self, on: bool) -> Self {
        self.selectable = on;
        self
    }
}
impl Widget for Label {
    fn display(self, ui: &mut Ui, bounds: Option<Rect>) -> Response {
        let RichText {
            mut text,
            ink,
            font,
        } = self.label;
        let width = bounds
            .map_or_else(|| ui.available_width(), |r| r.width())
            .max(1.);
        if self.selectable {
            let mut reader = TextEdit::multiline(&mut text)
                .frame(false)
                .font(font)
                .margin(0)
                .desired_width(width)
                .text_color(ink);
            reader.read_only = true;
            return reader.display(ui, bounds);
        }
        let mut p = ui.p.clone();
        if !ui.enabled {
            p.set_opacity(0.5)
        }
        let g = if self.truncate {
            if p.isotropic_advance(&text, &font) > width {
                let limit = width - p.isotropic_advance("…", &font);
                let mut w = 0.;
                for (i, c) in text.char_indices() {
                    w += p.isotropic_advance(c.encode_utf8(&mut [0; 4]), &font);
                    if w > limit {
                        text.truncate(i);
                        text.push('…');
                        break;
                    }
                }
            }
            p.layout_no_wrap(text, font, ink)
        } else {
            p.layout(text, font, ink, width)
        };
        let (id, r) = ui.widget_bounds(bounds, g.size());
        p.with_clip_rect(r).galley(r.min, g, ink);
        ui.interact(r, id, Sense::hover())
    }
}

#[derive(Default)]
pub(super) struct EditStore {
    fields: HashMap<Id, EditSession>,
}
impl Context {
    /// Snapshot of the committed buffer for the native GPUI input handler.
    /// Marked (uncommitted) IME text is composed by the host on demand.
    pub fn text_state(&self) -> Option<(String, Range<usize>)> {
        let id = self.memory(|m| m.focus)?;
        let edits = self.session.edits.lock().unwrap();
        let s = edits.fields.get(&id)?;
        Some((s.text.clone(), s.selection()))
    }
}

#[derive(Default)]
struct EditSession {
    text: String,
    anchor: usize,
    caret: usize,
    marked: String,
    scroll: Vec2,
    blink: f64,
    undo: Vec<(String, usize)>,
    redo: Vec<(String, usize)>,
    lines: Option<Arc<Lines>>,
    last_used: u64,
}
fn boundary(s: &str, index: usize) -> usize {
    let mut i = index.min(s.len());
    while !s.is_char_boundary(i) {
        i -= 1
    }
    i
}
fn prev(s: &str, at: usize) -> usize {
    s[..at].char_indices().next_back().map_or(0, |(i, _)| i)
}
fn next(s: &str, at: usize) -> usize {
    at + s[at..].chars().next().map_or(0, char::len_utf8)
}
impl EditSession {
    fn selection(&self) -> Range<usize> {
        self.anchor.min(self.caret)..self.anchor.max(self.caret)
    }
    fn seek(&mut self, i: usize, extend: bool) {
        self.caret = boundary(&self.text, i);
        if !extend {
            self.anchor = self.caret;
        }
    }
    fn select(&mut self, r: Range<usize>) {
        self.anchor = boundary(&self.text, r.start);
        self.seek(r.end, true);
    }
    fn span(&self, direction: i32, by_word: bool) -> usize {
        let s = &self.text;
        let mut at = self.caret;
        let advance = if direction < 0 { prev } else { next };
        if !by_word {
            return advance(s, at);
        }
        let mut found = false;
        loop {
            let i = advance(s, at);
            if i == at {
                break;
            }
            let space = s[i.min(at)..i.max(at)].trim().is_empty();
            if found && space {
                break;
            }
            found |= !space;
            at = i;
        }
        at
    }
    fn insert(&mut self, value: &str, multi: bool, limit: usize) {
        let r = self.selection();
        let capacity =
            limit.saturating_sub(self.text.chars().count() - self.text[r.clone()].chars().count());
        let value: String = value
            .chars()
            .filter(|&c| !c.is_control() || (multi && matches!(c, '\n' | '\t')))
            .take(capacity)
            .collect();
        self.marked.clear();
        if self.text[r.clone()] != value {
            if self.undo.len() >= 48 {
                self.undo.remove(0);
            }
            self.undo.push((self.text.clone(), self.caret));
            self.redo.clear();
            self.text.replace_range(r.clone(), &value);
            self.lines = None;
        }
        self.seek(r.start + value.len(), false);
    }
    fn history(&mut self, redo: bool) {
        let (from, to) = if redo {
            (&mut self.redo, &mut self.undo)
        } else {
            (&mut self.undo, &mut self.redo)
        };
        if let Some((s, i)) = from.pop() {
            to.push((std::mem::replace(&mut self.text, s), self.caret));
            self.seek(i, false);
            self.lines = None;
            self.marked.clear();
        }
    }
    fn layout(&mut self, p: &Painter, font: &FontId, width: f32) -> Arc<Lines> {
        if let Some(lines) = &self.lines {
            if lines.width == width && lines.size == font.size {
                return lines.clone();
            }
        }
        let lines = Arc::new(Lines::measure(p, font, &self.text, width));
        self.lines = Some(lines.clone());
        lines
    }
}

/// A row contains caret stops for all its Unicode scalar boundaries, including
/// its end. Repeated widths are cached while measuring long notes and previews.
struct Line {
    stops: Vec<(usize, f32)>,
}
impl Line {
    fn new(start: usize) -> Self {
        Self {
            stops: vec![(start, 0.)],
        }
    }
    fn start(&self) -> usize {
        self.stops[0].0
    }
    fn end(&self) -> usize {
        self.stops.last().unwrap().0
    }
    fn x(&self, i: usize) -> f32 {
        self.stops[self
            .stops
            .partition_point(|(index, _)| *index < i)
            .min(self.stops.len() - 1)]
        .1
    }
    fn byte_at(&self, x: f32) -> usize {
        let index = self
            .stops
            .partition_point(|(_, offset)| *offset < x)
            .min(self.stops.len() - 1);
        if index > 0 && x < (self.stops[index - 1].1 + self.stops[index].1) * 0.5 {
            self.stops[index - 1].0
        } else {
            self.stops[index].0
        }
    }
}
struct Lines {
    rows: Vec<Line>,
    width: f32,
    size: f32,
    pitch: f32,
}
impl Lines {
    fn measure(p: &Painter, font: &FontId, s: &str, width: f32) -> Self {
        let mut advances = HashMap::new();
        let mut rows = Vec::new();
        let mut row = Line::new(0);
        let mut x = 0.;
        for (i, c) in s.char_indices() {
            if c == '\n' {
                rows.push(row);
                row = Line::new(i + 1);
                x = 0.;
                continue;
            }
            let glyph = if ('\u{4e00}'..='\u{9fff}').contains(&c) {
                '中'
            } else {
                c
            };
            let w = *advances.entry(glyph).or_insert_with(|| {
                let mut buf = [0; 4];
                p.isotropic_advance(
                    if glyph == '\t' {
                        "    "
                    } else {
                        glyph.encode_utf8(&mut buf)
                    },
                    font,
                )
            });
            if x > 0. && x + w > width {
                let start = wrap_before_pair(s, row.start(), i);
                if start < i
                    && row.stops.len() > 2
                    && x - row.stops[row.stops.len() - 2].1 + w <= width
                {
                    row.stops.pop();
                    x -= row.stops.last().unwrap().1;
                    rows.push(row);
                    row = Line::new(start);
                    row.stops.push((i, x));
                } else {
                    rows.push(row);
                    row = Line::new(i);
                    x = 0.;
                }
            }
            x += w;
            row.stops.push((i + c.len_utf8(), x));
        }
        rows.push(row);
        Self {
            rows,
            width,
            size: font.size,
            pitch: (font.size * 1.48).ceil().max(1.),
        }
    }
    fn height(&self) -> f32 {
        self.pitch * self.rows.len() as f32
    }
    fn index(&self, byte: usize) -> usize {
        self.rows
            .partition_point(|l| l.start() <= byte)
            .saturating_sub(1)
    }
    fn point(&self, byte: usize) -> Vec2 {
        let i = self.index(byte);
        vec2(self.rows[i].x(byte), i as f32 * self.pitch)
    }
    fn byte(&self, local: Vec2) -> usize {
        let i = ((local.y / self.pitch).floor().max(0.) as usize).min(self.rows.len() - 1);
        self.rows[i].byte_at(local.x)
    }
}

pub struct TextEdit<'a> {
    value: &'a mut String,
    id: Option<Id>,
    salt: Option<Id>,
    font: FontId,
    margin: Margin,
    frame: bool,
    multi: bool,
    read_only: bool,
    ink: Color32,
    align: Align,
    hint: String,
    limit: usize,
    width: f32,
}
impl<'a> TextEdit<'a> {
    pub fn singleline(value: &'a mut String) -> Self {
        Self {
            value,
            id: None,
            salt: None,
            font: FontId::proportional(13.),
            margin: Margin::symmetric(8, 4),
            frame: true,
            multi: false,
            read_only: false,
            ink: Color32::from_gray(235),
            align: Align::Center,
            hint: String::new(),
            limit: usize::MAX,
            width: 240.,
        }
    }
    pub fn multiline(value: &'a mut String) -> Self {
        Self {
            multi: true,
            align: Align::Min,
            ..Self::singleline(value)
        }
    }
    pub fn id(mut self, id: Id) -> Self {
        self.id = Some(id);
        self
    }
    pub fn id_salt(mut self, salt: impl Hash) -> Self {
        self.salt = Some(Id::new(salt));
        self
    }
    pub fn font(mut self, font: FontId) -> Self {
        self.font = font;
        self
    }
    pub fn margin(mut self, m: impl Into<Margin>) -> Self {
        self.margin = m.into();
        self
    }
    pub fn frame(mut self, v: bool) -> Self {
        self.frame = v;
        self
    }
    pub fn text_color(mut self, v: Color32) -> Self {
        self.ink = v;
        self
    }
    pub fn hint_text(mut self, t: impl ToString) -> Self {
        self.hint = t.to_string();
        self
    }
    pub fn char_limit(mut self, n: usize) -> Self {
        self.limit = n;
        self
    }
    pub fn vertical_align(mut self, a: Align) -> Self {
        self.align = a;
        self
    }
    pub fn desired_width(mut self, w: f32) -> Self {
        self.width = w;
        self
    }

    fn key(&self, s: &mut EditSession, res: &Response, k: Key, m: Modifiers, lines: &Lines) {
        let ctrl = m.ctrl || m.command;
        match k {
            Key::A if ctrl => s.select(0..s.text.len()),
            Key::ArrowLeft | Key::ArrowRight => {
                let left = k == Key::ArrowLeft;
                let r = s.selection();
                let at = if !m.shift && !r.is_empty() {
                    if left {
                        r.start
                    } else {
                        r.end
                    }
                } else {
                    s.span(if left { -1 } else { 1 }, ctrl)
                };
                s.seek(at, m.shift);
            }
            Key::ArrowUp | Key::ArrowDown | Key::PageUp | Key::PageDown if self.multi => {
                let mut v = lines.point(s.caret);
                let distance = if matches!(k, Key::PageUp | Key::PageDown) {
                    res.rect.height()
                } else {
                    lines.pitch
                };
                v.y += if matches!(k, Key::ArrowUp | Key::PageUp) {
                    -distance
                } else {
                    distance
                };
                s.seek(lines.byte(v), m.shift);
            }
            Key::Home | Key::End => {
                let row = &lines.rows[lines.index(s.caret)];
                let at = match (k == Key::Home, ctrl) {
                    (true, true) => 0,
                    (false, true) => s.text.len(),
                    (true, false) => row.start(),
                    _ => row.end(),
                };
                s.seek(at, m.shift);
            }
            Key::Delete | Key::Backspace if !self.read_only => {
                if s.selection().is_empty() {
                    s.anchor = s.span(if k == Key::Delete { 1 } else { -1 }, ctrl)
                }
                s.insert("", self.multi, self.limit);
            }
            Key::Z | Key::Y if ctrl && !self.read_only => s.history(k == Key::Y || m.shift),
            Key::Enter if !self.multi => res.surrender_focus(),
            Key::Enter if !ctrl && !self.read_only => s.insert("\n", true, self.limit),
            Key::Escape => res.surrender_focus(),
            _ => {}
        }
    }
    fn events(&self, ui: &Ui, s: &mut EditSession, res: &Response, wrap: f32) {
        let events = ui.input(|i| i.events.clone());
        for event in events {
            if !res.has_focus() {
                break;
            }
            match event {
                Event::Text(t) | Event::Paste(t) if !self.read_only => {
                    s.insert(&t, self.multi, self.limit)
                }
                Event::Preedit(t) if !self.read_only => s.marked = t,
                Event::Replace { range, text } if !self.read_only => {
                    s.select(range);
                    s.insert(&text, self.multi, self.limit);
                }
                Event::Select(r) => s.select(r),
                Event::Copy | Event::Cut => {
                    let r = s.selection();
                    if !r.is_empty() {
                        ui.ctx.session.output.lock().unwrap().clipboard =
                            Some(s.text[r].to_string());
                        if matches!(event, Event::Cut) && !self.read_only {
                            s.insert("", self.multi, self.limit)
                        }
                    }
                }
                Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } if s.marked.is_empty() => {
                    let lines = s.layout(&ui.p, &self.font, wrap);
                    self.key(s, res, key, modifiers, &lines);
                }
                _ => continue,
            }
            s.blink = ui.input(|i| i.time);
        }
    }
}
impl Widget for TextEdit<'_> {
    fn display(self, ui: &mut Ui, bounds: Option<Rect>) -> Response {
        let width = bounds.map_or(self.width.min(ui.available_width()), |b| b.width());
        let pad = self.margin.start() + self.margin.end();
        let wrap = if self.multi {
            (width - pad.x - 1.).max(1.)
        } else {
            f32::INFINITY
        };
        let generated = ui.next_id();
        let id = self
            .id
            .or_else(|| self.salt.map(|i| ui.id.with(i)))
            .unwrap_or(generated);
        let frame = ui.ctx.session.frame.lock().unwrap().frame;
        let ctx = ui.ctx.clone();
        let mut edit = ctx.session.edits.lock().unwrap();
        if frame.is_multiple_of(64) {
            edit.fields.retain(|_, s| frame - s.last_used < 80)
        }
        let s = edit.fields.entry(id).or_default();
        if s.text != *self.value {
            *s = EditSession {
                text: self.value.clone(),
                anchor: self.value.len(),
                caret: self.value.len(),
                ..Default::default()
            }
        }
        s.last_used = frame;
        let lines = s.layout(&ui.p, &self.font, wrap);
        let height = if self.read_only {
            lines.height()
        } else if self.multi {
            lines.pitch * 5.
        } else {
            lines.pitch
        };
        let r = bounds.unwrap_or_else(|| ui.allocate_space(vec2(width, height + pad.y)).1);
        let mut res = ui
            .interact(
                r,
                id,
                Sense {
                    active: true,
                    drag: true,
                    text: true,
                },
            )
            .on_hover_cursor(CursorIcon::Text);
        let mut area = self.margin.inset(r);
        if !self.multi {
            let extra = (area.height() - lines.pitch).max(0.);
            area.min.y += match self.align {
                Align::Min => 0.,
                Align::Max => extra,
                Align::Center => extra * 0.5,
            };
        }
        let (time, press, pos, shift) = ui.input(|i| {
            (
                i.time,
                i.pointer.primary_pressed(),
                i.pointer.pos,
                i.modifiers.shift,
            )
        });
        if res.pressed && press || res.clicked() || res.dragged() || res.drag_stopped() {
            if !res.has_focus() {
                res.request_focus()
            }
            if let Some(pos) = pos {
                let byte = lines.byte(pos - area.min + s.scroll);
                if res.double_clicked() {
                    s.select(0..s.text.len())
                } else if press || res.dragged() || res.drag_stopped() {
                    s.seek(byte, shift || res.dragged() || res.drag_stopped());
                }
            }
            s.blink = time;
        }
        if res.has_focus() {
            self.events(ui, s, &res, wrap)
        } else {
            s.marked.clear()
        }
        if *self.value != s.text {
            self.value.clone_from(&s.text);
            res.changed = true;
        }
        let focused = res.has_focus();
        let mut composition = String::new();
        let (display, lines, cursor) = if focused && !s.marked.is_empty() {
            let r = s.selection();
            composition.clone_from(&s.text);
            composition.replace_range(r.clone(), &s.marked);
            (
                composition.as_str(),
                Arc::new(Lines::measure(&ui.p, &self.font, &composition, wrap)),
                r.start + s.marked.len(),
            )
        } else {
            let lines = s.layout(&ui.p, &self.font, wrap);
            (s.text.as_str(), lines, s.caret)
        };
        let caret = lines.point(cursor);
        let max_y = (lines.height() - area.height()).max(0.);
        if self.multi && res.hovered() && max_y > 0. {
            s.scroll.y -= ui.input_mut(|i| std::mem::take(&mut i.scroll.y));
        }
        if focused && (s.blink == time || res.gained_focus()) {
            s.scroll.y = s
                .scroll
                .y
                .min(caret.y)
                .max(caret.y + lines.pitch - area.height());
            s.scroll.x = s
                .scroll
                .x
                .min(caret.x)
                .max(caret.x + 2. - area.width())
                .max(0.);
        }
        s.scroll.y = s.scroll.y.clamp(0., max_y);
        if self.frame {
            ui.p.rect_filled(r, 6, Color32::from_gray(23));
            ui.p.rect_stroke(
                r,
                6,
                Stroke::new(
                    1.,
                    if focused {
                        Color32::from_rgb(58, 138, 239)
                    } else {
                        Color32::from_white_alpha(33)
                    },
                ),
                StrokeKind::Inside,
            )
        }
        let p = ui.p.with_clip_rect(area);
        let start = area.min - s.scroll;
        let selection = if s.marked.is_empty() {
            s.selection()
        } else {
            s.selection().start..cursor
        };
        let first = ((p.clip_rect().top() - start.y) / lines.pitch).max(0.) as usize;
        let last = (((p.clip_rect().bottom() - start.y) / lines.pitch)
            .ceil()
            .max(0.) as usize)
            .min(lines.rows.len());
        for n in first..last {
            let row = &lines.rows[n];
            let pos = start + vec2(0., n as f32 * lines.pitch);
            if focused
                && !selection.is_empty()
                && selection.end > row.start()
                && selection.start < row.end()
            {
                let x = row.x(selection.start);
                let highlight = Rect::from_min_size(
                    pos + vec2(x, 0.),
                    vec2(row.x(selection.end) - x, lines.pitch),
                );
                p.rect_filled(
                    highlight,
                    1,
                    Color32::from_rgba_unmultiplied(60, 134, 245, 88),
                );
                if !s.marked.is_empty() {
                    p.line_segment(
                        [highlight.left_bottom(), highlight.right_bottom()],
                        Stroke::new(1., self.ink),
                    );
                }
            }
            let (text, ink) = if display.is_empty() {
                (self.hint.clone(), Color32::from_gray(143))
            } else {
                (
                    display[row.start()..row.end()].replace('\t', "    "),
                    self.ink,
                )
            };
            p.text(
                pos + vec2(0., lines.pitch * 0.5),
                Align2::LEFT_CENTER,
                text,
                self.font.clone(),
                ink,
            );
        }
        if focused {
            let rect = Rect::from_min_size(start + caret, vec2(1.5, lines.pitch));
            if rect.intersects(p.clip_rect()) {
                ui.ctx.session.output.lock().unwrap().caret = Some(rect);
                let phase = (time - s.blink).rem_euclid(1.);
                if phase < 0.55 {
                    p.rect_filled(rect, 0, self.ink)
                }
                ui.ctx
                    .request_repaint_after(Duration::from_secs_f64(if phase < 0.55 {
                        0.55 - phase
                    } else {
                        1. - phase
                    }));
            }
        }
        res
    }
}
