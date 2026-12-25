//! One GPUI surface owns the Win32 overlay. The business layer never borrows a Window.
use crate::{paint, scene as ui, App as Desktop};
use gpui::{
    canvas, div, point, prelude::*, px, size, Bounds, Context, ElementInputHandler,
    EntityInputHandler, ExternalPaths, FocusHandle, Pixels, Point, UTF16Selection, Window,
    WindowBackgroundAppearance, WindowBounds, WindowKind, WindowOptions,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::{
    ops::Range,
    sync::{Arc, Mutex},
    time::Instant,
};

struct Host {
    app: Desktop,
    ui: ui::Context,
    events: Vec<ui::Event>,
    hovered: Vec<ui::HoveredFile>,
    dropped: Vec<ui::DroppedFile>,
    drop_point: Option<ui::Pos2>,
    close: bool,
    capture: bool,
    focus: FocusHandle,
    caret: Option<ui::Rect>,
    marked: String,
    started: Instant,
}
pub fn run(
    initialize: impl FnOnce(isize, &ui::Context) -> Desktop + 'static,
) -> std::io::Result<()> {
    gpui_platform::application().run(move |cx| {
        let work = crate::platform::monitor(false);
        let bounds = Bounds::new(
            point(px(work.left as f32), px(work.top as f32)),
            size(
                px((work.right - work.left) as f32),
                px((work.bottom - work.top) as f32),
            ),
        );
        let opts = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: None,
            kind: WindowKind::PopUp,
            focus: false,
            window_background: WindowBackgroundAppearance::Transparent,
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            ..Default::default()
        };
        cx.open_window(opts, move |window, cx| {
            let RawWindowHandle::Win32(h) =
                window.window_handle().expect("Windows desktop").as_raw()
            else {
                unreachable!()
            };
            window.set_window_title("Tuck In");
            let handle = cx.new(|cx| {
                let ui = ui::Context::default();
                schedule(&ui, cx);
                let app = initialize(h.hwnd.get(), &ui);
                let focus = cx.focus_handle();
                window.focus(&focus, cx);
                Host {
                    app,
                    ui,
                    focus,
                    close: false,
                    capture: false,
                    caret: None,
                    marked: String::new(),
                    started: Instant::now(),
                    events: vec![],
                    hovered: vec![],
                    dropped: vec![],
                    drop_point: None,
                }
            });
            let weak = handle.downgrade();
            window.on_window_should_close(cx, move |_, cx| {
                let _ = weak.update(cx, |host, cx| {
                    host.close = true;
                    cx.notify()
                });
                false
            });
            handle
        })
        .detach_and_log_err(cx);
    });
    Ok(())
}

// Coalesce delayed wakeups. Only a newly earlier deadline interrupts the timer.
fn schedule(ui: &ui::Context, cx: &mut Context<Host>) {
    let deadline = Arc::new(Mutex::new(None::<Instant>));
    let pending = deadline.clone();
    let (tx, rx) = async_channel::bounded(1);
    ui.set_repaint_callback(move |delay| {
        if let Some(at) = Instant::now().checked_add(delay) {
            let mut guard = pending.lock().unwrap();
            if guard.is_none_or(|old| at < old) {
                *guard = Some(at);
                let _ = tx.try_send(());
            }
        }
    });
    cx.spawn(async move |this, cx| {
        while rx.recv().await.is_ok() {
            loop {
                let due = *deadline.lock().unwrap();
                let Some(at) = due else { break };
                let wait = at.saturating_duration_since(Instant::now());
                if !wait.is_zero() {
                    let timer = cx.background_executor().timer(wait);
                    if futures_lite::future::race(
                        async {
                            timer.await;
                            false
                        },
                        async { rx.recv().await.is_ok() },
                    )
                    .await
                    {
                        continue;
                    }
                }
                *deadline.lock().unwrap() = None;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    return;
                }
                break;
            }
        }
    })
    .detach()
}

