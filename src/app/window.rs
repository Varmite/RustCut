//! A colour node's window drawn over the picture, and its handles.

use eframe::egui::{self, Color32, CursorIcon, Pos2, Rect, Stroke, pos2, vec2};

use super::App;
use crate::comp::Shape;
use crate::grade::Window;
use crate::track::{IDENTITY, Mat3, apply, invert};

/// What a drag on the window takes hold of.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Grab {
    /// Anywhere inside: move it.
    Inside,
    /// Both sizes, in proportion (Shift: each on its own).
    Corner,
    Width,
    Height,
    Rotate,
    Soft,
}

/// How far outside the edge `q` lies, in image heights from the shape's middle and unturned: where the soft edge
/// ends, that's half the softness (as in `Shape::cover`).
fn outside(s: &Shape, ellipse: bool, q: [f32; 2]) -> f32 {
    let half = s.size.map(|v| (v / 2.0).max(1e-4));
    if ellipse { ((q[0] / half[0]).hypot(q[1] / half[1]) - 1.0) * half[0].min(half[1]) } else { (q[0].abs() - half[0]).max(q[1].abs() - half[1]) }
}

/// The shape after `grab` was dragged from `from` to `to` (image heights from its middle).
fn drag(s: &Shape, ellipse: bool, grab: Grab, from: [f32; 2], to: [f32; 2], aspect: f32, shift: bool) -> Shape {
    let (sin, cos) = s.angle.to_radians().sin_cos();
    let local = |d: [f32; 2]| [d[0] * cos - d[1] * sin, d[0] * sin + d[1] * cos];
    let (a, b) = (local(from), local(to));
    let mut out = s.clone();
    let size = |v: f32| v.clamp(0.02, 4.0);
    match grab {
        Grab::Inside => out.center = [s.center[0] + (to[0] - from[0]) / aspect, s.center[1] + to[1] - from[1]].map(|v| v.clamp(0.0, 1.0)),
        Grab::Corner if shift => out.size = [0, 1].map(|i| size(s.size[i] + (b[i].abs() - a[i].abs()) * 2.0)),
        Grab::Corner => {
            // Both stop where the first one would go too far.
            let k = b[0].hypot(b[1]) / a[0].hypot(a[1]).max(1e-4);
            let k = k.max(0.02 / s.size[0].min(s.size[1])).min(4.0 / s.size[0].max(s.size[1]));
            out.size = s.size.map(|v| v * k);
        }
        Grab::Width => out.size[0] = size(s.size[0] + (b[0].abs() - a[0].abs()) * 2.0),
        Grab::Height => out.size[1] = size(s.size[1] + (b[1].abs() - a[1].abs()) * 2.0),
        Grab::Rotate => {
            let turned = s.angle - (to[1].atan2(to[0]) - from[1].atan2(from[0])).to_degrees();
            let turned = if shift { (turned / 15.0).round() * 15.0 } else { turned };
            out.angle = (turned + 180.0).rem_euclid(360.0) - 180.0;
        }
        Grab::Soft => out.softness = (s.softness + (outside(s, ellipse, b) - outside(s, ellipse, a)) * 2.0).clamp(0.0, 1.0),
    }
    out
}

