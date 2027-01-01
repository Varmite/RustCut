//! Compose page animation panels: Keyframes (a dope sheet of every animated value) and Spline (the selected
//! node's curves as graphs). Both work in the clip's source time, snapped to frames.
//!
//! Multi-part values (Center X/Y, Color R/G/B/A) start joined: one lane, keyed as one, and they can't be
//! eased. Split them to get one curve per part, each with its own keys and easing; Join lines them up again.

use std::collections::BTreeMap;

use eframe::egui::{self, Align2, Color32, FontId, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, pos2, vec2};

use super::widgets::{LINE, PANEL, STRIP_H, mode_button, paint_icon, round_fill, thin_slider, title, tool_button};
use super::{ACCENT, App};
use crate::anim::{Curve, Interp};
use crate::comp::{Comp, Node, Op, SHAPE};
use crate::monitor::Fps;
use crate::timeline::{ClipRef, SEC};

/// A selected key: its node, the values it's for (empty: all of the node's) and its time.
pub type KeySel = (u32, Vec<String>, i64);

/// The selected keys being dragged: how everything was before, and the time and value of the key that was grabbed.
#[derive(Clone)]
pub struct KeyDrag {
    before: Comp,
    sel: Vec<KeySel>,
    t: i64,
    v: f32,
    /// The Spline panel's value range, which stays put meanwhile.
    range: Option<(f32, f32)>,
}

/// A handle being pulled: the curve as it was, its name and key there, which side, whether the other one goes along, and the panel's
/// value range, which stays put meanwhile.
#[derive(Clone)]
pub struct HandleDrag {
    before: Curve,
    name: String,
    key: usize,
    side: usize,
    both: bool,
    range: (f32, f32),
}

/// What the Spline panel remembers.
#[derive(Default)]
pub struct Spline {
    /// The values shown, and for which clip and node (None: all of them).
    pub(super) rise: Option<(ClipRef, u32, f32, f32)>,
    /// The next drag is a box to zoom to; the box so far.
    pub(super) lens: Option<Rect>,
    /// The picked keys as they were when a drag in a number box began.
    nudge: Option<KeyDrag>,
    /// The time and value boxes say how much further, not where.
    pub(super) offset: [bool; 2],
    /// The node's values are folded away.
    pub(super) fold: bool,
}

/// One row of keys: a single value, or a joined multi-part value.
pub(super) struct Lane {
    pub label: String,
    pub names: Vec<String>,
    pub joined: bool,
}

/// Room for `key_buttons`, kept free beside values that have none.
pub(super) const KEYS_W: f32 = 42.0;

/// The times just before and just after `now`.
pub(super) fn around(times: impl Iterator<Item = i64>, now: i64) -> [Option<i64>; 2] {
    times.fold([None, None], |[a, b], t| if t < now { [a.max(Some(t)), b] } else if t > now { [a, Some(b.map_or(t, |b: i64| b.min(t)))] } else { [a, b] })
}

/// A value's key button (◇, or ◆ with a key `here`) and arrows to its keys around the playhead, if it has any.
/// Returns the button, and the time to go to.
pub(super) fn key_buttons(ui: &mut egui::Ui, what: &str, here: bool, animated: bool, near: [Option<i64>; 2]) -> (egui::Response, Option<i64>) {
    let (rect, _) = ui.allocate_exact_size(vec2(KEYS_W, 18.0), Sense::hover());
    let mut go = None;
    for (at, side, tip) in [(near[0], -1.0, "Previous key"), (near[1], 1.0, "Next key")] {
        let Some(at) = at else { continue };
        let c = rect.center() + vec2(side * 15.0, 0.0);
        let resp = ui.interact(Rect::from_center_size(c, vec2(11.0, 18.0)), ui.make_persistent_id(("key-go", what, tip)), Sense::click()).on_hover_text(tip);
        let color = Color32::from_gray(if resp.hovered() { 240 } else { 150 });
        ui.painter().add(egui::Shape::convex_polygon(vec![c + vec2(side * 3.5, 0.0), c + vec2(side * -2.5, -4.0), c + vec2(side * -2.5, 4.0)], color, Stroke::NONE));
        if resp.clicked() {
            go = Some(at);
        }
    }
    let tip = if here { format!("Remove the key for {what} here") } else { format!("Add a key for {what} here") };
    let color = if animated { ACCENT } else { Color32::from_gray(120) };
    let button = egui::Button::new(RichText::new(if here { "◆" } else { "◇" }).color(color)).frame(false);
    (ui.put(Rect::from_center_size(rect.center(), vec2(18.0, 18.0)), button).on_hover_text(tip), go)
}

/// A node's animated values as lanes, in inspector order.
fn lanes(n: &Node) -> Vec<Lane> {
    let mut out: Vec<Lane> = Vec::new();
    for (name, _) in n.op.values() {
        if !n.anim.contains_key(name) {
            continue;
        }
        match n.joined_group(name) {
            Some((g, dims)) if !out.iter().any(|l| l.label == g) => out.push(Lane { label: g.into(), names: dims.iter().map(|d| d.to_string()).collect(), joined: true }),
            Some(_) => {}
            None => out.push(Lane { label: name.into(), names: vec![name.into()], joined: false }),
        }
    }
    if n.shape_keys().is_some_and(|k| !k.is_empty()) {
        out.push(Lane { label: SHAPE.into(), names: vec![SHAPE.into()], joined: false });
    }
    out
}

const COLORS: [Color32; 8] = [
    Color32::from_rgb(234, 213, 241),
    Color32::from_rgb(90, 170, 250),
    Color32::from_rgb(120, 210, 110),
    Color32::from_rgb(235, 110, 170),
    Color32::from_rgb(230, 210, 80),
    Color32::from_rgb(170, 130, 240),
    Color32::from_rgb(80, 210, 200),
    Color32::from_rgb(230, 80, 80),
];

/// The part of the clip's source shown, all of it, the playhead in it, and its frame rate: the panels' time axis.
struct Axis {
    clip: (i64, i64),
    t0: i64,
    t1: i64,
    now: i64,
    fps: Fps,
    rect: Rect,
    /// The timeline's markers over the clip, with their colours.
    markers: Vec<(i64, u8)>,
}

impl Axis {
    fn x(&self, t: i64) -> f32 {
        self.rect.left() + (t - self.t0) as f32 / (self.t1 - self.t0).max(1) as f32 * self.rect.width()
    }
    /// The time at `x`, also beside the clip.
    fn time(&self, x: f32) -> i64 {
        self.t0 + ((x - self.rect.left()) as f64 / self.rect.width() as f64 * (self.t1 - self.t0) as f64) as i64
    }
    /// The clip's frame at `x`.
    fn t(&self, x: f32) -> i64 {
        let (a, b) = self.clip;
        self.fps.snap(self.time(x).clamp(a, (b - 1).max(a)))
    }
    fn shows(&self, t: i64) -> bool {
        (self.t0..=self.t1).contains(&t)
    }
    fn paint_markers(&self, p: &egui::Painter, top: f32) {
        for &(t, color) in self.markers.iter().filter(|m| self.shows(m.0)) {
            p.vline(self.x(t), top..=self.rect.bottom(), Stroke::new(1.0, super::edit::palette(color).gamma_multiply(0.45)));
            super::edit::paint_marker(p, self.x(t), top, color);
        }
    }
    fn paint(&self, p: &egui::Painter) {
        let x = self.x(self.now);
        p.line_segment([pos2(x, self.rect.top()), pos2(x, self.rect.bottom())], Stroke::new(1.5, Color32::from_rgb(230, 60, 60)));
    }
}

/// The curves a key selection covers (`names` empty: all of them).
fn curves<'a>(anim: &'a mut BTreeMap<String, Curve>, names: &[String]) -> impl Iterator<Item = &'a mut Curve> {
    anim.iter_mut().filter(move |(k, _)| names.is_empty() || names.contains(k)).map(|(_, c)| c)
}