fn pos(p: Point<Pixels>) -> ui::Pos2 {
    ui::pos2(p.x.into(), p.y.into())
}
fn mods(m: gpui::Modifiers) -> ui::Modifiers {
    ui::Modifiers {
        shift: m.shift,
        alt: m.alt,
        ctrl: m.control,
        command: m.control,
    }
}
fn key(name: &str) -> Option<ui::Key> {
    use ui::Key::*;
    Some(match name {
        "left" => ArrowLeft,
        "right" => ArrowRight,
        "up" => ArrowUp,
        "down" => ArrowDown,
        "enter" | "return" => Enter,
        "escape" => Escape,
        "space" | " " => Space,
        "pageup" => PageUp,
        "pagedown" => PageDown,
        "backspace" => Backspace,
        "delete" => Delete,
        "tab" => Tab,
        "home" => Home,
        "end" => End,
        "f9" => F9,
        "c" => C,
        "a" => A,
        "v" => V,
        "x" => X,
        "y" => Y,
        "z" => Z,
        "f" => F,
        "n" => N,
        "k" => K,
        _ => return None,
    })
}
fn mouse(b: gpui::MouseButton) -> Option<ui::PointerButton> {
    match b {
        gpui::MouseButton::Left => Some(ui::PointerButton::Primary),
        gpui::MouseButton::Right => Some(ui::PointerButton::Secondary),
        _ => None,
    }
}
impl Host {
    fn emit(&mut self, event: ui::Event, cx: &mut Context<Self>) {
        self.events.push(event);
        cx.notify()
    }
    fn keyboard(
        &mut self,
        k: &gpui::Keystroke,
        pressed: bool,
        repeat: bool,
        cx: &mut Context<Self>,
    ) {
        let modifiers = mods(k.modifiers);
        let Some(key) = key(&k.key.to_ascii_lowercase()) else {
            return;
        };
        if pressed && modifiers.command && !modifiers.alt && self.ui.wants_keyboard_input() {
            match key {
                ui::Key::C => return self.emit(ui::Event::Copy, cx),
                ui::Key::X => return self.emit(ui::Event::Cut, cx),
                ui::Key::V => {
                    if let Some(text) = cx.read_from_clipboard().and_then(|clip| clip.text()) {
                        self.emit(ui::Event::Paste(text), cx);
                    }
                    return;
                }
                _ => {}
            }
        }
        if self.marked.is_empty() {
            self.emit(
                ui::Event::Key {
                    key,
                    pressed,
                    repeat,
                    modifiers,
                },
                cx,
            );
        }
    }
    fn pointer(
        &mut self,
        p: Point<Pixels>,
        b: gpui::MouseButton,
        pressed: bool,
        m: gpui::Modifiers,
        cx: &mut Context<Self>,
    ) {
        if let Some(button) = mouse(b) {
            self.emit(
                ui::Event::PointerButton {
                    pos: pos(p),
                    button,
                    pressed,
                    modifiers: mods(m),
                },
                cx,
            )
        }
    }
    fn output(&mut self, window: &mut Window, cx: &mut Context<Self>) -> ui::FullOutput {
        paint::begin_frame(window);
        if std::mem::take(&mut self.capture) {
            let frame = window.render_to_image().expect("GPUI render capture");
            let data = ui::ColorImage::from_rgba_premultiplied(
                [frame.width() as _, frame.height() as _],
                frame.as_raw(),
            );
            self.events.push(ui::Event::Screenshot {
                image: Arc::new(data),
            });
        }
        let bounds = window.viewport_size();
        let screen = ui::Rect::from_min_size(
            ui::Pos2::ZERO,
            ui::vec2(bounds.width.into(), bounds.height.into()),
        );
        let mut raw = ui::RawInput {
            screen_rect: Some(screen),
            time: Some(self.started.elapsed().as_secs_f64()),
            focused: window.is_window_active(),
            close_requested: self.close,
            modifiers: mods(window.modifiers()),
            pixels_per_point: window.scale_factor(),
            events: std::mem::take(&mut self.events),
            hovered_files: self.hovered.clone(),
            dropped_files: std::mem::take(&mut self.dropped),
        };
        // WM_MOUSELEAVE isn't a GPUI MouseExitEvent on Windows. Reconcile the
        // last point when Windows stops delivering events to the pass-through overlay.
        if self.app.shot.is_none()
            && !raw.events.iter().any(|e| {
                matches!(
                    e,
                    ui::Event::PointerButton { .. } | ui::Event::PointerMoved(_)
                )
            })
        {
            // A desktop without global cursor access still delivers window-local events.
            if let Some(p) = crate::platform::try_cursor() {
                let at = ui::pos2(
                    (p.x - self.app.work.left) as f32,
                    (p.y - self.app.work.top) as f32,
                ) / window.scale_factor();
                let (prev, down) = self
                    .ui
                    .input(|i| (i.pointer.hover_pos(), i.pointer.any_down()));
                if screen.contains(at) || down {
                    if prev != Some(at) {
                        raw.events.push(ui::Event::PointerMoved(at))
                    }
                } else if prev.is_some() {
                    raw.events.push(ui::Event::PointerGone)
                }
            }
        }
        // A cursor move queued after OLE Submit must never change the destination.
        if let Some(point) = self.drop_point.take() {
            raw.events.push(ui::Event::PointerMoved(point));
        }
        self.app.raw_input_hook(&self.ui, &mut raw);
        let mut out = self.ui.run(raw, |ui| self.app.update(ui));
        self.app.motion.finish(
            &mut out.shapes,
            self.app.prefs.edge,
            crate::theme::reduced() || self.app.shot.is_some() || self.app.amount < 0.92,
            &self.ui,
        );
        let mut veto = false;
        for cmd in &out.commands {
            match cmd {
                ui::ViewportCommand::Close => {
                    self.close = true;
                    window.request_animation_frame()
                }
                ui::ViewportCommand::CancelClose => veto = true,
                ui::ViewportCommand::Screenshot => {
                    self.capture = true;
                    window.request_animation_frame()
                }
                ui::ViewportCommand::MousePassthrough(pass) => {
                    if crate::platform::passthrough(self.app.hwnd) != *pass {
                        crate::platform::toggle_input(self.app.hwnd, *pass)
                    }
                }
            }
        }
        if veto {
            self.close = false
        } else if self.close
            && (self.app.shot.is_some()
                || !out
                    .commands
                    .iter()
                    .any(|c| matches!(c, ui::ViewportCommand::Close)))
        {
            self.app.on_exit();
            cx.defer(|cx| cx.quit());
        }
        if let Some(text) = out.clipboard.take() {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(text))
        }
        if out.caret != self.caret {
            self.caret = out.caret;
            window.notify_text_input_changed(&self.focus);
        }
        if !self.ui.wants_keyboard_input() {
            self.marked.clear()
        }
        out
    }
}

