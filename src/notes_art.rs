//! The same vector stationery as the four reference boards. Text on a ticket
//! stays native so the date and time remain editable and use desktop fallback.
use super::*;
pub(super) fn write(
    p: &Painter,
    pt: Pos2,
    align: Align2,
    s: impl ToString,
    sz: f32,
    strong: bool,
    c: Color32,
) {
    p.text(pt, align, s, font(sz, strong), c);
}

pub(super) fn symbol(p: &Painter, c: Pos2, name: &str, color: Color32) {
    let v = |x: f32, y: f32| c + vec2(x, y);
    let line = |a: Pos2, b: Pos2| {
        p.line_segment([a, b], (1.55, color));
    };
    let path = |points: Vec<Pos2>| {
        p.add(Shape::line(points, (1.55, color)));
    };
    let border = Stroke::new(1.5, color);
    match name {
        "plus" => {
            line(v(-6., 0.), v(6., 0.));
            line(v(0., -6.), v(0., 6.))
        }
        "close" => {
            line(v(-5., -5.), v(5., 5.));
            line(v(5., -5.), v(-5., 5.))
        }
        "more" => {
            for x in [-5., 0., 5.] {
                p.circle_filled(v(x, 0.), 1.3, color);
            }
        }
        "list" => {
            for y in [-5., 0., 5.] {
                line(v(-2., y), v(6., y));
                p.circle_filled(v(-6., y), 1.15, color);
            }
        }
        "grid" => {
            for x in [-3.7, 3.7] {
                for y in [-3.7, 3.7] {
                    p.rect_stroke(
                        at(v(x, y), 5., 5.),
                        1,
                        Stroke::new(1.2, color),
                        StrokeKind::Inside,
                    );
                }
            }
        }
        "theme" => {
            path(vec![
                v(2., 6.),
                v(0., 7.),
                v(-4., 6.),
                v(-7., 3.),
                v(-7., -2.),
                v(-5., -5.),
                v(-2., -7.),
                v(3., -7.),
                v(6., -4.),
                v(7., 0.),
                v(6., 2.),
                v(2., 2.),
                v(1., 3.),
                v(2., 6.),
            ]);
            for (x, y) in [(-4., 0.), (-2., -3.), (1., -4.), (4., -1.)] {
                p.circle_filled(v(x, y), 0.95, color);
            }
        }
        "search" => {
            p.circle_stroke(v(-1.5, -1.5), 5.1, border);
            line(v(2.1, 2.1), v(6.7, 6.7))
        }
        "check" => path(vec![v(-4., 0.), v(-1., 3.), v(5., -3.)]),
        "down" => path(vec![v(-4., -2.), v(0., 2.), v(4., -2.)]),
        "undo" => {
            path(vec![v(-2., -6.), v(-6., -2.), v(-2., 2.)]);
            path(vec![
                v(-6., -2.),
                v(3., -2.),
                v(6., 0.),
                v(6., 3.),
                v(4., 5.),
                v(-1., 5.),
            ]);
        }
        "pin" | "pinned" => {
            let pts = vec![
                v(-1., -7.),
                v(6., -4.),
                v(4., -3.),
                v(3., 1.),
                v(4., 4.),
                v(-6., 0.),
                v(-3., -1.),
                v(-1., -5.),
                v(-1., -7.),
            ];
            if name == "pinned" {
                p.add(Shape::convex_polygon(
                    vec![v(-1., -6.), v(5., -4.), v(3., 3.), v(-5., 0.)],
                    color,
                    Stroke::NONE,
                ));
            }
            path(pts);
            line(v(-1., 2.), v(-3., 6.));
        }
        "trash" => {
            line(v(-6., -4.), v(6., -4.));
            line(v(-2., -6.), v(2., -6.));
            path(vec![v(-4., -3.), v(-3., 6.), v(3., 6.), v(4., -3.)]);
        }
        "copy" => {
            p.rect_stroke(at(v(1., 1.), 10., 10.), 2, border, StrokeKind::Inside);
            path(vec![v(-6., 2.), v(-6., -6.), v(2., -6.)]);
        }
        "edit" => {
            path(vec![
                v(6., -3.),
                v(3., -6.),
                v(-5., 2.),
                v(-6., 6.),
                v(-2., 5.),
                v(6., -3.),
            ]);
        }
        _ => {}
    }
}

#[derive(Default)]
pub(super) struct Ink(HashMap<(Art, Color32), TextureHandle>);