fn key_times(n: &Node, names: &[String]) -> Vec<i64> {
    let mut t: Vec<i64> = n.anim.iter().filter(|(k, _)| names.is_empty() || names.contains(k)).flat_map(|(_, c)| c.keys.iter().map(|k| k.t)).collect();
    t.extend(n.shape_keys().into_iter().filter(|_| names.is_empty() || names.iter().any(|k| k == SHAPE)).flat_map(|k| k.keys()));
    t.sort_unstable();
    t.dedup();
    t
}

fn diamond(p: &egui::Painter, c: Pos2, r: f32, fill: Color32, selected: bool) {
    let pts = vec![c + vec2(0.0, -r), c + vec2(r, 0.0), c + vec2(0.0, r), c + vec2(-r, 0.0)];
    p.add(egui::Shape::convex_polygon(pts, fill, Stroke::new(if selected { 2.0 } else { 1.0 }, if selected { Color32::WHITE } else { Color32::from_gray(20) })));
}

fn set_interp(n: &mut Node, names: &[String], t: i64, i: Interp) {
    for c in curves(&mut n.anim, names) {
        if let Some(k) = c.find(t) {
            c.ease(k, i);
        }
    }
}

fn delete_keys(n: &mut Node, names: &[String], t: i64) {
    let names = if names.is_empty() { n.anim.keys().cloned().chain([SHAPE.into()]).collect() } else { names.to_vec() };
    n.remove_keys(&names, t);
}

fn delete_all(comp: &mut Comp, sel: &[KeySel]) {
    for (id, names, t) in sel {
        comp.node_mut(*id).into_iter().for_each(|n| delete_keys(n, names, *t));
    }
}

/// Ease the keys that can be: those of single values. How many there were.
fn ease(comp: &mut Comp, sel: &[KeySel], i: Interp) -> usize {
    let mut count = 0;
    for (id, names, t) in sel {
        let Some(n) = comp.node_mut(*id) else { continue };
        let single: Vec<String> = n.anim.keys().filter(|k| (names.is_empty() || names.contains(k)) && n.joined_group(k).is_none()).cloned().collect();
        count += single.len();
        if !single.is_empty() {
            set_interp(n, &single, *t, i);
        }
    }
    count
}

/// Right-click menu for several selected keys: how to ease them, or None to delete them.
fn many_menu(ui: &mut egui::Ui, count: usize) -> Option<Option<Interp>> {
    let mut act = None;
    for i in Interp::ALL {
        if ui.button(i.label()).on_hover_text("Joined values (like Center X/Y) stay as they are").clicked() {
            act = Some(Some(i));
        }
    }
    ui.separator();
    if ui.button(format!("Delete {count} Keys")).clicked() {
        act = Some(None);
    }
    act
}

/// Right-click menu for a key. Easing is offered only where it means one thing: a single value.
pub(super) fn key_menu(ui: &mut egui::Ui, n: &mut Node, lane: Option<&Lane>, t: i64) {
    let names = lane.map_or(Vec::new(), |l| l.names.clone());
    match lane {
        Some(l) if l.label == SHAPE => {}
        Some(l) if !l.joined => {
            for i in Interp::ALL {
                if ui.button(i.label()).clicked() {
                    set_interp(n, &names, t, i);
                    ui.close();
                }
            }
            ui.separator();
        }
        Some(l) => {
            if ui.button(format!("Split {} to Ease Each Part", l.label)).clicked() {
                n.split_group(&l.label);
                ui.close();
            }
            ui.separator();
        }
        None => {}
    }
    if ui.button("Delete Key").clicked() {
        delete_keys(n, &names, t);
        ui.close();
    }
}

impl App {
    fn axis(&self, r: ClipRef, rect: Rect) -> Option<Axis> {
        let c = self.timeline.get(r)?;
        let fps = self.clip_fps(r);
        let (a, b) = c.file_range();
        let (from, to) = self.key_view.filter(|v| v.0 == r).map_or((0.0, 1.0), |v| (v.1, v.2));
        let at = |k: f64| a + (k * (b - a) as f64) as i64;
        let (t0, t1) = (at(from), at(to));
        Some(Axis { clip: (a, b), t0, t1, now: fps.snap(self.clip_time(r)), fps, rect, markers: self.timeline.markers.iter().filter(|m| (c.start..c.end()).contains(&m.t)).map(|m| (c.look_at(m.t), m.color)).collect() })
    }

    /// Move the timeline playhead to clip source time `t`.
    fn seek_clip(&mut self, r: ClipRef, t: i64) {
        if let Some(c) = self.timeline.get(r) {
            let at = c.when(t);
            self.timeline_mon.jump(at);
        }
    }

    /// Go to the clip's previous or next key: any of its composition's or its sound's volume.
    pub(super) fn jump_key(&mut self, forward: bool) {
        let picked = self.selection.first().copied().filter(|_| self.page != super::Page::Compose);
        let Some(r) = picked.or_else(|| self.look_clip()) else { return };
        let now = self.timeline_mon.playhead;
        let mut times = Vec::new();
        for r in self.timeline.linked(r) {
            let Some(c) = self.timeline.get(r) else { continue };
            let nodes = c.comp.iter().flat_map(|c| &c.nodes).flat_map(|n| {
                let on = self.key_time(r, &n.op, now);
                key_times(n, &[]).into_iter().filter(move |t| *t != on)
            });
            // The key a frame is on may be a hair off it.
            times.extend(nodes.map(|t| c.when(t)).filter(|t| (c.start..c.end()).contains(t)));
            times.extend(c.volume_keys.keys.iter().map(|k| c.start + k.t - c.src_in).filter(|t| (c.start..c.end()).contains(t)));
        }
        match around(times.into_iter(), now)[forward as usize] {
            Some(t) => self.timeline_mon.seek(&self.audio.clone(), t),
            None => self.status = format!("No keyframe {} the playhead in this clip", if forward { "after" } else { "before" }),
        }
    }

    pub(super) fn anim_panels(&mut self, ui: &mut egui::Ui, target: Option<ClipRef>) {
        let Some(r) = target else { return };
        let mut comp = self.comp_of(r);
        let orig = comp.clone();
        if self.show_keys && self.show_spline {
            egui::Panel::top("keyframes").resizable(true).default_size(150.0).min_size(60.0).frame(super::widgets::bare()).show(ui, |ui| self.keyframes_ui(ui, r, &mut comp));
            egui::CentralPanel::default().frame(super::widgets::bare()).show(ui, |ui| self.spline_ui(ui, r, &mut comp));
        } else if self.show_keys {
            self.keyframes_ui(ui, r, &mut comp);
        } else {
            self.spline_ui(ui, r, &mut comp);
        }
        if comp != orig {
            self.set_comp(r, comp);
        }
        if !ui.input(|i| i.pointer.any_down()) {
            (self.key_drag, self.handle_drag, self.spline.nudge) = (None, None, None);
        }
    }

    /// Delete the selected keys (the Delete key, when the panels were pressed last).
    pub(super) fn delete_selected_keys(&mut self) {
        let Some(r) = self.look_clip().filter(|_| !self.key_sel.is_empty()) else { return };
        let mut comp = self.comp_of(r);
        delete_all(&mut comp, &std::mem::take(&mut self.key_sel));
        self.set_comp(r, comp);
    }

    pub(super) fn ease_selected_keys(&mut self, i: Interp) {
        let Some(r) = self.look_clip() else { return };
        let mut comp = self.comp_of(r);
        let n = ease(&mut comp, &self.key_sel, i);
        self.status = match n {
            0 if self.key_sel.is_empty() => "Select keys in the Keyframes or Spline panel first".into(),
            0 => "Joined values can't be eased; split them first".into(),
            n => format!("{n} key(s): {}", i.label()),
        };
        if n > 0 {
            self.set_comp(r, comp);
        }
    }