impl Render for Host {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let out = self.output(window, cx);
        let focus = self.focus.clone();
        let entity = cx.entity();
        let editing = self.ui.wants_keyboard_input();
        div()
            .size_full()
            .track_focus(&focus)
            .on_key_down(cx.listener(|host, e: &gpui::KeyDownEvent, _, cx| {
                host.keyboard(&e.keystroke, true, e.is_held, cx)
            }))
            .on_key_up(cx.listener(|host, e: &gpui::KeyUpEvent, _, cx| {
                host.keyboard(&e.keystroke, false, false, cx)
            }))
            .on_mouse_move(cx.listener(|host, e: &gpui::MouseMoveEvent, _, cx| {
                host.emit(ui::Event::PointerMoved(pos(e.position)), cx)
            }))
            .on_scroll(cx.listener(|host, e: &gpui::ScrollEvent, _, cx| {
                let delta = match e.delta {
                    gpui::ScrollDelta::Pixels(d) => ui::vec2(d.x.into(), d.y.into()),
                    gpui::ScrollDelta::Lines(d) => ui::vec2(d.x * 30., d.y * 30.),
                };
                host.emit(
                    ui::Event::MouseWheel {
                        delta,
                        modifiers: mods(e.modifiers),
                    },
                    cx,
                )
            }))
            .on_drag_move::<ExternalPaths>(cx.listener(
                |host, e: &gpui::DragMoveEvent<ExternalPaths>, _, cx| {
                    host.hovered = e
                        .drag(cx)
                        .paths()
                        .iter()
                        .map(|p| ui::HoveredFile {
                            path: Some(p.clone()),
                        })
                        .collect();
                    host.emit(ui::Event::PointerMoved(pos(e.event.position)), cx)
                },
            ))
            .on_drop(cx.listener(|host, paths: &ExternalPaths, window, cx| {
                host.hovered.clear();
                host.dropped = paths
                    .paths()
                    .iter()
                    .map(|p| ui::DroppedFile {
                        path: Some(p.clone()),
                    })
                    .collect();
                host.drop_point = Some(pos(window.mouse_position()));
                cx.notify()
            }))
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, cx| {
                        use gpui::CursorStyle as C;
                        window.set_window_cursor_style(match out.cursor {
                            ui::CursorIcon::PointingHand => C::PointingHand,
                            ui::CursorIcon::Grab => C::OpenHand,
                            ui::CursorIcon::ResizeHorizontal => C::ResizeLeftRight,
                            ui::CursorIcon::ResizeVertical => C::ResizeUpDown,
                            ui::CursorIcon::Text => C::IBeam,
                            _ => C::Arrow,
                        });
                        if editing {
                            window.handle_input(
                                &focus,
                                ElementInputHandler::new(bounds, entity.clone()),
                                cx,
                            )
                        }
                        let a = entity.downgrade();
                        window.on_mouse_event(move |e: &gpui::MouseDownEvent, phase, _, cx| {
                            if phase.capture() {
                                let _ = a.update(cx, |host, cx| {
                                    host.pointer(e.position, e.button, true, e.modifiers, cx)
                                });
                            }
                        });
                        let a = entity.downgrade();
                        window.on_mouse_event(move |e: &gpui::MouseUpEvent, phase, _, cx| {
                            if phase.capture() {
                                let _ = a.update(cx, |host, cx| {
                                    host.pointer(e.position, e.button, false, e.modifiers, cx)
                                });
                            }
                        });
                        let a = entity.downgrade();
                        window.on_mouse_event(move |_: &gpui::MouseExitEvent, phase, _, cx| {
                            if phase.capture() {
                                let _ =
                                    a.update(cx, |host, cx| host.emit(ui::Event::PointerGone, cx));
                            }
                        });
                        let a = entity.downgrade();
                        window.on_mouse_event(move |e: &gpui::FileDropEvent, phase, _, cx| {
                            if phase.capture()
                                && matches!(
                                    e,
                                    gpui::FileDropEvent::Exited | gpui::FileDropEvent::Ended
                                )
                            {
                                let _ = a.update(cx, |host, cx| {
                                    host.hovered.clear();
                                    cx.notify()
                                });
                            }
                        });
                        paint::render(&out.shapes, window, cx)
                    },
                )
                .size_full(),
            )
    }
}

