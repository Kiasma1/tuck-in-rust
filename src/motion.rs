//! Animate only the panel's own draw commands. Modal layers never move or receive stale hits.
use crate::{
    paint::{transform, ClippedShape},
    scene::*,
    View,
};
use std::{ops::Range, time::Instant};

#[derive(Default)]
pub struct Panel {
    range: Range<usize>,
    view: View,
    previous: Vec<ClippedShape>,
    transition: Option<(Instant, f32)>,
    openness: f32,
}
pub fn bezier(t: f32, x1: f32, y1: f32, x2: f32, y2: f32) -> f32 {
    if t <= 0. {
        return 0.;
    }
    if t >= 1. {
        return 1.;
    }
    let curve = |a: f32, b: f32, u: f32| {
        3. * (1. - u).powi(2) * u * a + 3. * (1. - u) * u * u * b + u.powi(3)
    };
    let (mut low, mut high) = (0., 1.);
    for _ in 0..16 {
        let mid = (low + high) * 0.5;
        if curve(x1, x2, mid) < t {
            low = mid
        } else {
            high = mid
        }
    }
    curve(y1, y2, (low + high) * 0.5)
}
fn sample(from: f32, opening: bool, ms: f32) -> (f32, f32, bool) {
    if opening {
        let x = bezier(ms / 210., 0.32, 0.72, 0., 1.);
        let a = bezier(ms / 150., 0.23, 1., 0.32, 1.);
        (from + (1. - from) * x, from + (1. - from) * a, ms < 210.)
    } else {
        let a = from * (1. - bezier(ms / 140., 0.23, 1., 0.32, 1.));
        (a, a, ms < 140.)
    }
}
impl Panel {
    pub fn track(&mut self, range: Range<usize>, view: &View) {
        self.range = range;
        if self.view != View::None && *view != View::None {
            self.view = view.clone();
            return;
        }
        if self.view != *view {
            let source = self.openness;
            self.view = view.clone();
            self.transition = Some((Instant::now(), source));
        }
    }
    pub fn finish(
        &mut self,
        shapes: &mut Vec<ClippedShape>,
        edge: usize,
        skip: bool,
        ctx: &Context,
    ) {
        if skip || self.range.end > shapes.len() {
            *self = Self::default();
            return;
        }
        let open = !self.range.is_empty();
        if open {
            self.previous.clear();
            self.previous.extend_from_slice(&shapes[self.range.clone()]);
        }
        let Some((start, source)) = self.transition else {
            return;
        };
        let (x, alpha, running) = sample(source, open, start.elapsed().as_secs_f32() * 1000.);
        self.openness = x;
        if !running {
            self.transition = None;
            if !open {
                self.previous.clear()
            }
            return;
        }
        let distance = 9.;
        let delta = match edge {
            1 => vec2(1., 0.),
            2 => vec2(0., -1.),
            _ => vec2(-1., 0.),
        } * (1. - x)
            * distance;
        if open {
            transform(&mut shapes[self.range.clone()], delta, alpha)
        } else {
            let mut ghost = self.previous.clone();
            transform(&mut ghost, delta, alpha);
            shapes.splice(self.range.clone(), ghost);
        }
        ctx.request_repaint();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn canvas_curves_finish_and_reverse_without_jumps() {
        for i in 0..=100 {
            let f = i as f32 / 100.;
            for opening in [true, false] {
                let mut prior = f;
                for ms in 0..=211 {
                    let (x, alpha, running) = sample(f, opening, ms as f32);
                    if ms == 0 {
                        assert_eq!((x, alpha), (f, f))
                    }
                    assert!((0.0..=1.).contains(&alpha));
                    assert!(if opening { x >= prior } else { x <= prior });
                    if !running {
                        assert_eq!(x, if opening { 1. } else { 0. })
                    }
                    prior = x;
                }
            }
        }
    }
}