    /// Move the dragged keys along: the one that was grabbed goes to the frame `to`, and to the value `v` (Spline
    /// panel; joined values keep theirs). Never onto another key of the same value, nor out of the clip.
    fn drag_keys(&mut self, r: ClipRef, comp: &mut Comp, d: &KeyDrag, to: i64, v: Option<f32>) {
        let Some(c) = self.timeline.get(r) else { return };
        let mut moving = std::collections::BTreeSet::new();
        for (id, names, t) in &d.sel {
            let Some(n) = d.before.node(*id) else { continue };
            moving.extend(n.anim.iter().filter(|(k, c)| (names.is_empty() || names.contains(k)) && c.find(*t).is_some()).map(|(k, _)| (*id, k.clone(), *t)));
            if n.shape_keys().is_some_and(|k| k.contains_key(t)) && (names.is_empty() || names.iter().any(|k| k == SHAPE)) {
                moving.insert((*id, SHAPE.into(), *t));
            }
        }
        let (Some(first), Some(last)) = (moving.iter().map(|m| m.2).min(), moving.iter().map(|m| m.2).max()) else { return };
        let ((a, b), fps) = (c.file_range(), self.clip_fps(r));
        // A Time Stretcher's keys can be between the file's frames: they stay there while only the value changes.
        let by = if to == d.t { 0 } else { (to - d.t).max(fps.snap(a) - first).min(fps.snap(b - 1) - last) };
        let put = |t: i64| if by == 0 { t } else { fps.snap(t + by) };
        let mut new = d.before.clone();
        for n in &mut new.nodes {
            let single: Vec<String> = n.anim.keys().filter(|k| n.joined_group(k).is_none()).cloned().collect();
            for (name, c) in &mut n.anim {
                let goes = |t: i64| moving.contains(&(n.id, name.clone(), t));
                for k in c.keys.iter_mut().filter(|k| goes(k.t)) {
                    k.t = put(k.t);
                    k.v += v.filter(|_| single.contains(name)).map_or(0.0, |v| v - d.v);
                }
                c.keys.sort_by_key(|k| k.t);
                if c.keys.windows(2).any(|k| k[0].t == k[1].t) {
                    return;
                }
            }
            if let Op::Polygon(p) = &mut n.op {
                let count = p.keys.len();
                p.keys = std::mem::take(&mut p.keys).into_iter().map(|(t, s)| (if moving.contains(&(n.id, SHAPE.into(), t)) { put(t) } else { t }, s)).collect();
                if p.keys.len() < count {
                    return;
                }
            }
        }
        *comp = new;
        self.key_sel = d.sel.iter().map(|(id, names, t)| (*id, names.clone(), put(*t))).collect();
    }

    /// Ctrl+wheel zooms the panels round the pointer, middle-drag and a sideways wheel move along the clip.
    fn key_zoom(&mut self, ui: &egui::Ui, r: ClipRef, area: &egui::Response, axis: &Axis) {
        let (zoom, wheel, pointer) = ui.input(|i| (i.zoom_delta() as f64, i.smooth_scroll_delta.x, i.pointer.hover_pos()));
        let Some(p) = pointer.filter(|_| area.contains_pointer()) else { return };
        let by = if area.dragged_by(egui::PointerButton::Middle) { area.drag_delta().x } else { wheel };
        if (zoom, by) == (1.0, 0.0) {
            return;
        }
        let (_, a, b) = self.key_view.filter(|v| v.0 == r).unwrap_or((r, 0.0, 1.0));
        let (a, b) = (a - (by / axis.rect.width()) as f64 * (b - a), b - (by / axis.rect.width()) as f64 * (b - a));
        let at = a + ((p.x - axis.rect.left()) / axis.rect.width()).clamp(0.0, 1.0) as f64 * (b - a);
        // The wheel zooms out to the whole clip, no further.
        let len = ((b - a) / zoom).clamp(self.least_view(r), (b - a).max(1.0));
        let from = at - (at - a) / (b - a) * len;
        let from = if zoom == 1.0 { from } else { from.clamp((1.0 - len).min(0.0), (1.0 - len).max(0.0)) };
        self.show_keys_at(r, from + len / 2.0, len);
    }

    /// The Keyframes panel's title: a button shows the whole clip again.
    fn key_title(&mut self, ui: &mut egui::Ui) {
        title(ui, "Keyframes", |ui| {
            if ui.add_enabled(self.key_view.is_some(), egui::Button::new("Fit")).on_hover_text("Show the whole clip").clicked() {
                self.key_view = None;
            }
            ui.weak("?").on_hover_text("Drag a box to select keys (Ctrl adds) · drag one to move them all · Delete removes them\nCtrl+wheel zooms, middle-drag moves along · click an empty spot to go there");
        });
    }

    /// A box dragged from an empty spot; keys inside it are selected.
    fn key_band(&mut self, ui: &egui::Ui, bg: &egui::Response, spline: bool) -> Option<Rect> {
        let ctrl = ui.input(|i| i.modifiers.command);
        if bg.drag_started_by(egui::PointerButton::Primary) && let Some(p) = ui.input(|i| i.pointer.press_origin()) {
            self.key_box = Some((spline, p, if ctrl { self.key_sel.clone() } else { Vec::new() }));
        }
        let (_, from, base) = self.key_box.as_ref().filter(|b| b.0 == spline)?;
        let Some(p) = ui.input(|i| i.pointer.interact_pos()).filter(|_| ui.input(|i| i.pointer.primary_down())) else {
            self.key_box = None;
            return None;
        };
        self.key_sel = base.clone(); // those in the box are added as they're drawn
        Some(Rect::from_two_pos(*from, p))
    }

    /// What pressing a key does: select it (Ctrl adds or takes away), or begin to drag all that are selected.
    fn press_key(&mut self, ui: &egui::Ui, resp: &egui::Response, comp: &Comp, key: KeySel, v: f32, range: Option<(f32, f32)>) {
        let on = self.key_sel.iter().position(|k| *k == key);
        if resp.drag_started_by(egui::PointerButton::Primary) {
            if on.is_none() {
                self.key_sel = vec![key.clone()];
            }
            self.key_drag = Some(KeyDrag { before: comp.clone(), sel: self.key_sel.iter().filter(|k| range.is_none() || k.0 == key.0).cloned().collect(), t: key.2, v, range });
        } else if resp.clicked() {
            match on {
                Some(i) if ui.input(|i| i.modifiers.command) => _ = self.key_sel.remove(i),
                None if ui.input(|i| i.modifiers.command) => self.key_sel.push(key),
                _ => self.key_sel = vec![key],
            }
        } else if resp.secondary_clicked() && on.is_none() {
            self.key_sel = vec![key];
        }
    }

    fn apply_many(&mut self, comp: &mut Comp, act: Option<Option<Interp>>) {
        match act {
            Some(Some(i)) => _ = ease(comp, &self.key_sel, i),
            Some(None) => delete_all(comp, &std::mem::take(&mut self.key_sel)),
            None => {}
        }
    }