fn svg(art: Art, ink: Color32) -> String {
    use std::fmt::Write;
    let color = format!("#{:02x}{:02x}{:02x}", ink.r(), ink.g(), ink.b());
    let mut s = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="220" height="92" viewBox="0 0 220 92" stroke="{color}" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round" fill="none">"#
    );
    match art{
        Art::Plain=>{},
        Art::Sea=>s.push_str(r##"
            <circle cx="85" cy="42" r="23" fill="#ffb736" stroke="none" opacity=".79"/>
            <path d="M10 65q12-3 29-1t23-.3M49 69l43-1 17 1m-95 4 20 1m-3 5 13-1m7-2h22m-14 7h7m13-7h10m-6 7h39m7 5h14M34 59q5-16 13-24v26zM48 45l9 14-8 1m-17 3 4 5h16l8-5M48 35v-4"/>
            <path d="M97 77q8-7 11-7l3-7 11-2 7-5 12 1 8 4 13 1 6-6 12 2 7 6 7-2 6 6 13 6m-9 3-22-1-6-4-17 2-15-6-9 3-5-4-19 8m14-15 6-27h14l6 27m-22-27-2-5 21-.7-1 6zm2-6V17l6-5 7 5v10m-14-9h13m-7-6V8m0 13v5m-3 31v-8h4v8m-7-15 15-3m-16 7 17-3m8 16V49l7-5 10 4 .8 9m-18-7 20 .1M167 54v3"/>
            <path d="M69 23q4-1 7 3 1-7 9-8m6 17q3-2 6 1 1-4 5-5m-48-8q3-1 5 1 2-3 5-3m122 8q4 0 6 4 3-5 8-5m-31-10q3 0 5 2 2-4 6-4M15 83l7 1m139 0h18m-83 3 9 .5"/>
        "##),
        Art::Cup=>s.push_str(r##"
            <path d="M64 38q0 33 22 38 21 2 37-4 11-8 15-34m-1 6q22-6 20 8t-27 13m6-14q16-7 15 2-.5 5-18 7M71 64q-26 4-24 10t54 11q59-4 58-11-.4-5-14-6M64 38c-2-12 74-12 74 0s-74 13-74 0z"/>
            <ellipse cx="101" cy="39" rx="29" ry="5" fill="#b57749" stroke-width="1.3"/>
            <path d="M88 24q-6-6 0-11m13 10q6-5 0-10t2-9m10 18q-4-4 0-8M75 54q4 13 12 14"/>
            <path d="M32 46c-5-7 1-12 9-8 9 4 3 15-9 8m0-7q6 3 10 8m129 22q-6-6 2-11 10-6 11 3t-13 8m0-1q5-3 11-10m0 17c6-6 15 2 12 6-7 7-18 0-12-6m0 0 10 8M23 60h10m-5-5v10m147-38h9m-4-5v10"/>
        "##),
        Art::Palette=>for (i,c) in ["#f6cb92","#91c5d5","#5ea2c1","#386a99","#243e60"].into_iter().enumerate(){
            let x=26+i*42;let rot=if i%2==0{6}else{-9};
            write!(s,r##"<g transform="translate({x},45) rotate({rot})"><rect x="-19" y="-26" width="38" height="54" rx="7" fill="{c}" stroke-opacity=".14"/><path d="M-13 15h11" stroke="#fff" opacity=".68" stroke-width="3"/></g>"##).unwrap();
        },
        Art::Ticket=>{
            write!(s,r#"<path d="M7 19q0-5 5-5h196q5 0 5 5v20a7 7 0 0 0 0 14v20q0 5-5 5H12q-5 0-5-5V53a7 7 0 0 0 0-14Z" fill="{color}" fill-opacity=".06" stroke-opacity=".62" stroke-width="1.35"/><path d="M155 16v60" stroke-dasharray="3 3" opacity=".65"/>"#).unwrap();
            for (x,w) in [1,2,5,8,10,14,19,22,25,28,32].into_iter().zip([1,1,2,1,2,3,1,2,1,3,1]){
                write!(s,r#"<rect x="{}" y="26" width="{w}" height="39" stroke="none" fill="{color}"/>"#,166+x).unwrap();
            }
        }
    }
    s.push_str("</svg>");
    s
}

impl Ink {
    pub(super) fn draw(&mut self, ui: &Ui, p: &Painter, n: &Note, area: Rect) {
        if n.art == Art::Plain || n.checklist || area.height() < 20. {
            return;
        }
        let scale = (area.width() / 220.).min(area.height() / 92.);
        if scale <= 0. {
            return;
        }
        let region = at(area.center(), 220. * scale, 92. * scale);
        let ink = theme::get().nink;
        let key = (n.art, ink);
        let texture = match self.0.entry(key) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                let Ok(tree) = resvg::usvg::Tree::from_str(&svg(n.art, ink), &Default::default())
                else {
                    return;
                };
                let Some(mut img) = resvg::tiny_skia::Pixmap::new(440, 184) else {
                    return;
                };
                resvg::render(
                    &tree,
                    resvg::tiny_skia::Transform::from_scale(2., 2.),
                    &mut img.as_mut(),
                );
                entry.insert(ui.ctx().load_texture(
                    "note-stationery",
                    ColorImage::from_device_rgba([440, 184], img.data()),
                    TextureOptions::LINEAR,
                ))
            }
        };
        p.image(texture.id(), region, rect(0., 0., 1., 1.), Color32::WHITE);
        if n.art == Art::Ticket {
            for (v, fallback, y, size) in [
                (&n.date, "日期待定", 34., 13.),
                (&n.time, "--:--", 55., 22.),
            ] {
                let text = if v.trim().is_empty() {
                    fallback
                } else {
                    v.as_str()
                };
                clip_text(
                    p,
                    rect(
                        region.left() + 22. * scale,
                        region.top() + (y - 13.) * scale,
                        127. * scale,
                        26. * scale,
                    ),
                    text,
                    size * scale,
                    true,
                    ink,
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn all_stationery_contains_vector_ink_on_light_and_dark_paper() {
        for art in [Art::Sea, Art::Palette, Art::Ticket, Art::Cup] {
            for c in [Color32::WHITE, Color32::BLACK] {
                let tree = resvg::usvg::Tree::from_str(&svg(art, c), &Default::default()).unwrap();
                let mut pixmap = resvg::tiny_skia::Pixmap::new(220, 92).unwrap();
                resvg::render(
                    &tree,
                    resvg::tiny_skia::Transform::identity(),
                    &mut pixmap.as_mut(),
                );
                assert!(pixmap.pixels().iter().filter(|px| px.alpha() > 0).count() > 200);
            }
        }
    }
}
