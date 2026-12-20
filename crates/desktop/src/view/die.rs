use super::*;
use std::time::Duration;
impl Desktop {
    pub(super) fn die(&self) -> AnyElement {
        self.spinner_die("preview-d20")
    }

    pub(super) fn spinner_die(&self, id: &'static str) -> AnyElement {
        let die = div().size(unit(32.)).flex_none();
        if !self.sidebar.animate {
            return die.child(face(0.)).into_any_element();
        }
        die.with_animation(
            id,
            Animation::new(Duration::from_millis(1150))
                .repeat()
                .with_max_fps(30.),
            |v, t| v.child(face(t)),
        )
        .into_any_element()
    }
}

// The die rotates and breathes around its center in a 100-unit square.
pub(crate) fn face(t: f32) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let (base, turn, f) = if t < 0.5 {
                (0., 200., t * 2.)
            } else {
                (200., 160., t * 2. - 1.)
            };
            let eased = f * f * (3. - 2. * f);
            let angle: f32 = base + turn * eased;
            let scale = if t < 0.5 {
                1. - 0.1 * eased
            } else {
                0.9 + 0.1 * eased
            };
            let (sin, cos) = angle.to_radians().sin_cos();
            let at = |x: f32, y: f32| {
                let (x, y) = ((x - 50.) * scale / 100., (y - 50.) * scale / 100.);
                bounds.center()
                    + point(
                        bounds.size.width * (x * cos - y * sin),
                        bounds.size.height * (x * sin + y * cos),
                    )
            };
            let accent = colors().accent;
            let edge = mix(accent, 0, 0.58);
            let body = gradient(
                mix(accent, 0xffffff, 0.38),
                mix(accent, 0, 0.23),
                angle + 135.,
            );
            let mut polygon = |vertices: &[(f32, f32)], fill: Background| {
                let mut path = PathBuilder::fill();
                path.move_to(at(vertices[0].0, vertices[0].1));
                for &(x, y) in &vertices[1..] {
                    path.line_to(at(x, y))
                }
                path.close();
                if let Ok(p) = path.build() {
                    window.paint_path(p, fill)
                }
            };
            let outline = [
                (50., 4.),
                (90., 27.),
                (90., 73.),
                (50., 96.),
                (10., 73.),
                (10., 27.),
            ];
            let front = [(50., 22.), (74., 64.), (26., 64.)];
            polygon(&outline, body);
            polygon(
                &[outline[0], outline[1], front[0]],
                rgb(mix(accent, 0xffffff, 0.55)).into(),
            );
            polygon(
                &[outline[4], front[2], outline[3]],
                rgb(edge).opacity(0.22).into(),
            );
            polygon(
                &[outline[2], front[1], outline[3]],
                rgb(edge).opacity(0.32).into(),
            );
            polygon(&front, rgb(mix(accent, 0xffffff, 0.25)).into());
            let width = bounds.size.width * scale / 100.;
            let mut path = PathBuilder::stroke(width * 2.2);
            for points in [&outline[..], &front[..]] {
                path.move_to(at(points[0].0, points[0].1));
                for &(x, y) in &points[1..] {
                    path.line_to(at(x, y))
                }
                path.close();
            }
            for (i, &(x, y)) in front.iter().enumerate() {
                for j in [5, 6, 7] {
                    let (a, b) = outline[(i * 2 + j) % 6];
                    path.move_to(at(x, y));
                    path.line_to(at(a, b));
                }
            }
            if let Ok(p) = path.build() {
                window.paint_path(p, rgb(edge))
            }
            // Map each angular mark into its own projected triangle. Coordinates
            // start at the apex, with (-1,1) and (1,1) at the other vertices.
            let mut rune = |[a, b, c]: [(f32, f32); 3], strokes: &[&[(f32, f32)]], weight: f32| {
                let project = |(x, y): (f32, f32)| {
                    let p = (y - x) * 0.5;
                    let q = (y + x) * 0.5;
                    at(
                        a.0 * (1. - y) + b.0 * p + c.0 * q,
                        a.1 * (1. - y) + b.1 * p + c.1 * q,
                    )
                };
                let mut mark = PathBuilder::stroke(width * weight);
                for points in strokes {
                    mark.move_to(project(points[0]));
                    for &point in &points[1..] {
                        mark.line_to(project(point))
                    }
                    if points.first() == points.last() {
                        mark.close()
                    }
                }
                if let Ok(path) = mark.build() {
                    window.paint_path(path, rgb(mix(accent, 0, 0.74)))
                }
            };
            rune(
                front,
                &[
                    &[(0., 0.3), (0., 0.85)],
                    &[(-0.33, 0.51), (0., 0.7), (0.33, 0.51)],
                ],
                3.8,
            );
            let signs: [&[&[(f32, f32)]]; 3] = [
                &[
                    &[(-0.32, 0.78), (0., 0.38), (0.32, 0.78)],
                    &[(0., 0.38), (0., 0.83)],
                ],
                &[&[
                    (-0.29, 0.61),
                    (0., 0.36),
                    (0.29, 0.61),
                    (0., 0.83),
                    (-0.29, 0.61),
                ]],
                &[
                    &[(0., 0.32), (0., 0.83)],
                    &[(-0.33, 0.71), (0., 0.52), (0.33, 0.71)],
                ],
            ];
            for i in 0..3 {
                rune(
                    [outline[i * 2 + 1], front[i], front[(i + 1) % 3]],
                    signs[i],
                    2.6,
                );
                for j in [1, 5] {
                    let outer = outline[(i * 2 + j) % 6];
                    rune(
                        [outer, front[i], outline[i * 2]],
                        &[&[(-0.24, 0.73), (0., 0.47), (0.24, 0.73)]],
                        1.9,
                    );
                }
            }
        },
    )
    .size_full()
}