    fn keyframes_ui(&mut self, ui: &mut egui::Ui, r: ClipRef, comp: &mut Comp) {
        self.key_title(ui);
        // Rows: each animated node (all its keys), then its lanes.
        let rows: Vec<(u32, Option<Lane>)> = comp
            .nodes
            .iter()
            .filter(|n| n.animated() || Some(n.id) == self.comp_sel)
            .flat_map(|n| std::iter::once((n.id, None)).chain(lanes(n).into_iter().map(|l| (n.id, Some(l)))))
            .collect();
        let (full, bg) = ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
        let p = ui.painter_at(full);
        p.rect_filled(full, 0.0, super::widgets::PANEL);
        let names = Rect::from_min_max(full.min, pos2(full.left() + 150.0, full.bottom()));
        let Some(axis) = self.axis(r, Rect::from_min_max(pos2(names.right() + 8.0, full.top()), pos2(full.right() - 8.0, full.bottom()))) else { return };
        p.rect_filled(names, 0.0, super::widgets::STRIP);
        self.key_zoom(ui, r, &bg, &axis);
        if rows.iter().all(|r| r.1.is_none()) {
            p.text(axis.rect.center(), Align2::CENTER_CENTER, "Click ◇ beside a value in the Inspector to animate it", FontId::proportional(12.0), Color32::from_gray(110));
        }
        axis.paint_markers(&p, full.top());
        const ROW: f32 = 20.0;
        let wheel = if bg.contains_pointer() { ui.input(|i| i.smooth_scroll_delta.y) } else { 0.0 };
        self.key_scroll = (self.key_scroll - wheel).clamp(0.0, (rows.len() as f32 * ROW + 8.0 - full.height()).max(0.0));
        let band = self.key_band(ui, &bg, false);
        let mut many = None;
        for (i, (id, lane)) in rows.iter().enumerate() {
            let y = full.top() + 4.0 + i as f32 * ROW + ROW / 2.0 - self.key_scroll;
            if y > full.bottom() || y < full.top() {
                continue;
            }
            let Some(n) = comp.node(*id) else { continue };
            let (label, indent, color) = match lane {
                None => (n.name.clone(), 6.0, Color32::from_gray(225)),
                Some(l) if l.joined => (format!("{} ({})", l.label, l.names.len()), 20.0, Color32::from_gray(160)),
                Some(l) => (l.label.clone(), 20.0, Color32::from_gray(160)),
            };
            p.text(pos2(names.left() + indent, y), Align2::LEFT_CENTER, label, FontId::proportional(12.0), color);
            p.line_segment([pos2(axis.rect.left(), y + ROW / 2.0), pos2(axis.rect.right(), y + ROW / 2.0)], Stroke::new(1.0, Color32::from_gray(34)));
            let lane_names = lane.as_ref().map_or(Vec::new(), |l| l.names.clone());
            for t in key_times(n, &lane_names) {
                let c = pos2(axis.x(t), y);
                if !axis.rect.expand(6.0).contains(c) {
                    continue;
                }
                let resp = ui.interact(Rect::from_center_size(c, vec2(12.0, 12.0)), ui.make_persistent_id(("key", *id, &lane_names, t)), Sense::click_and_drag()).on_hover_and_drag_cursor(egui::CursorIcon::ResizeHorizontal);
                let key = (*id, lane_names.clone(), t);
                if band.is_some_and(|b| b.contains(c)) && !self.key_sel.contains(&key) {
                    self.key_sel.push(key.clone());
                }
                let selected = self.key_sel.contains(&key);
                diamond(&p, c, if lane.is_none() { 6.0 } else { 5.0 }, if lane.is_none() { ACCENT } else { Color32::from_gray(200) }, selected);
                self.press_key(ui, &resp, comp, key, 0.0, None);
                let n = comp.node_mut(*id).unwrap();
                resp.context_menu(|ui| if self.key_sel.len() > 1 { many = many_menu(ui, self.key_sel.len()).or(many) } else { key_menu(ui, n, lane.as_ref(), t) });
            }
        }
        self.apply_many(comp, many);
        if let (Some(pos), Some(d)) = (ui.input(|i| i.pointer.interact_pos()), self.key_drag.clone().filter(|d| d.range.is_none())) {
            self.drag_keys(r, comp, &d, axis.t(pos.x), None);
        }
        if axis.shows(axis.now) {
            axis.paint(&p);
        }
        if let Some(b) = band {
            p.rect(b, 0.0, ACCENT.gamma_multiply(0.12), Stroke::new(1.0, ACCENT), StrokeKind::Inside);
        }
        if bg.clicked() {
            self.key_sel.clear();
        }
        if bg.clicked()
            && let Some(pos) = bg.interact_pointer_pos().filter(|q| axis.rect.contains(*q))
        {
            self.seek_clip(r, axis.t(pos.x));
        }
    }

    /// Show `len` of the clip (1: all of it) around `mid` in the key panels.
    fn show_keys_at(&mut self, r: ClipRef, mid: f64, len: f64) {
        let len = len.clamp(self.least_view(r), WIDEST);
        let from = (mid - len / 2.0).clamp((1.0 - len).min(0.0), (PAST - len).max(0.0));
        self.key_view = ((from, len) != (0.0, 1.0)).then_some((r, from, from + len));
    }

    /// Down to about ten frames across.
    fn least_view(&self, r: ClipRef) -> f64 {
        self.timeline.get(r).map_or(1.0, |c| self.clip_fps(r).time_of(10) as f64 / c.len().max(1) as f64).min(1.0)
    }

    /// Show values `len` apart around `mid` in the Spline panel; `fit` is what shows all of the curves.
    fn show_values_at(&mut self, r: ClipRef, id: u32, fit: (f32, f32), mid: f32, len: f32) {
        let full = fit.1 - fit.0;
        let len = len.clamp(full / DEEPEST, full * TALLEST);
        let lo = (mid - len / 2.0).clamp(fit.0 - SPARE * full, fit.1 + SPARE * full - len);
        self.spline.rise = Some((r, id, lo, lo + len));
    }