// GPUI and Windows IME ranges count UTF-16 code units; Rust edits use UTF-8 bytes.
fn utf8_at(s: &str, n: usize) -> usize {
    let mut units = 0;
    for (byte, c) in s.char_indices() {
        units += c.len_utf16();
        if units > n {
            return byte;
        }
    }
    s.len()
}
fn bytes(s: &str, r: Range<usize>) -> Range<usize> {
    utf8_at(s, r.start.min(r.end))..utf8_at(s, r.end)
}
fn units(s: &str, r: Range<usize>) -> Range<usize> {
    s[..r.start].encode_utf16().count()..s[..r.end].encode_utf16().count()
}
impl Host {
    fn composed(&self) -> Option<(String, Range<usize>)> {
        let (mut s, mut r) = self.ui.text_state()?;
        if !self.marked.is_empty() {
            s.replace_range(r.clone(), &self.marked);
            r.end = r.start + self.marked.len()
        }
        Some((s, r))
    }
}
impl EntityInputHandler for Host {
    fn text_for_range(
        &mut self,
        r: Range<usize>,
        actual: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let (s, _) = self.composed()?;
        let range = bytes(&s, r);
        *actual = Some(units(&s, range.clone()));
        Some(s[range].into())
    }
    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let (s, mut r) = self.composed()?;
        if !self.marked.is_empty() {
            r.start = r.end
        }
        Some(UTF16Selection {
            range: units(&s, r),
            reversed: false,
        })
    }
    fn set_selected_text_range(&mut self, r: Range<usize>, _: &mut Window, cx: &mut Context<Self>) {
        if self.marked.is_empty() {
            if let Some((s, _)) = self.ui.text_state() {
                self.emit(ui::Event::Select(bytes(&s, r)), cx)
            }
        }
    }
    fn text_length_utf16(&mut self, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        Some(self.composed()?.0.encode_utf16().count())
    }
    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        if self.marked.is_empty() {
            return None;
        }
        let (s, r) = self.composed()?;
        Some(units(&s, r))
    }
    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.marked.clear();
        self.emit(ui::Event::Preedit(String::new()), cx)
    }
    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if range.is_none() && text.is_empty() {
            self.marked.clear();
            self.emit(ui::Event::Preedit(String::new()), cx);
            return;
        }
        let was_marked = !self.marked.is_empty();
        self.marked.clear();
        if was_marked {
            self.events.push(ui::Event::Preedit(String::new()))
        }
        let event = match (range, was_marked, self.ui.text_state()) {
            (Some(r), false, Some((s, _))) => ui::Event::Replace {
                range: bytes(&s, r),
                text: text.into(),
            },
            _ => ui::Event::Text(text.into()),
        };
        self.emit(event, cx)
    }
    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.marked.is_empty() {
            if let (Some(r), Some((s, _))) = (range, self.ui.text_state()) {
                self.events.push(ui::Event::Select(bytes(&s, r)))
            }
        }
        self.marked = text.into();
        self.emit(ui::Event::Preedit(self.marked.clone()), cx)
    }
    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let r = self.caret?;
        Some(Bounds::new(
            point(px(r.left()), px(r.top())),
            size(px(r.width()), px(r.height())),
        ))
    }
    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        let (s, r) = self.composed()?;
        Some(units(&s, r).end)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ime_offsets_never_split_surrogates_or_utf8() {
        let s = "a你🔖好";
        assert_eq!(bytes(s, 2..3), 4..4);
        assert_eq!(&s[bytes(s, 2..4)], "🔖");
        for (i, _) in s.char_indices() {
            assert_eq!(bytes(s, units(s, i..s.len())), i..s.len())
        }
        assert_eq!(bytes(s, 900..999), s.len()..s.len())
    }
}