impl App {
    /// The node's window over the picture (in `img`): its outline, where its soft edge ends, and handles. Drag inside
    /// to move it. True while the pointer is on it or drags it.
    pub(super) fn window_overlay(&mut self, ui: &egui::Ui, resp: &egui::Response, clip: Rect, img: Rect, w: &mut Window, t: i64) -> bool {
        // Drawn where it was tracked to; what's dragged is moved back to where it was before.
        let there = w.at(t);
        let back = invert(&there).unwrap_or(IDENTITY);
        let through = |m: &Mat3, p: Pos2| {
            let q = apply(m, [((p.x - img.left()) / img.width()) as f64, ((p.y - img.top()) / img.height()) as f64]);
            pos2(img.left() + q[0] as f32 * img.width(), img.top() + q[1] as f32 * img.height())
        };
        let hu = img.height();
        // While dragging, everything counts from the shape as it was when pressed.
        let shape = self.desk.window.as_ref().map_or(&w.shape, |d| &d.1).clone();
        let middle = |s: &Shape| pos2(img.left() + s.center[0] * img.width(), img.top() + s.center[1] * hu);
        let away = |p: Pos2| ((through(&back, p) - middle(&shape)) / hu).into();

        let (hw, hh) = (w.shape.size[0] / 2.0, w.shape.size[1] / 2.0);
        let soft = w.shape.softness / 2.0;
        let (sin, cos) = (-w.shape.angle.to_radians()).sin_cos();
        let c = middle(&w.shape);
        let at = |u: f32, v: f32| through(&there, c + vec2(u * cos - v * sin, u * sin + v * cos) * hu);
        // The edge moved out by `d`.
        let grown = |d: f32| if w.ellipse { [hw, hh].map(|v| v * (1.0 + d / hw.min(hh).max(1e-4))) } else { [hw + d, hh + d] };
        let outline = |d: f32| -> Vec<Pos2> {
            let [a, b] = grown(d);
            if w.ellipse {
                (0..64).map(|i| i as f32 / 64.0 * std::f32::consts::TAU).map(|k| at(a * k.cos(), b * k.sin())).collect()
            } else {
                crate::comp::rounded_outline(a, b, w.shape.corner + d, 4.0, 10).into_iter().map(|q| at(q[0], q[1])).collect()
            }
        };
        let [a, b] = grown(soft);
        let soft_at = if w.ellipse { at(a * 0.5, b * 0.75f32.sqrt()) } else { at(a * 0.5, b) };
        let mut handles = vec![(Grab::Soft, soft_at)];
        handles.extend([(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)].map(|(x, y)| (Grab::Corner, at(x * hw, y * hh))));
        handles.extend([-1.0, 1.0].map(|x| (Grab::Width, at(x * hw, 0.0))));
        handles.extend([-1.0, 1.0].map(|y| (Grab::Height, at(0.0, y * hh))));
        // Too small a window has no room for it.
        if hw.min(hh) * hu > 30.0 {
            handles.push((Grab::Rotate, at(0.0, -hh * 0.6)));
        }
        let under = |p: Pos2| {
            let near = handles.iter().map(|h| (h.0, h.1.distance(p))).filter(|h| h.1 < 11.0).min_by(|a, b| a.1.total_cmp(&b.1));
            let q = (through(&back, p) - c) / hu;
            let local = [q.x * cos + q.y * sin, q.y * cos - q.x * sin];
            near.map(|h| h.0).or_else(|| (outside(&w.shape, w.ellipse, local) < 0.0).then_some(Grab::Inside))
        };

        let (press, shift) = ui.input(|i| (i.pointer.press_origin(), i.modifiers.shift));
        if resp.drag_started_by(egui::PointerButton::Primary)
            && let Some((p, grab)) = press.and_then(|p| Some((p, under(p)?)))
        {
            self.desk.window = Some((grab, w.shape.clone(), p));
        }
        let over = self.desk.window.as_ref().map(|d| d.0).or_else(|| resp.hover_pos().and_then(under));
        if let Some(g) = over {
            ui.ctx().set_cursor_icon(match g {
                Grab::Inside => CursorIcon::Move,
                Grab::Corner => CursorIcon::ResizeNwSe,
                Grab::Width => CursorIcon::ResizeHorizontal,
                Grab::Height => CursorIcon::ResizeVertical,
                Grab::Rotate => CursorIcon::Alias,
                Grab::Soft => CursorIcon::AllScroll,
            });
        }

        let p = ui.painter().with_clip_rect(clip);
        let (yellow, pink) = (Color32::from_rgb(255, 210, 90), Color32::from_rgb(225, 95, 200));
        if soft > 0.0 {
            p.add(egui::Shape::closed_line(outline(soft), Stroke::new(1.0, pink.gamma_multiply(0.7))));
        }
        p.add(egui::Shape::closed_line(outline(0.0), Stroke::new(1.5, yellow)));
        p.circle_stroke(through(&there, c), 2.0, Stroke::new(1.5, Color32::WHITE));
        for (g, at) in &handles {
            let on = over == Some(*g);
            let fill = if on { Color32::WHITE } else { Color32::from_black_alpha(120) };
            let r = if *g == Grab::Corner { 5.0 } else { 4.0 };
            p.circle(*at, r, fill, Stroke::new(1.5, if *g == Grab::Soft { pink } else { Color32::WHITE }));
            if *g == Grab::Rotate {
                p.line_segment([*at, through(&there, c)], Stroke::new(1.0, Color32::from_white_alpha(70)));
            }
        }

        if let (Some((grab, s, from)), Some(to)) = (&self.desk.window, resp.interact_pointer_pos().filter(|_| resp.dragged())) {
            w.shape = drag(s, w.ellipse, *grab, away(*from), away(to), img.width() / hu, shift);
        }
        if resp.drag_stopped() {
            self.desk.window = None;
        }
        over.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_handles_follow_the_pointer() {
        let s = Shape { size: [0.6, 0.3], softness: 0.1, ..Shape::default() };
        let go = |s: &Shape, g, from, to, shift| drag(s, false, g, from, to, 2.0, shift);
        let near = |a: [f32; 2], b: [f32; 2]| (a[0] - b[0]).abs() < 1e-4 && (a[1] - b[1]).abs() < 1e-4;
        assert!(near(go(&s, Grab::Inside, [0.1, 0.1], [0.3, 0.0], false).center, [0.6, 0.4]));
        // A corner keeps the shape's proportions, Shift lets go of them, and neither size gets out of range alone.
        assert!(near(go(&s, Grab::Corner, [0.3, 0.15], [0.6, 0.3], false).size, [1.2, 0.6]));
        assert!(near(go(&s, Grab::Corner, [0.3, 0.15], [0.4, 0.15], true).size, [0.8, 0.3]));
        assert!(near(go(&s, Grab::Corner, [0.3, 0.15], [30.0, 15.0], false).size, [4.0, 2.0]));
        assert!(near(go(&s, Grab::Width, [-0.3, 0.0], [-0.4, 0.2], false).size, [0.8, 0.3]));
        // Turned a quarter, the sides go up and down.
        let up = go(&s, Grab::Rotate, [0.0, -0.1], [-0.1, 0.01], true);
        assert_eq!(up.angle, 90.0);
        assert!(near(go(&up, Grab::Width, [0.0, -0.3], [0.0, -0.35], false).size, [0.7, 0.3]));
        assert!((go(&s, Grab::Soft, [0.1, 0.2], [0.1, 0.25], false).softness - 0.2).abs() < 1e-4);
        // The pink outline is where a circle's coverage ends too.
        for ellipse in [true, false] {
            let cover = s.cover(200, 100, ellipse);
            let edge = (0..100).map(|i| 0.15 + i as f32 * 0.001).find(|v| cover(100.0, 50.0 + v * 100.0) == 0.0).unwrap();
            assert!((outside(&s, ellipse, [0.0, edge]) - s.softness / 2.0).abs() < 0.002);
        }
    }
}