    /// The Spline panel: the picked node's values as a tree, their curves as graphs, and a row of tools for the picked keys.
    fn spline_ui(&mut self, ui: &mut egui::Ui, r: ClipRef, comp: &mut Comp) {
        let (Some(node), Some(clip)) = (self.comp_sel.and_then(|id| comp.node(id)).cloned(), self.timeline.get(r).map(|c| c.file_range())) else {
            title(ui, "Spline", |_| {});
            ui.centered_and_justified(|ui| ui.weak("Select a node to see its animation curves"));
            return;
        };
        let id = node.id;
        let mut lanes = lanes(&node);
        lanes.retain(|l| l.label != SHAPE); // no single value to draw
        // Each single value gets a colour; joined parts are drawn grey (they can't be edited here).
        let all: Vec<String> = lanes.iter().flat_map(|l| l.names.clone()).collect();
        let color = |k: &str| COLORS[all.iter().position(|n| n == k).unwrap_or(0) % COLORS.len()];
        let editable = |k: &str| lanes.iter().any(|l| !l.joined && l.names[0] == k);
        let visible: Vec<String> = all.iter().filter(|k| !self.spline_hidden.contains(*k)).cloned().collect();
        let picked: Vec<KeySel> =
            self.key_sel.iter().filter(|s| s.0 == id && s.1.len() == 1 && editable(&s.1[0]) && node.anim[&s.1[0]].find(s.2).is_some()).cloned().collect();
        let every: Vec<KeySel> = visible.iter().filter(|k| editable(k)).flat_map(|k| node.anim[k].keys.iter().map(|key| (id, vec![k.clone()], key.t))).collect();

        let fit = values_of(&node, &visible, &picked, clip);
        let held = self.key_drag.as_ref().and_then(|d| d.range).or(self.handle_drag.as_ref().map(|d| d.range));
        let rise = self.spline.rise.filter(|v| (v.0, v.1) == (r, id)).map(|v| (v.2, v.3));
        let (lo, hi) = held.or(rise).unwrap_or(fit);
        let (from, to) = self.key_view.filter(|v| v.0 == r).map_or((0.0, 1.0), |v| (v.1, v.2));

        // Title: zoom sliders, what to show, and a menu.
        let (tallest, widest) = ([TALLEST as f64, 1.0 / DEEPEST as f64], [WIDEST, self.least_view(r)]);
        let mut tall = knob(((hi - lo) / (fit.1 - fit.0)) as f64, tallest);
        let mut wide = knob(to - from, widest);
        let was = (tall, wide);
        let (mut show, mut delete) = ("", false);
        title(ui, "Spline", |ui| {
            let room = ui.available_width();
            ui.spacing_mut().item_spacing.x = 4.0;
            let edge = |ui: &mut egui::Ui| {
                let (r, _) = ui.allocate_exact_size(vec2(2.0, STRIP_H), Sense::hover());
                ui.painter().vline(r.center().x, r.y_range(), Stroke::new(1.0, LINE));
            };
            let more = tool_button(ui, "…", false, "More for these curves");
            egui::Popup::menu(&more).id(more.id.with("spline-more")).show(|ui| {
                if ui.add_enabled(!every.is_empty(), egui::Button::new("Select All Keys")).clicked() {
                    self.key_sel = every.clone();
                }
                if ui.button("Show All Curves").clicked() {
                    self.spline_hidden.clear();
                }
                delete = ui.add_enabled(!picked.is_empty(), egui::Button::new("Delete Selected Keys")).clicked();
                for (g, dims) in node.groups().into_iter().filter(|g| g.1.iter().any(|d| node.anim.contains_key(*d))) {
                    if node.split.contains(g) {
                        if ui.button(format!("Join {g}")).on_hover_text(JOIN_TIP).clicked() {
                            comp.node_mut(id).unwrap().join_group(g);
                        }
                    } else if ui.button(format!("Split {g}")).on_hover_text(split_tip(dims)).clicked() {
                        comp.node_mut(id).unwrap().split_group(g);
                    }
                }
                ui.separator();
                ui.weak("Click a key for its handles, drag to move it\nDouble-click a curve to add a key\nDrag a box to select (Ctrl adds)\nCtrl+wheel zooms, middle-drag moves the view");
            });
            edge(ui);
            if tool_button(ui, "cinema", false, "Fit: show the whole clip and all values").clicked() {
                show = "all";
            }
            edge(ui);
            if mode_button(ui, "lens", self.spline.lens.is_some(), "Drag a box to zoom to it").clicked() {
                self.spline.lens = if self.spline.lens.is_some() { None } else { Some(Rect::NOTHING) };
            }
            edge(ui);
            if ui.add_enabled_ui(!picked.is_empty(), |ui| tool_button(ui, "fit_keys", false, "Show the selected keys")).inner.clicked() {
                show = "picked";
            }
            edge(ui);
            if room > 390.0 {
                for (v, ends, icon, tip) in [(&mut wide, widest, "wide", "Zoom in time · double-click: the whole clip"), (&mut tall, tallest, "tall", "Zoom in value · double-click: all values")] {
                    ui.add_space(8.0);
                    thin_slider(ui, 100.0, v, 0.0..=1.0, knob(1.0, ends), Color32::from_gray(146)).on_hover_text(tip);
                    let (i, _) = ui.allocate_exact_size(vec2(20.0, 18.0), Sense::hover());
                    paint_icon(ui.painter(), icon, i.center(), 6.5, Color32::from_gray(125));
                }
            }
        });
        if tall != was.0 {
            self.show_values_at(r, id, fit, (lo + hi) / 2.0, (fit.1 - fit.0) * length(tall, tallest) as f32);
        }
        if wide != was.1 {
            self.show_keys_at(r, (from + to) / 2.0, length(wide, widest));
        }

        let (space, _) = ui.allocate_exact_size(ui.available_size(), Sense::hover());
        let full = Rect::from_min_max(space.min - vec2(8.0, 0.0), space.max + vec2(8.0, 4.0)).intersect(ui.clip_rect());
        let (body, tools) = full.split_top_bottom_at_y(full.bottom() - 36.0);
        let (tree, graph) = body.split_left_right_at_x(body.left() + (body.width() * 0.22).max(166.0).min(body.width() * 0.32));
        let mut side = ui.new_child(egui::UiBuilder::new().id_salt("spline-tree").max_rect(tree));
        side.set_clip_rect(tree.intersect(ui.clip_rect()));
        self.spline_tree(&mut side, &node, &lanes, comp, color);

        let (ruler_h, scale_w, bars) = (28.0, 40.0, 13.0);
        let area = Rect::from_min_max(graph.min, graph.max - vec2(bars, bars));
        let plot = Rect::from_min_max(pos2(area.left() + scale_w, area.top() + ruler_h), area.max);
        let margin = plot.width() * MARGIN as f32;
        let Some(axis) = self.axis(r, plot.shrink2(vec2(margin, 0.0))) else { return };
        let p = ui.painter_at(area);
        p.rect_filled(area, 0.0, PANEL);
        let bg = ui.interact(area, ui.scope_id().with("spline-graph"), Sense::click_and_drag());
        let ruler = ui.interact(area.with_max_y(plot.top()), ui.scope_id().with("spline-ruler"), Sense::click_and_drag());
        self.key_zoom(ui, r, &bg, &axis);
        let y = |v: f32| plot.bottom() - (v - lo) / (hi - lo) * plot.height();
        let v_of = |y: f32| lo + (plot.bottom() - y) / plot.height() * (hi - lo);
        let up = if bg.dragged_by(egui::PointerButton::Middle) { bg.drag_delta().y } else if bg.contains_pointer() { ui.input(|i| i.smooth_scroll_delta.y) } else { 0.0 };
        if up != 0.0 && held.is_none() {
            self.show_values_at(r, id, fit, (lo + hi) / 2.0 + up / plot.height() * (hi - lo), hi - lo);
        }

        // Grid, with a number at each line: frames from the clip's start along the top, values down the left.
        let line = Stroke::new(1.0, Color32::from_rgb(55, 53, 61));
        let first = axis.fps.frame_of(clip.0);
        let per_frame = SEC as f64 * axis.fps.1 as f64 / axis.fps.0 as f64 * axis.rect.width() as f64 / (axis.t1 - axis.t0).max(1) as f64;
        let step = round_step((30.0 / per_frame).max(1.0));
        let zero = axis.x(axis.fps.time_of(first)) as f64;
        let nth = |x: f32| (x as f64 - zero) / per_frame / step;
        let frames: Vec<(f32, String)> = (nth(plot.left()).ceil() as i64..=nth(plot.right()).floor() as i64).map(|n| n * step as i64).map(|n| ((zero + n as f64 * per_frame) as f32, n.to_string())).collect();
        let step = round_step(13.0 * (hi - lo) as f64 / plot.height().max(1.0) as f64);
        let decimals = (-step.log10().floor()).max(0.0) as usize;
        let values: Vec<(f32, String)> = ((lo as f64 / step).ceil() as i64..=(v_of(area.top()) as f64 / step).floor() as i64).map(|n| n as f64 * step).map(|v| (y(v as f32), format!("{v:.decimals$}"))).collect();
        frames.iter().for_each(|f| _ = p.vline(f.0, area.y_range(), line));
        values.iter().for_each(|v| _ = p.hline(area.x_range(), v.0, line));

        let inside = p.with_clip_rect(p.clip_rect().intersect(area.with_min_x(plot.left())));
        let lit = |k: &str| color(k).lerp_to_gamma(Color32::from_rgb(228, 226, 234), 0.6);
        for k in &visible {
            // Every other pixel, and both sides of each key: a held value steps straight up.
            let c = &node.anim[k];
            let mut times: Vec<i64> = (0..=(plot.width() / 2.0) as i64).map(|i| axis.time(plot.left() + i as f32 * 2.0)).chain([axis.time(plot.right())]).collect();
            times.extend(c.keys.iter().flat_map(|k| [k.t - 1, k.t]).filter(|t| (axis.time(plot.left())..=axis.time(plot.right())).contains(t)));
            times.sort_unstable();
            let line = times.into_iter().map(|t| pos2(axis.x(t), y(c.value(t).unwrap_or(0.0)))).collect();
            inside.add(egui::Shape::line(line, if editable(k) { Stroke::new(1.2, lit(k)) } else { Stroke::new(1.0, Color32::from_gray(100)) }));
        }
        if visible.is_empty() {
            let msg = if all.is_empty() { "This node has no animated values" } else { "Every curve is hidden" };
            p.text(plot.center(), Align2::CENTER_CENTER, msg, FontId::proportional(12.0), Color32::from_gray(130));
        }
        shade(&p, area.with_max_x(area.left() + scale_w + 10.0), false);
        shade(&p, area.with_max_y(plot.top()), true);
        let small = FontId::proportional(10.5);
        frames.iter().for_each(|(x, n)| _ = p.text(pos2(x + 4.0, area.top() + 10.0), Align2::LEFT_CENTER, n, small.clone(), Color32::from_rgb(116, 118, 124)));
        values.iter().filter(|v| v.0 > plot.top() + 6.0).for_each(|(y, v)| _ = p.text(pos2(area.left() + 8.0, y - 7.0), Align2::LEFT_CENTER, v, small.clone(), Color32::from_rgb(116, 118, 124)));
        axis.paint_markers(&inside, area.top() + 1.0);
        let x = axis.x(axis.now);
        inside.vline(x, area.y_range(), Stroke::new(2.0, Color32::from_rgb(78, 28, 25)));
        inside.add(egui::Shape::convex_polygon([(-6.5, 1.0), (6.5, 1.0), (6.5, 7.5), (0.0, 14.0), (-6.5, 7.5)].map(|(dx, dy)| pos2(x + dx, area.top() + dy)).to_vec(), ACCENT, Stroke::NONE));

        let band = self.key_band(ui, &bg, true);
        let mut many = None;
        let p = inside.with_clip_rect(inside.clip_rect().intersect(plot));
        // Keys of single values: drag in time and value, click for their handles.
        for k in visible.iter().filter(|k| editable(k)) {
            for key in &node.anim[k].keys {
                let c = pos2(axis.x(key.t), y(key.v));
                if !plot.expand(4.0).contains(c) {
                    continue;
                }
                let names = vec![k.clone()];
                let this = (id, names.clone(), key.t);
                if band.is_some_and(|b| b.contains(c)) && !self.key_sel.contains(&this) {
                    self.key_sel.push(this.clone());
                }
                let resp = ui.interact(Rect::from_center_size(c, vec2(12.0, 12.0)), ui.make_persistent_id(("spline-key", id, k.as_str(), key.t)), Sense::click_and_drag()).on_hover_and_drag_cursor(egui::CursorIcon::Move);
                let on = self.key_sel.contains(&this) || resp.hovered();
                hollow(&p, c, if on { 6.0 } else { 5.0 }, if on { Color32::WHITE } else { lit(k) });
                self.press_key(ui, &resp, comp, this, key.v, Some((lo, hi)));
                let lane = Lane { label: k.clone(), names, joined: false };
                let n = comp.node_mut(id).unwrap();
                resp.context_menu(|ui| if self.key_sel.len() > 1 { many = many_menu(ui, self.key_sel.len()).or(many) } else { key_menu(ui, n, Some(&lane), key.t) });
            }
        }
        // Handles of the selected ones. Drawn over the keys, so one that's pulled in can be got out again.
        let per = axis.rect.width() / (axis.t1 - axis.t0).max(1) as f32;
        for (_, names, t) in picked.iter().filter(|s| visible.contains(&s.1[0]) && self.key_drag.is_none()) {
            let c = &node.anim[&names[0]];
            let Some(i) = c.find(*t) else { continue };
            let from = pos2(axis.x(*t), y(c.keys[i].v));
            for side in 0..2 {
                let Some(h) = c.handle(i, side) else { continue };
                let at = pos2(from.x + h[0] * per, y(c.keys[i].v + h[1]));
                let resp = ui.interact(Rect::from_center_size(at, vec2(14.0, 14.0)).intersect(plot.expand(4.0)), ui.make_persistent_id(("spline-handle", id, &names[0], *t, side)), Sense::drag()).on_hover_and_drag_cursor(egui::CursorIcon::Move).on_hover_text("Pull to shape the curve. Hold Alt to pull this side by itself.");
                let on = resp.hovered() || self.handle_drag.as_ref().is_some_and(|d| (&d.name, d.key, d.side) == (&names[0], i, side));
                let (near, line) = (from.lerp(at, 0.25), Stroke::new(1.0, lit(&names[0])));
                p.extend(egui::Shape::dashed_line(&[near, from], line, 3.0, 4.0));
                p.line_segment([near, at], line);
                hollow(&p, at, if on { 6.0 } else { 5.0 }, if on { Color32::WHITE } else { lit(&names[0]) });
                if resp.drag_started_by(egui::PointerButton::Primary) {
                    self.handle_drag = Some(HandleDrag { both: c.even(i) && !ui.input(|i| i.modifiers.alt), before: c.clone(), name: names[0].clone(), key: i, side, range: (lo, hi) });
                }
            }
        }
        let pointer = ui.input(|i| i.pointer.interact_pos());
        if let (Some(d), Some(pos)) = (&self.handle_drag, pointer)
            && let Some(c) = comp.node_mut(id).and_then(|n| n.anim.get_mut(&d.name))
        {
            let (mut new, key) = (d.before.clone(), d.before.keys[d.key]);
            new.pull(d.key, d.side, [(pos.x - axis.x(key.t)) / per, v_of(pos.y) - key.v], d.both);
            *c = new;
        }
        self.apply_many(comp, many);
        if let Some(b) = band {
            p.rect(b, 0.0, ACCENT.gamma_multiply(0.12), Stroke::new(1.0, ACCENT), StrokeKind::Inside);
        }
        if let (Some(pos), Some(d)) = (pointer, self.key_drag.clone().filter(|d| d.range.is_some())) {
            self.drag_keys(r, comp, &d, axis.t(pos.x), Some(v_of(pos.y)));
        }
        if (ruler.dragged_by(egui::PointerButton::Primary) || ruler.clicked())
            && let Some(pos) = ruler.interact_pointer_pos()
        {
            self.seek_clip(r, axis.t(pos.x));
        } else if bg.double_clicked()
            && let Some(pos) = bg.interact_pointer_pos()
        {
            // A double-click near a single value's curve adds a key on it.
            let t = axis.t(pos.x);
            let value = |k: &String| node.anim[k].value(t).unwrap_or(0.0);
            let near = visible.iter().filter(|k| editable(k)).min_by(|a, b| (y(value(a)) - pos.y).abs().total_cmp(&(y(value(b)) - pos.y).abs()));
            if let Some(k) = near.filter(|k| (y(value(k)) - pos.y).abs() < 14.0) {
                comp.node_mut(id).unwrap().anim.get_mut(k).unwrap().set(t, value(k));
                self.key_sel = vec![(id, vec![k.clone()], t)];
            }
        } else if bg.clicked()
            && let Some(pos) = bg.interact_pointer_pos()
        {
            self.key_sel.clear();
            self.seek_clip(r, axis.t(pos.x));
        }

        // Over everything while it's on: the box to zoom to.
        if let Some(b) = self.spline.lens {
            let resp = ui.interact(plot, ui.scope_id().with("spline-lens"), Sense::drag()).on_hover_cursor(egui::CursorIcon::Crosshair);
            if resp.drag_stopped() {
                self.spline.lens = None;
                if b.width() > 3.0 && b.height() > 3.0 {
                    let part = |x: f32| from + ((x - axis.rect.left()) / axis.rect.width()) as f64 * (to - from);
                    self.show_keys_at(r, part(b.center().x), (part(b.right()) - part(b.left())) * (1.0 - 2.0 * MARGIN));
                    self.show_values_at(r, id, fit, v_of(b.center().y), v_of(b.top()) - v_of(b.bottom()));
                }
            } else if let (true, Some(from), Some(to)) = (resp.dragged(), ui.input(|i| i.pointer.press_origin()), pointer) {
                let b = Rect::from_two_pos(from, to).intersect(plot);
                self.spline.lens = Some(b);
                p.rect(b, 0.0, Color32::from_white_alpha(12), Stroke::new(1.0, Color32::from_gray(200)), StrokeKind::Inside);
            }
        }
        match show {
            "all" => (self.key_view, self.spline.rise) = (None, None),
            "picked" => {
                let at = |t: i64| (t - clip.0) as f64 / (clip.1 - clip.0).max(1) as f64;
                let ends = (picked.iter().map(|s| s.2).min().unwrap_or(0), picked.iter().map(|s| s.2).max().unwrap_or(0));
                self.show_keys_at(r, (at(ends.0) + at(ends.1)) / 2.0, at(ends.1) - at(ends.0));
                let vs = picked.iter().filter_map(|s| node.anim[&s.1[0]].value(s.2));
                let (lo, hi) = roomy(vs.fold((f32::MAX, f32::MIN), |(lo, hi), v| (lo.min(v), hi.max(v))));
                self.show_values_at(r, id, fit, (lo + hi) / 2.0, hi - lo);
            }
            _ => {}
        }

        // Upright, up is more: the bar counts from the top.
        let spare = SPARE * (fit.1 - fit.0);
        let track = Rect::from_min_max(pos2(area.right(), area.top()), pos2(graph.right(), area.bottom()));
        if let Some(top) = scroll_bar(ui, "spline-values", track, true, [-hi as f64, -lo as f64], [(-fit.1 - spare) as f64, (-fit.0 + spare) as f64]) {
            self.show_values_at(r, id, fit, -top as f32 - (hi - lo) / 2.0, hi - lo);
        }
        let track = Rect::from_min_max(pos2(plot.left(), area.bottom()), pos2(area.right(), graph.bottom()));
        if let Some(start) = scroll_bar(ui, "spline-times", track, false, [from, to], [from.min(0.0), to.max(PAST)]) {
            self.show_keys_at(r, start + (to - from) / 2.0, to - from);
        }
        self.spline_tools(ui, tools, r, comp, &node, &picked, &every);
        if delete {
            delete_all(comp, &picked);
            self.key_sel.clear();
        }
    }

