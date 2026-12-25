//! Tuck In's retained input state for the GPUI canvas.
//!
//! A frame owns the list of hit regions in paint order. The pointer is captured
//! against the previous completed frame (what the user actually saw), not against
//! whichever control happens to be drawn first on the next pass.
pub use crate::paint::*;
pub use ecolor::Color32;
pub use emath::*;
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[path = "controls.rs"]
mod controls;
pub use controls::*;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Id(u64);
impl Id {
    pub fn new(value: impl Hash) -> Self {
        let mut h = DefaultHasher::new();
        value.hash(&mut h);
        Self(h.finish())
    }
    pub fn with(self, value: impl Hash) -> Self {
        Self::new((self, value))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Modifiers {
    pub ctrl: bool,
    pub command: bool,
    pub shift: bool,
    pub alt: bool,
}
impl Modifiers {
    pub const NONE: Self = Self {
        ctrl: false,
        command: false,
        shift: false,
        alt: false,
    };
    #[cfg(test)]
    pub const SHIFT: Self = Self {
        shift: true,
        ..Self::NONE
    };
    pub const CTRL: Self = Self {
        ctrl: true,
        command: true,
        ..Self::NONE
    };
    pub fn is_none(self) -> bool {
        self == Self::NONE
    }
    fn matches(self, m: Self) -> bool {
        (self.ctrl || self.command) == (m.ctrl || m.command)
            && self.shift == m.shift
            && self.alt == m.alt
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    A,
    C,
    V,
    X,
    Y,
    Z,
    F,
    K,
    N,
    ArrowDown,
    ArrowLeft,
    ArrowRight,
    ArrowUp,
    Backspace,
    Delete,
    Enter,
    Escape,
    F9,
    PageDown,
    PageUp,
    Home,
    End,
    Space,
    Tab,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointerButton {
    Primary,
    Secondary,
}
#[derive(Clone, Debug, Default)]
pub struct DroppedFile {
    pub path: Option<std::path::PathBuf>,
}
pub type HoveredFile = DroppedFile;
#[derive(Clone, Debug)]
pub enum ViewportCommand {
    Close,
    CancelClose,
    MousePassthrough(bool),
    Screenshot,
}
#[derive(Clone, Debug, Default, Copy, PartialEq, Eq)]
pub enum CursorIcon {
    #[default]
    Default,
    PointingHand,
    Text,
    Grab,
    ResizeHorizontal,
    ResizeVertical,
}
#[derive(Clone)]
pub enum Event {
    PointerMoved(Pos2),
    PointerGone,
    PointerButton {
        pos: Pos2,
        button: PointerButton,
        pressed: bool,
        modifiers: Modifiers,
    },
    Key {
        key: Key,
        pressed: bool,
        repeat: bool,
        modifiers: Modifiers,
    },
    Text(String),
    Preedit(String),
    Paste(String),
    Copy,
    Cut,
    Select(Range<usize>),
    Replace {
        range: Range<usize>,
        text: String,
    },
    MouseWheel {
        delta: Vec2,
        modifiers: Modifiers,
    },
    Screenshot {
        image: Arc<ColorImage>,
    },
}
#[derive(Clone)]
pub struct RawInput {
    pub screen_rect: Option<Rect>,
    pub time: Option<f64>,
    pub modifiers: Modifiers,
    pub focused: bool,
    pub close_requested: bool,
    pub pixels_per_point: f32,
    pub events: Vec<Event>,
    pub hovered_files: Vec<HoveredFile>,
    pub dropped_files: Vec<DroppedFile>,
}
impl Default for RawInput {
    fn default() -> Self {
        Self {
            screen_rect: None,
            time: None,
            modifiers: Modifiers::NONE,
            focused: true,
            close_requested: false,
            pixels_per_point: 1.,
            events: vec![],
            hovered_files: vec![],
            dropped_files: vec![],
        }
    }
}
#[derive(Default)]
pub struct FullOutput {
    pub shapes: Vec<ClippedShape>,
    pub commands: Vec<ViewportCommand>,
    pub cursor: CursorIcon,
    pub clipboard: Option<String>,
    pub caret: Option<Rect>,
}

#[derive(Clone, Copy)]
struct Hit {
    id: Id,
    rect: Rect,
    text: bool,
    layer: u8,
}
#[derive(Clone, Copy)]
struct Capture {
    origin: Pos2,
    id: Option<Id>,
    drag: bool,
}
#[derive(Clone, Default)]
pub struct Pointer {
    pos: Option<Pos2>,
    down: [Option<Capture>; 2],
    pressed: [bool; 2],
    released: [bool; 2],
    done: [Option<Capture>; 2],
    last_click: Option<(Id, Pos2, f64)>,
    drag_start: bool,
    double: bool,
    delta: Vec2,
    velocity: Vec2,
    last_move: f64,
}
impl Pointer {
    pub fn interact_pos(&self) -> Option<Pos2> {
        self.pos
    }
    pub fn hover_pos(&self) -> Option<Pos2> {
        self.pos
    }
    pub fn primary_pressed(&self) -> bool {
        self.pressed[0]
    }
    pub fn primary_released(&self) -> bool {
        self.released[0]
    }
    pub fn primary_down(&self) -> bool {
        self.down[0].is_some()
    }
    pub fn any_down(&self) -> bool {
        self.down.iter().any(Option::is_some)
    }
    pub fn any_released(&self) -> bool {
        self.released.iter().any(|x| *x)
    }
    pub fn primary_clicked(&self) -> bool {
        self.button_clicked(PointerButton::Primary)
    }
    pub fn button_clicked(&self, b: PointerButton) -> bool {
        self.done[b as usize].is_some_and(|c| !c.drag)
    }
    pub fn velocity(&self) -> Vec2 {
        self.velocity
    }
    fn start_frame(&mut self, t: f64) {
        self.pressed = [false; 2];
        self.released = [false; 2];
        self.done = [None; 2];
        self.double = false;
        self.drag_start = false;
        self.delta = Vec2::ZERO;
        if t - self.last_move > 0.10 {
            self.velocity = Vec2::ZERO;
        }
    }
    fn motion(&mut self, pos: Pos2, t: f64) {
        if let Some(prev) = self.pos.filter(|p| *p != pos) {
            self.delta += pos - prev;
            self.velocity = self.delta / (t - self.last_move).clamp(0.001, 0.1) as f32;
            self.last_move = t;
        }
        self.pos = Some(pos);
        for (idx, cap) in self.down.iter_mut().enumerate() {
            if let Some(c) = cap {
                if !c.drag && c.origin.distance(pos) > 5. {
                    c.drag = true;
                    self.drag_start |= idx == 0;
                }
            }
        }
    }
    fn press(&mut self, pos: Pos2, b: PointerButton, pressed: bool, id: Option<Id>, t: f64) {
        let idx = b as usize;
        self.motion(pos, t);
        if pressed {
            self.pressed[idx] = true;
            self.down[idx] = Some(Capture {
                origin: pos,
                id,
                drag: false,
            });
            return;
        }
        self.released[idx] = true;
        self.done[idx] = self.down[idx].take();
        if let Some(c) = self.done[idx].filter(|c| !c.drag && idx == 0) {
            if let Some(id) = c.id {
                self.double = self.last_click.is_some_and(|(prev, at, then)| {
                    prev == id && pos.distance(at) <= 5. && t - then < 0.45
                });
                self.last_click = (!self.double).then_some((id, pos, t));
            }
        }
    }
}

#[derive(Default)]
pub struct InputState {
    pub raw: RawInput,
    pub time: f64,
    pub events: Vec<Event>,
    pub modifiers: Modifiers,
    pub pointer: Pointer,
    pub focused: bool,
    scroll: Vec2,
}
impl InputState {
    pub fn key_pressed(&self, k: Key) -> bool {
        self.events
            .iter()
            .any(|e| matches!(e,Event::Key{key,pressed:true,..} if *key==k))
    }
    pub fn consume_key(&mut self, mods: Modifiers, k: Key) -> bool {
        let len = self.events.len();
        self.events.retain(|e|!matches!(e,Event::Key{key,pressed:true,modifiers,..}if *key==k&&mods.matches(*modifiers)));
        self.events.len() != len
    }
    pub fn viewport(&self) -> &Self {
        self
    }
    pub fn close_requested(&self) -> bool {
        self.raw.close_requested
    }
}

#[derive(Default)]
pub struct Memory {
    focus: Option<Id>,
    previous_focus: Option<Id>,
    popup: Option<Id>,
    popup_touched: bool,
    keyboard: Option<Id>,
    activate: Option<Id>,
    scrolls: HashMap<Id, ScrollState>,
    sizes: HashMap<Id, Vec2>,
    switches: HashMap<Id, (f32, f32, f64)>,
    tip: Option<(Id, f64)>,
}
impl Memory {
    pub fn focused(&self) -> Option<Id> {
        self.focus
    }
    pub fn has_focus(&self, id: Id) -> bool {
        self.focus == Some(id)
    }
    pub fn surrender_focus(&mut self, id: Id) {
        if self.has_focus(id) {
            self.focus = None
        }
    }
    pub fn request_focus(&mut self, id: Id) {
        self.focus = Some(id);
        self.keyboard = None
    }
    pub fn any_popup_open(&self) -> bool {
        self.popup.is_some()
    }
    pub fn toggle_popup(&mut self, id: Id) {
        self.popup = (self.popup != Some(id)).then_some(id);
        self.popup_touched = true
    }
    pub fn close_popup(&mut self) {
        self.popup = None
    }
}

#[derive(Default, Clone, Copy)]
struct ScrollState {
    offset: Vec2,
    extent: Vec2,
    viewport: Vec2,
    last_used: u64,
}

#[derive(Default)]
struct FrameState {
    current: Vec<Hit>,
    #[cfg(test)]
    responses: HashMap<Id, Rect>,
    blocked_layer: u8,
    scroll_goal: Option<(Rect, Option<Align>)>,
    tip: Option<(Id, String, Pos2)>,
    overlay: Vec<ClippedShape>,
    last_time: f64,
    frame: u64,
}
impl FrameState {
    fn hit(&self, pos: Pos2) -> Option<Hit> {
        self.current
            .iter()
            .filter(|h| h.layer >= self.blocked_layer && h.rect.contains(pos))
            .max_by_key(|h| h.layer)
            .copied()
    }
}
type Repaint = Arc<dyn Fn(Duration) + Send + Sync>;

struct Session {
    begin: Instant,
    input: Mutex<InputState>,
    memory: Mutex<Memory>,
    frame: Mutex<FrameState>,
    output: Mutex<FullOutput>,
    callback: Mutex<Option<Repaint>>,
    pub(crate) edits: Mutex<controls::EditStore>,
}
impl Default for Session {
    fn default() -> Self {
        Self {
            begin: Instant::now(),
            input: Mutex::default(),
            memory: Mutex::default(),
            frame: Mutex::default(),
            output: Mutex::default(),
            callback: Mutex::default(),
            edits: Mutex::default(),
        }
    }
}
#[derive(Clone, Default)]
pub struct Context {
    session: Arc<Session>,
    pub(crate) shapes: Arc<Mutex<Vec<ClippedShape>>>,
}
impl Context {
    pub fn input<R>(&self, f: impl FnOnce(&InputState) -> R) -> R {
        f(&self.session.input.lock().unwrap())
    }
    pub fn input_mut<R>(&self, f: impl FnOnce(&mut InputState) -> R) -> R {
        f(&mut self.session.input.lock().unwrap())
    }
    pub fn memory<R>(&self, f: impl FnOnce(&Memory) -> R) -> R {
        f(&self.session.memory.lock().unwrap())
    }
    pub fn memory_mut<R>(&self, f: impl FnOnce(&mut Memory) -> R) -> R {
        f(&mut self.session.memory.lock().unwrap())
    }
    pub fn set_repaint_callback(&self, cb: impl Fn(Duration) + Send + Sync + 'static) {
        *self.session.callback.lock().unwrap() = Some(Arc::new(cb))
    }
    pub fn request_repaint(&self) {
        self.request_repaint_after(Duration::ZERO)
    }
    pub fn request_repaint_after(&self, delay: Duration) {
        let cb = self.session.callback.lock().unwrap().clone();
        if let Some(cb) = cb {
            cb(delay)
        }
    }
    pub fn screen_rect(&self) -> Rect {
        self.input(|i| {
            i.raw
                .screen_rect
                .unwrap_or(Rect::from_min_size(Pos2::ZERO, vec2(800., 650.)))
        })
    }
    pub fn pixels_per_point(&self) -> f32 {
        self.input(|i| i.raw.pixels_per_point.max(0.01))
    }
    pub fn is_using_pointer(&self) -> bool {
        self.input(|i| i.pointer.down.iter().flatten().any(|c| c.id.is_some()))
    }
    pub fn wants_keyboard_input(&self) -> bool {
        self.memory(|m| m.focus.is_some())
    }
    pub fn send_viewport_cmd(&self, v: ViewportCommand) {
        self.session.output.lock().unwrap().commands.push(v)
    }
    pub fn copy_text(&self, text: String) {
        self.session.output.lock().unwrap().clipboard = Some(text)
    }
    pub fn set_cursor_icon(&self, c: CursorIcon) {
        self.session.output.lock().unwrap().cursor = c
    }
    #[cfg(test)]
    pub fn read_response(&self, id: Id) -> Option<Response> {
        let rect = self
            .session
            .frame
            .lock()
            .unwrap()
            .responses
            .get(&id)
            .copied()?;
        Some(Response::passive(self, id, rect))
    }
    pub fn animate_bool_with_time(&self, id: Id, on: bool, duration: f32) -> f32 {
        let time = self.input(|i| i.time);
        let dest = if on { 1. } else { 0. };
        if crate::theme::reduced() {
            self.memory_mut(|m| m.switches.remove(&id));
            return dest;
        }
        let value = self.memory_mut(|m| {
            let state = m.switches.entry(id).or_insert((dest, dest, time));
            let u = (((time - state.2) as f32) / duration.max(0.001)).clamp(0., 1.);
            let v = emath::lerp(
                state.0..=state.1,
                crate::motion::bezier(u, 0.23, 1., 0.32, 1.),
            );
            if state.1 != dest {
                *state = (v, dest, time)
            }
            v
        });
        if (value - dest).abs() > 0.001 {
            self.request_repaint()
        }
        value
    }
    fn frame_start(&self, mut raw: RawInput) {
        let time = raw
            .time
            .unwrap_or_else(|| self.session.begin.elapsed().as_secs_f64());
        let mut input = self.session.input.lock().unwrap();
        let mut frame = self.session.frame.lock().unwrap();
        let mut memory = self.session.memory.lock().unwrap();
        memory.previous_focus = memory.focus;
        memory.activate = None;
        memory.popup_touched = false;
        input.pointer.start_frame(time);
        input.scroll = Vec2::ZERO;
        input.time = time;
        input.focused = raw.focused;
        input.modifiers = raw.modifiers;
        let events = std::mem::take(&mut raw.events);
        for e in &events {
            match e {
                Event::PointerMoved(p) => input.pointer.motion(*p, time),
                Event::PointerGone => input.pointer.pos = None,
                Event::PointerButton {
                    pos,
                    button,
                    pressed,
                    modifiers,
                } => {
                    let h = frame.hit(*pos);
                    input
                        .pointer
                        .press(*pos, *button, *pressed, h.map(|x| x.id), time);
                    input.modifiers = *modifiers;
                    if *pressed {
                        memory.keyboard = None;
                        if !h.is_some_and(|x| x.text && Some(x.id) == memory.focus) {
                            memory.focus = None
                        }
                    }
                }
                Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } => {
                    input.modifiers = *modifiers;
                    match key {
                        Key::Tab => {
                            let mut seen = HashSet::new();
                            let order = frame
                                .current
                                .iter()
                                .filter(|v| v.layer >= frame.blocked_layer && seen.insert(v.id))
                                .collect::<Vec<_>>();
                            if !order.is_empty() {
                                let from = order
                                    .iter()
                                    .position(|h| Some(h.id) == memory.focus.or(memory.keyboard));
                                let i = if modifiers.shift {
                                    (from.unwrap_or(0) + order.len() - 1) % order.len()
                                } else {
                                    from.map_or(0, |i| (i + 1) % order.len())
                                };
                                let next = order[i];
                                memory.keyboard = (!next.text).then_some(next.id);
                                memory.focus = next.text.then_some(next.id);
                            }
                        }
                        Key::Space | Key::Enter if memory.focus.is_none() => {
                            memory.activate = memory.keyboard
                        }
                        _ => {}
                    }
                }
                Event::MouseWheel {
                    delta, modifiers, ..
                } => {
                    input.scroll += if modifiers.shift && delta.x == 0. {
                        vec2(delta.y, 0.)
                    } else {
                        *delta
                    }
                }
                _ => {}
            }
        }
        input.events = events;
        input.raw = raw;
        frame.current.clear();
        #[cfg(test)]
        frame.responses.clear();
        frame.scroll_goal = None;
        frame.blocked_layer = 0;
        frame.tip = None;
        frame.frame = frame.frame.wrapping_add(1);
        frame.last_time = time;
    }
    pub fn run(&self, raw: RawInput, build: impl FnOnce(&Context)) -> FullOutput {
        self.frame_start(raw);
        build(self);
        let (tip, mut overlay) = {
            let mut s = self.session.frame.lock().unwrap();
            let mut memory = self.session.memory.lock().unwrap();
            if let Some(focus) = memory.focus {
                if !s
                    .current
                    .iter()
                    .any(|h| h.id == focus && h.text && h.layer >= s.blocked_layer)
                {
                    memory.focus = None
                }
            }
            if memory.keyboard.is_some_and(|id| {
                !s.current
                    .iter()
                    .any(|h| h.id == id && h.layer >= s.blocked_layer)
            }) {
                memory.keyboard = None
            }
            if !memory.popup_touched {
                memory.close_popup()
            }
            if s.frame.is_multiple_of(256) {
                memory.scrolls.retain(|_, v| s.frame - v.last_used < 512)
            }
            let tip = s.tip.take().and_then(|(id, text, at)| {
                if !memory.tip.is_some_and(|(i, _)| i == id) {
                    memory.tip = Some((id, s.last_time))
                }
                let since = s.last_time - memory.tip?.1;
                Some((text, at, since))
            });
            if tip.is_none() {
                memory.tip = None
            }
            (tip, std::mem::take(&mut s.overlay))
        };
        self.shapes.lock().unwrap().append(&mut overlay);
        if let Some((text, pos, dwell)) = tip {
            if dwell < 0.55 {
                self.request_repaint_after(Duration::from_secs_f64(0.55 - dwell))
            } else if !self.is_using_pointer() {
                let bounds = self.screen_rect();
                let p = Painter::new(self.clone(), bounds);
                let g = p.layout(
                    text,
                    FontId::proportional(12.),
                    Color32::from_gray(235),
                    320.,
                );
                let size = g.size() + vec2(18., 12.);
                let origin = (pos + vec2(12., 19.))
                    .min(bounds.max - size)
                    .max(bounds.min);
                p.rect_filled(Rect::from_min_size(origin, size), 7, Color32::from_gray(43));
                p.galley(origin + vec2(9., 6.), g, Color32::from_gray(235));
            }
        }
        let mut result = std::mem::take(&mut *self.session.output.lock().unwrap());
        result.shapes = std::mem::take(&mut *self.shapes.lock().unwrap());
        result
    }
}

#[derive(Clone, Copy, Default)]
pub struct Sense {
    active: bool,
    drag: bool,
    text: bool,
}
impl Sense {
    pub fn hover() -> Self {
        Self::default()
    }
    pub fn click() -> Self {
        Self {
            active: true,
            ..Self::default()
        }
    }
    pub fn click_and_drag() -> Self {
        Self {
            active: true,
            drag: true,
            text: false,
        }
    }
    pub fn drag() -> Self {
        Self::click_and_drag()
    }
}

#[derive(Clone)]
pub struct Response {
    pub ctx: Context,
    pub id: Id,
    pub rect: Rect,
    pub interact_rect: Rect,
    enabled: bool,
    contains: bool,
    pressed: bool,
    click: bool,
    key: bool,
    secondary: bool,
    double: bool,
    drag_start: bool,
    drag_stop: bool,
    drag: bool,
    changed: bool,
}
impl Response {
    fn passive(ctx: &Context, id: Id, rect: Rect) -> Self {
        Self {
            ctx: ctx.clone(),
            id,
            rect,
            interact_rect: rect,
            enabled: true,
            contains: false,
            pressed: false,
            click: false,
            key: false,
            secondary: false,
            double: false,
            drag_start: false,
            drag_stop: false,
            drag: false,
            changed: false,
        }
    }
    pub fn enabled(&self) -> bool {
        self.enabled
    }
    pub fn hovered(&self) -> bool {
        self.enabled && self.contains
    }
    pub fn contains_pointer(&self) -> bool {
        self.contains
    }
    pub fn clicked(&self) -> bool {
        self.key || self.click
    }
    pub fn clicked_by(&self, b: PointerButton) -> bool {
        match b {
            PointerButton::Primary => self.click,
            PointerButton::Secondary => self.secondary,
        }
    }
    pub fn secondary_clicked(&self) -> bool {
        self.secondary
    }
    pub fn double_clicked(&self) -> bool {
        self.double
    }
    pub fn is_pointer_button_down_on(&self) -> bool {
        self.pressed
    }
    pub fn interact_pointer_pos(&self) -> Option<Pos2> {
        if self.pressed || self.click || self.secondary || self.drag_stop {
            self.ctx.input(|i| i.pointer.pos)
        } else {
            None
        }
    }
    pub fn clicked_elsewhere(&self) -> bool {
        self.ctx.input(|i| {
            i.pointer.done.iter().flatten().any(|c| !c.drag)
                && i.pointer.pos.is_some_and(|p| !self.rect.contains(p))
        })
    }
    pub fn dragged(&self) -> bool {
        self.drag
    }
    pub fn drag_stopped(&self) -> bool {
        self.drag_stop
    }
    pub fn drag_started(&self) -> bool {
        self.drag_start
    }
    pub fn drag_delta(&self) -> Vec2 {
        if self.drag {
            self.ctx.input(|i| i.pointer.delta)
        } else {
            Vec2::ZERO
        }
    }
    pub fn on_hover_cursor(self, c: CursorIcon) -> Self {
        if self.hovered() {
            self.ctx.set_cursor_icon(c)
        }
        self
    }
    pub fn on_hover_text(self, text: impl ToString) -> Self {
        if self.hovered() {
            if let Some(pos) = self.ctx.input(|i| i.pointer.hover_pos()) {
                self.ctx.session.frame.lock().unwrap().tip = Some((self.id, text.to_string(), pos));
            }
        }
        self
    }
    pub fn changed(&self) -> bool {
        self.changed
    }
    pub fn request_focus(&self) {
        if self.enabled {
            self.ctx.memory_mut(|m| m.request_focus(self.id));
            self.ctx.request_repaint()
        }
    }
    pub fn surrender_focus(&self) {
        self.ctx.memory_mut(|m| m.surrender_focus(self.id))
    }
    pub fn has_focus(&self) -> bool {
        self.ctx.memory(|m| m.has_focus(self.id))
    }
    pub fn gained_focus(&self) -> bool {
        self.ctx
            .memory(|m| m.previous_focus != Some(self.id) && m.has_focus(self.id))
    }
    pub fn lost_focus(&self) -> bool {
        self.ctx
            .memory(|m| m.previous_focus == Some(self.id) && !m.has_focus(self.id))
    }
    pub fn scroll_to_me(&self, align: Option<Align>) {
        self.ctx.session.frame.lock().unwrap().scroll_goal = Some((self.rect, align))
    }
}

#[derive(Clone, Copy, Default)]
pub enum Layout {
    #[default]
    Column,
    Row,
    Reverse,
}
impl Layout {
    pub fn top_down(_: Align) -> Self {
        Self::Column
    }
    pub fn right_to_left(_: Align) -> Self {
        Self::Reverse
    }
}
#[derive(Default)]
pub struct UiBuilder {
    rect: Option<Rect>,
    id: Option<Id>,
    layout: Layout,
}
impl UiBuilder {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn max_rect(mut self, rect: Rect) -> Self {
        self.rect = Some(rect);
        self
    }
    pub fn id_salt(mut self, salt: impl Hash) -> Self {
        self.id = Some(Id::new(salt));
        self
    }
    pub fn layout(mut self, l: Layout) -> Self {
        self.layout = l;
        self
    }
}
#[derive(Clone)]
pub struct ScrollStyle {
    pub floating: bool,
    pub bar_inner_margin: f32,
    pub bar_outer_margin: f32,
    pub bar_width: f32,
}
#[derive(Clone)]
pub struct Spacing {
    pub item_spacing: Vec2,
    pub scroll: ScrollStyle,
}
impl Default for Spacing {
    fn default() -> Self {
        Self {
            item_spacing: vec2(8., 6.),
            scroll: ScrollStyle {
                floating: true,
                bar_inner_margin: 0.,
                bar_outer_margin: 1.,
                bar_width: 5.,
            },
        }
    }
}

pub struct Ui {
    ctx: Context,
    id: Id,
    p: Painter,
    enabled: bool,
    layer: u8,
    layout: Layout,
    max: Rect,
    extent: Rect,
    pos: Pos2,
    spacing: Spacing,
    seq: u64,
}
impl Ui {
    fn base(ctx: &Context, id: Id, bounds: Rect, layer: u8) -> Self {
        Self {
            ctx: ctx.clone(),
            id,
            p: Painter::new(ctx.clone(), bounds),
            enabled: true,
            layer,
            layout: Layout::Column,
            max: bounds,
            extent: Rect::from_min_size(bounds.min, Vec2::ZERO),
            pos: bounds.min,
            spacing: Spacing::default(),
            seq: 0,
        }
    }
    pub fn new_child(&self, b: UiBuilder) -> Self {
        let bounds = b.rect.unwrap_or_else(|| self.remaining());
        let mut ui = Self::base(&self.ctx, self.id.with(b.id), bounds, self.layer);
        ui.p = self.p.with_clip_rect(bounds.intersect(self.clip_rect()));
        ui.enabled = self.enabled;
        ui.spacing = self.spacing.clone();
        ui.layout = b.layout;
        if matches!(b.layout, Layout::Reverse) {
            ui.pos = bounds.right_top();
            ui.extent = Rect::from_min_size(ui.pos, Vec2::ZERO)
        }
        ui
    }
    pub fn id(&self) -> Id {
        self.id
    }
    pub fn make_persistent_id(&self, salt: impl Hash) -> Id {
        self.id.with(salt)
    }
    fn next_id(&mut self) -> Id {
        self.seq += 1;
        self.id.with(("item", self.seq))
    }
    pub fn ctx(&self) -> &Context {
        &self.ctx
    }
    pub fn input<R>(&self, f: impl FnOnce(&InputState) -> R) -> R {
        self.ctx.input(f)
    }
    pub fn input_mut<R>(&self, f: impl FnOnce(&mut InputState) -> R) -> R {
        self.ctx.input_mut(f)
    }
    pub fn memory<R>(&self, f: impl FnOnce(&Memory) -> R) -> R {
        self.ctx.memory(f)
    }
    pub fn memory_mut<R>(&self, f: impl FnOnce(&mut Memory) -> R) -> R {
        self.ctx.memory_mut(f)
    }
    pub fn painter(&self) -> &Painter {
        &self.p
    }
    pub fn style(&self) -> &Spacing {
        &self.spacing
    }
    pub fn spacing_mut(&mut self) -> &mut Spacing {
        &mut self.spacing
    }
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }
    pub fn disable(&mut self) {
        self.enabled = false
    }
    pub fn set_opacity(&mut self, v: f32) {
        self.p.set_opacity(v)
    }
    pub fn clip_rect(&self) -> Rect {
        self.p.clip_rect()
    }
    pub fn set_clip_rect(&mut self, r: Rect) {
        self.p.set_clip_rect(r)
    }
    pub fn max_rect(&self) -> Rect {
        self.max
    }
    pub fn min_rect(&self) -> Rect {
        self.extent
    }
    pub fn available_width(&self) -> f32 {
        self.remaining().width().max(0.)
    }
    fn remaining(&self) -> Rect {
        if matches!(self.layout, Layout::Reverse) {
            Rect::from_min_max(self.max.left_top(), pos2(self.pos.x, self.max.bottom()))
        } else {
            Rect::from_min_max(self.pos, self.max.max)
        }
    }
    pub fn set_width(&mut self, w: f32) {
        self.set_max_width(w);
        self.set_min_width(w)
    }
    pub fn set_max_width(&mut self, w: f32) {
        self.max.max.x = self.max.min.x + w
    }
    pub fn set_min_width(&mut self, w: f32) {
        let x = self.max.left() + w;
        self.extent.max.x = self.extent.max.x.max(x);
        self.max.max.x = self.max.max.x.max(x)
    }
    pub fn set_min_height(&mut self, h: f32) {
        let y = self.max.top() + h;
        self.extent.max.y = self.extent.max.y.max(y);
        self.max.max.y = self.max.max.y.max(y)
    }
    pub fn is_rect_visible(&self, r: Rect) -> bool {
        self.clip_rect().intersects(r)
    }
    pub fn rect_contains_pointer(&self, r: Rect) -> bool {
        self.enabled
            && self.input(|i| {
                i.pointer
                    .pos
                    .is_some_and(|p| self.clip_rect().contains(p) && r.contains(p))
            })
    }
    pub fn interact(&self, r: Rect, id: Id, sense: Sense) -> Response {
        let mut res = Response::passive(&self.ctx, id, r);
        let clip = r.intersect(self.clip_rect());
        res.interact_rect = clip;
        res.enabled = self.enabled;
        {
            let mut state = self.ctx.session.frame.lock().unwrap();
            #[cfg(test)]
            state.responses.insert(id, r);
            if self.enabled && sense.active && clip.is_positive() {
                state.current.push(Hit {
                    id,
                    rect: clip,
                    text: sense.text,
                    layer: self.layer,
                })
            }
        }
        if !self.enabled || !clip.is_positive() {
            return res;
        }
        self.input_mut(|i| {
            let p = &mut i.pointer;
            res.contains = p.pos.is_some_and(|v| clip.contains(v));
            if !sense.active {
                return;
            }
            for c in p.down.iter_mut().chain(&mut p.done).flatten() {
                if c.id.is_none() && clip.contains(c.origin) {
                    c.id = Some(id)
                }
            }
            let mine = |c: &Capture| c.id == Some(id);
            let done = p.done[0].filter(mine);
            let held = p.down[0].filter(mine);
            res.pressed = held.is_some();
            res.click = res.contains && done.is_some_and(|c| !c.drag);
            res.double = res.click && p.double;
            res.secondary = res.contains && p.done[1].filter(mine).is_some_and(|c| !c.drag);
            res.drag = sense.drag && held.is_some_and(|c| c.drag);
            res.drag_start = res.drag && p.drag_start;
            res.drag_stop = sense.drag && done.is_some_and(|c| c.drag);
        });
        if sense.active && !sense.text {
            let (focus, activate) =
                self.memory(|m| (m.keyboard == Some(id), m.activate == Some(id)));
            res.key = activate;
            if focus {
                self.p.rect_stroke(
                    r,
                    5,
                    Stroke::new(2., Color32::from_rgb(45, 115, 232)),
                    StrokeKind::Inside,
                );
            }
        }
        res
    }
    pub fn scroll_to_rect(&self, r: Rect, align: Option<Align>) {
        self.ctx.session.frame.lock().unwrap().scroll_goal = Some((r, align))
    }
    pub fn add_space(&mut self, amount: f32) {
        match self.layout {
            Layout::Column => self.pos.y += amount,
            Layout::Row => self.pos.x += amount,
            Layout::Reverse => self.pos.x -= amount,
        }
        self.extent.extend_with(self.pos)
    }
    pub fn allocate_space(&mut self, size: Vec2) -> (Id, Rect) {
        let r = if matches!(self.layout, Layout::Reverse) {
            Rect::from_min_size(self.pos - vec2(size.x, 0.), size)
        } else {
            Rect::from_min_size(self.pos, size)
        };
        self.extent = self.extent.union(r);
        match self.layout {
            Layout::Column => self.pos.y = r.bottom() + self.spacing.item_spacing.y,
            Layout::Row => self.pos.x = r.right() + self.spacing.item_spacing.x,
            Layout::Reverse => self.pos.x = r.left() - self.spacing.item_spacing.x,
        }
        (self.next_id(), r)
    }
    pub fn allocate_exact_size(&mut self, size: Vec2, sense: Sense) -> (Rect, Response) {
        let (id, r) = self.allocate_space(size);
        (r, self.interact(r, id, sense))
    }
    pub fn with_layout<R>(
        &mut self,
        l: Layout,
        body: impl FnOnce(&mut Ui) -> R,
    ) -> InnerResponse<R> {
        let salt = self.next_id();
        let mut child = self.new_child(UiBuilder::new().id_salt(salt).layout(l));
        let inner = body(&mut child);
        let (id, r) = self.allocate_space(child.extent.size());
        InnerResponse {
            inner,
            response: Response::passive(&self.ctx, id, r),
        }
    }
    pub fn horizontal<R>(&mut self, body: impl FnOnce(&mut Ui) -> R) -> InnerResponse<R> {
        self.with_layout(Layout::Row, body)
    }
}
pub struct InnerResponse<R> {
    pub inner: R,
    pub response: Response,
}
#[cfg(test)]
mod tests {
    use super::*;

    fn mouse(p: Pos2, down: bool) -> Event {
        Event::PointerButton {
            pos: p,
            button: PointerButton::Primary,
            pressed: down,
            modifiers: Modifiers::NONE,
        }
    }
    fn key(key: Key, modifiers: Modifiers) -> Event {
        Event::Key {
            key,
            pressed: true,
            repeat: false,
            modifiers,
        }
    }
    fn input(events: Vec<Event>) -> RawInput {
        RawInput {
            events,
            ..Default::default()
        }
    }

    #[test]
    fn overlapping_buttons_receive_only_one_click_when_events_are_coalesced() {
        let ctx = Context::default();
        let point = pos2(14., 10.);
        let draw = |events| {
            let mut clicks = [false; 2];
            ctx.run(input(events), |ctx| {
                CentralPanel::default().show(ctx, |ui| {
                    let card = Rect::from_min_size(Pos2::ZERO, vec2(120., 65.));
                    let button = Rect::from_min_size(Pos2::ZERO, vec2(32., 20.));
                    clicks[0] = ui.interact(card, Id::new("card"), Sense::click()).clicked();
                    clicks[1] = ui
                        .interact(button, Id::new("action"), Sense::click())
                        .clicked();
                });
            });
            clicks
        };
        assert_eq!(draw(vec![]), [false, false]);
        assert_eq!(
            draw(vec![mouse(point, true), mouse(point, false)]),
            [false, true]
        );
        assert_eq!(draw(vec![]), [false, false]);
    }

    #[test]
    fn mouse_capture_survives_crossing_another_widget_without_registering_a_click() {
        let ctx = Context::default();
        let draw = |events| {
            let mut status = [false; 4];
            ctx.run(input(events), |ctx| {
                CentralPanel::default().show(ctx, |ui| {
                    let (_, source) =
                        ui.allocate_exact_size(vec2(120., 40.), Sense::click_and_drag());
                    let (_, dest) =
                        ui.allocate_exact_size(vec2(120., 40.), Sense::click_and_drag());
                    status = [
                        source.drag_started(),
                        source.drag_stopped(),
                        source.clicked(),
                        dest.clicked(),
                    ];
                });
            });
            status
        };
        draw(vec![]);
        draw(vec![mouse(pos2(5., 5.), true)]);
        let to = pos2(24., 60.);
        assert_eq!(
            draw(vec![Event::PointerMoved(to)]),
            [true, false, false, false]
        );
        assert_eq!(draw(vec![mouse(to, false)]), [false, true, false, false]);
    }

    #[test]
    fn active_composition_has_an_ime_caret_and_does_not_mutate_the_note_before_commit() {
        let ctx = Context::default();
        let id = Id::new("note");
        let mut note = String::from("A甲🔖B");
        let run = |events, note: &mut String| {
            ctx.run(input(events), |ctx| {
                CentralPanel::default().show(ctx, |ui| {
                    ui.add(TextEdit::multiline(note).id(id).char_limit(6));
                });
            })
        };
        ctx.memory_mut(|m| m.request_focus(id));
        let out = run(
            vec![Event::Select(1..8), Event::Preedit("pin".into())],
            &mut note,
        );
        assert!(out.caret.is_some());
        assert_eq!(note, "A甲🔖B");
        assert_eq!(ctx.text_state(), Some((note.clone(), 1..8)));
        run(vec![Event::Text("拼".into())], &mut note);
        assert_eq!(note, "A拼B");
        run(
            vec![Event::Replace {
                range: 2..4,
                text: "纸".into(),
            }],
            &mut note,
        );
        assert_eq!(note, "A纸B");
        run(vec![key(Key::Z, Modifiers::CTRL)], &mut note);
        assert_eq!(note, "A拼B");
        let copy = run(vec![key(Key::A, Modifiers::CTRL), Event::Cut], &mut note);
        assert_eq!(copy.clipboard.as_deref(), Some("A拼B"));
        assert!(note.is_empty());
        run(vec![Event::Paste("一二三四五六七八".into())], &mut note);
        assert_eq!(note, "一二三四五六");
    }

    #[test]
    fn enter_submits_a_single_line_but_inserts_a_newline_in_a_note() {
        let ctx = Context::default();
        let mut value = String::new();
        let id = Id::new("field");
        ctx.memory_mut(|m| m.request_focus(id));
        ctx.run(
            input(vec![
                Event::Text("收纳".into()),
                key(Key::Enter, Modifiers::NONE),
            ]),
            |ctx| {
                CentralPanel::default().show(ctx, |ui| {
                    let response = ui.add(TextEdit::singleline(&mut value).id(id));
                    assert!(response.changed() && response.lost_focus());
                    assert!(ui.input(|i| i.key_pressed(Key::Enter)));
                });
            },
        );
        assert_eq!(value, "收纳");
        ctx.memory_mut(|m| m.request_focus(id));
        ctx.run(
            input(vec![
                key(Key::Enter, Modifiers::NONE),
                Event::Text("明天".into()),
            ]),
            |ctx| {
                CentralPanel::default().show(ctx, |ui| {
                    let response = ui.add(TextEdit::multiline(&mut value).id(id));
                    assert!(response.has_focus());
                });
            },
        );
        assert_eq!(value, "收纳\n明天");
    }

    #[test]
    fn virtual_rows_skip_offscreen_records_and_keep_the_last_row_reachable() {
        let ctx = Context::default();
        let draw = |events| {
            let mut visible = 0..0;
            ctx.run(input(events), |ctx| {
                CentralPanel::default().show(ctx, |ui| {
                    ScrollArea::vertical()
                        .id_salt("rows")
                        .max_height(60.)
                        .show_rows(ui, 24., 500, |_, range| visible = range);
                });
            });
            visible
        };
        assert_eq!(draw(vec![]), 0..3);
        let wheel = |y| {
            vec![
                Event::PointerMoved(pos2(5., 5.)),
                Event::MouseWheel {
                    delta: vec2(0., y),
                    modifiers: Modifiers::NONE,
                },
            ]
        };
        assert_eq!(draw(wheel(-90.)), 3..6);
        assert_eq!(draw(wheel(-99999.)).end, 500);
        assert_eq!(draw(wheel(99999.)).start, 0);
    }
}
#[derive(Default)]
pub struct CentralPanel {
    frame: Frame,
}
impl CentralPanel {
    pub fn frame(mut self, frame: Frame) -> Self {
        self.frame = frame;
        self
    }
    pub fn show<R>(self, ctx: &Context, body: impl FnOnce(&mut Ui) -> R) -> InnerResponse<R> {
        let mut ui = Ui::base(ctx, Id::new("main"), ctx.screen_rect(), 0);
        self.frame.show(&mut ui, body)
    }
}