    /// The Spline panel's left side: the node and its values, each with a box to show or hide its curve.
    fn spline_tree(&mut self, ui: &mut egui::Ui, node: &Node, lanes: &[Lane], comp: &mut Comp, color: impl Fn(&str) -> Color32) {
        dark_edges(ui);
        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
        let text = |s: &str| RichText::new(s).color(Color32::from_rgb(150, 147, 157));
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            ui.add_space(26.0);
            // Shows (or hides) the curves of these values.
            let mut row = |ui: &mut egui::Ui, name: &str, of: &[&Lane]| {
                let names = || of.iter().flat_map(|l| &l.names);
                let mut on = names().any(|n| !self.spline_hidden.contains(n));
                let resp = ui.checkbox(&mut on, text(name)).on_hover_text("Show or hide in the graph");
                if resp.changed() {
                    for n in names() {
                        if on { _ = self.spline_hidden.remove(n) } else { _ = self.spline_hidden.insert(n.clone()) }
                    }
                }
                resp
            };
            ui.horizontal(|ui| {
                let (r, arrow) = ui.allocate_exact_size(vec2(18.0, 20.0), Sense::click());
                let (c, d) = (r.center() + vec2(1.0, 0.0), if self.spline.fold { [vec2(-2.0, -4.0), vec2(2.0, 0.0), vec2(-2.0, 4.0)] } else { [vec2(-4.0, -2.0), vec2(0.0, 2.0), vec2(4.0, -2.0)] });
                ui.painter().add(egui::Shape::line(d.map(|d| c + d).to_vec(), Stroke::new(1.3, Color32::from_gray(if arrow.hovered() { 225 } else { 140 }))));
                arrow.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "Fold"));
                if arrow.clicked() {
                    self.spline.fold ^= true;
                }
                row(ui, &node.name, &lanes.iter().collect::<Vec<_>>());
            });
            if self.spline.fold {
                return;
            }
            for l in lanes {
                ui.horizontal(|ui| {
                    ui.add_space(if ui.available_width() > 200.0 { 38.0 } else { 26.0 });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.add_space(6.0);
                        if l.joined {
                            if ui.small_button("Split").on_hover_text(split_tip(&l.names)).clicked() {
                                comp.node_mut(node.id).unwrap().split_group(&l.label);
                            }
                        } else {
                            let (dot, _) = ui.allocate_exact_size(vec2(12.0, 20.0), Sense::hover());
                            ui.painter().circle_filled(dot.center(), 5.5, color(&l.label));
                        }
                        let resp = ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| row(ui, &l.label, &[l])).inner;
                        let group = node.groups().into_iter().find(|g| node.split.contains(g.0) && g.1.contains(&l.label.as_str()));
                        if let Some((g, _)) = group {
                            resp.context_menu(|ui| {
                                if ui.button(format!("Join {g}")).on_hover_text(JOIN_TIP).clicked() {
                                    comp.node_mut(node.id).unwrap().join_group(g);
                                }
                            });
                        }
                    });
                });
            }
        });
    }

    /// The row under the graph: how the picked keys travel on, picking and adding keys, and their time and value as numbers.
    #[allow(clippy::too_many_arguments)]
    fn spline_tools(&mut self, ui: &mut egui::Ui, rect: Rect, r: ClipRef, comp: &mut Comp, node: &Node, picked: &[KeySel], every: &[KeySel]) {
        let p = ui.painter_at(rect);
        p.rect_filled(rect, 0.0, PANEL);
        p.hline(rect.x_range(), rect.top(), Stroke::new(1.0, LINE));
        let row = |layout| egui::UiBuilder::new().max_rect(rect.shrink2(vec2(12.0, 0.0))).layout(layout);
        let (roomy, menus) = (rect.width() > 580.0, rect.width() > 500.0);
        let mut ui2 = ui.new_child(row(egui::Layout::right_to_left(egui::Align::Center)).id_salt("spline-fields"));
        dark_edges(&mut ui2);
        ui2.spacing_mut().item_spacing.x = if roomy { 10.0 } else { 5.0 };
        for side in [1, 0] {
            self.key_field(&mut ui2, r, comp, node, picked, side);
            if menus {
                let (name, offset) = [("Time", "Time Offset"), ("Value", "Value Offset")][side];
                let on = &mut self.spline.offset[side];
                egui::ComboBox::from_id_salt(("spline-way", side)).width(74.0).selected_text(if *on { "Offset" } else { name }).show_ui(&mut ui2, |ui| {
                    ui.selectable_value(on, false, name).on_hover_text("Where the selected key is. With several selected the first one goes there, and the others along with it");
                    ui.selectable_value(on, true, offset).on_hover_text("How much further the selected keys go");
                });
            }
        }
        let mut ui = ui.new_child(row(egui::Layout::left_to_right(egui::Align::Center)).id_salt("spline-ways"));
        ui.set_clip_rect(rect.with_max_x(ui2.min_rect().left() - 4.0).intersect(ui.clip_rect()));
        ui.spacing_mut().item_spacing.x = if roomy { 9.0 } else { 0.0 };
        let way = |s: &KeySel| node.anim[&s.1[0]].find(s.2).map(|i| node.anim[&s.1[0]].keys[i]).filter(|k| k.bend[1].is_none()).map(|k| k.interp);
        ui.add_enabled_ui(!picked.is_empty(), |ui| {
            for (i, icon, tip) in [
                (Interp::Smooth, "spline", "Smooth: ease out of the selected keys and into the next"),
                (Interp::Linear, "linear", "Linear: go straight on from the selected keys"),
                (Interp::Hold, "hold", "Hold: keep the value until the next key"),
            ] {
                if tool_button(ui, icon, !picked.is_empty() && picked.iter().all(|s| way(s) == Some(i)), tip).clicked() {
                    ease(comp, picked, i);
                }
            }
        });
        ui.add_enabled_ui(!every.is_empty(), |ui| {
            if tool_button(ui, "pick_keys", false, "Select all keys of the curves shown").clicked() {
                self.key_sel = every.to_vec();
            }
            if tool_button(ui, "add_key", false, "Add a key to the curves shown, at the playhead").clicked() {
                let t = self.key_time(r, &node.op, self.timeline_mon.playhead);
                let mut names: Vec<_> = every.iter().map(|s| s.1.clone()).collect();
                names.dedup();
                for name in &names {
                    let c = comp.node_mut(node.id).unwrap().anim.get_mut(&name[0]).unwrap();
                    c.set(t, c.value(t).unwrap_or(0.0));
                }
                self.key_sel = names.into_iter().map(|n| (node.id, n, t)).collect();
            }
        });
    }

    /// The box with the picked keys' time (`side` 0, in frames from the clip's start) or value (1), or how much further to put them.
    fn key_field(&mut self, ui: &mut egui::Ui, r: ClipRef, comp: &mut Comp, node: &Node, picked: &[KeySel], side: usize) {
        let first = picked.iter().min_by_key(|s| s.2);
        let key = first.and_then(|s| node.anim[&s.1[0]].keys.iter().find(|k| k.t == s.2)).copied();
        let (t, v) = key.map_or((0, 0.0), |k| (k.t, k.v));
        let fps = self.clip_fps(r);
        let start = self.timeline.get(r).map_or(0, |c| fps.frame_of(c.file_range().0));
        let frames = |t: i64| t as f64 * fps.0 as f64 / (fps.1 as f64 * SEC as f64);
        let was = self.spline.nudge.as_ref().filter(|_| self.spline.offset[side]).map_or((t, v), |d| (d.t, d.v));
        let shown = match (key, self.spline.offset[side], side) {
            (None, ..) => 0.0,
            (_, true, 0) => frames(t - was.0),
            (_, true, _) => (v - was.1) as f64,
            (_, _, 0) => frames(t) - start as f64,
            _ => v as f64,
        };
        let mut new = shown;
        let speed = if side == 0 { 0.2 } else { (v.abs() as f64 / 200.0).max(0.01) };
        let field = egui::DragValue::new(&mut new).speed(speed).max_decimals(if side == 0 { 1 } else { 3 }).update_while_editing(false).custom_formatter(|v, _| {
            let s = format!("{v:.3}");
            s.strip_suffix("00").or(s.strip_suffix('0')).unwrap_or(&s).to_string()
        });
        let tip = ["The selected key's frame, counted from the clip's start", "The selected key's value"][side];
        let resp = ui.add_enabled_ui(key.is_some(), |ui| ui.add_sized([74.0, 22.0], field)).inner.on_hover_text(tip);
        if resp.drag_started() {
            self.spline.nudge = Some(KeyDrag { before: comp.clone(), sel: picked.to_vec(), t, v, range: None });
        }
        // Opening the box and leaving it again changes nothing, though it shows fewer digits than there are.
        if resp.changed() && new.is_finite() && (new - shown).abs() > [0.0501, 0.000501][side] {
            let d = self.spline.nudge.clone().unwrap_or_else(|| KeyDrag { before: comp.clone(), sel: picked.to_vec(), t, v, range: None });
            let (n, offset) = (new.round() as i64, self.spline.offset[side]);
            match side {
                0 => self.drag_keys(r, comp, &d, if offset { d.t + fps.time_of(n) } else { fps.time_of(start + n) }, None),
                _ => self.drag_keys(r, comp, &d, d.t, Some(if offset { d.v + new as f32 } else { new as f32 })),
            }
        }
    }
}

/// How far a key panel zooms out, and scrolls past the clip's end (1: the clip); and the room beside the clip in the Spline panel.
const WIDEST: f64 = 1.6;
const PAST: f64 = 1.2;
const MARGIN: f64 = 0.083;
/// The same for values, by what shows all of them: out, in, and room over and under them.
const TALLEST: f32 = 2.0;
const DEEPEST: f32 = 30.0;
const SPARE: f32 = 1.25;

const JOIN_TIP: &str = "Key the parts together again (their keys are lined up; the motion doesn't change)";

fn split_tip(parts: &[impl AsRef<str>]) -> String {
    format!("These parts move as one. Splitting gives {} curves of their own, so you can ease them", parts.iter().map(|p| p.as_ref()).collect::<Vec<_>>().join(", "))
}

/// Where a zoom slider's knob (0..1) is while `len` shows, from the most to the least that can: each step zooms by the same factor.
fn knob(len: f64, [most, least]: [f64; 2]) -> f32 {
    ((most / len).ln() / (most / least).ln()) as f32
}

fn length(knob: f32, [most, least]: [f64; 2]) -> f64 {
    most * (least / most).powf(knob as f64)
}

/// A range of values with some room over and under it.
fn roomy((lo, hi): (f32, f32)) -> (f32, f32) {
    let pad = ((hi - lo) * 0.1).max(0.05 * hi.abs().max(1.0));
    (lo - pad, hi + pad)
}

/// The values the curves `names` go through in the clip, and the handles of the picked keys.
fn values_of(n: &Node, names: &[String], picked: &[KeySel], (a, b): (i64, i64)) -> (f32, f32) {
    let (mut lo, mut hi) = (f32::MAX, f32::MIN);
    let mut add = |v: f32| (lo, hi) = (lo.min(v), hi.max(v));
    for (k, c) in names.iter().filter_map(|k| Some((k, n.anim.get(k)?))) {
        (0..=200).filter_map(|i| c.value(a + (b - a) * i / 200)).for_each(&mut add);
        c.keys.iter().filter(|k| (a..=b).contains(&k.t)).for_each(|k| add(k.v));
        for i in picked.iter().filter(|s| s.1[0] == *k && (a..=b).contains(&s.2)).filter_map(|s| c.find(s.2)) {
            (0..2).filter_map(|side| c.handle(i, side)).for_each(|h| add(c.keys[i].v + h[1]));
        }
    }
    if lo > hi { (0.0, 1.0) } else { roomy((lo, hi)) }
}

/// The least of 1, 2, 5, 10, 20, 50 ... (or 0.5, 0.2 ...) that's at least `least`.
fn round_step(least: f64) -> f64 {
    let ten = 10f64.powf(least.log10().floor());
    [1.0, 2.0, 5.0].map(|k| k * ten).into_iter().find(|s| *s >= least * 0.999).unwrap_or(ten * 10.0)
}

/// A key or the end of a handle: a small hollow square.
fn hollow(p: &egui::Painter, c: Pos2, size: f32, color: Color32) {
    p.rect(Rect::from_center_size(c, vec2(size, size)), 0.0, PANEL, Stroke::new(1.0, color), StrokeKind::Middle);
}

/// Darkens `r` from its top (`down`) or its left, fading out to the other side.
fn shade(p: &egui::Painter, r: Rect, down: bool) {
    let dark = Color32::from_rgba_premultiplied(18, 17, 21, 225);
    let (b, c) = if down { (dark, Color32::TRANSPARENT) } else { (Color32::TRANSPARENT, dark) };
    let mut m = egui::Mesh::default();
    for (at, color) in [(r.left_top(), dark), (r.right_top(), b), (r.right_bottom(), Color32::TRANSPARENT), (r.left_bottom(), c)] {
        m.colored_vertex(at, color);
    }
    m.add_triangle(0, 1, 2);
    m.add_triangle(0, 2, 3);
    p.add(m);
}

/// Boxes with nearly black edges, as beside and under the graph.
fn dark_edges(ui: &mut egui::Ui) {
    ui.visuals_mut().widgets.inactive.bg_stroke.color = Color32::from_gray(13);
}

/// A thin scrollbar: `view` is the part of `all` that shows. Gives the new part's start while it's dragged.
fn scroll_bar(ui: &mut egui::Ui, id: &str, track: Rect, upright: bool, view: [f64; 2], all: [f64; 2]) -> Option<f64> {
    let resp = ui.interact(track, ui.scope_id().with(id), Sense::click_and_drag());
    let track = track.shrink(3.0);
    let (from, room) = if upright { (track.top(), track.height()) } else { (track.left(), track.width()) };
    let at = |v: f64| from + ((v - all[0]) / (all[1] - all[0])) as f32 * room;
    let (a, b) = (at(view[0]), at(view[1]).max(at(view[0]) + 14.0));
    let thumb = if upright { track.with_min_y(a).with_max_y(b) } else { track.with_min_x(a).with_max_x(b) };
    round_fill(ui.painter(), thumb, 3.5, Color32::from_gray(if resp.hovered() || resp.dragged() { 96 } else { 72 }));
    let (pos, by) = (resp.interact_pointer_pos()?, resp.drag_delta());
    let (pos, by) = if upright { (pos.y, by.y) } else { (pos.x, by.x) };
    // A press beside it brings its middle there.
    let by = if ui.input(|i| i.pointer.primary_pressed()) && !(a..=b).contains(&pos) { pos - (a + b) / 2.0 } else { by };
    (by != 0.0).then(|| view[0] + (by / room) as f64 * (all[1] - all[0]))
}
