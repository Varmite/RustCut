//! Compose page animation panels: Keyframes (a dope sheet of every animated value) and Spline (the selected
//! node's curves as graphs). Both work in the clip's source time, snapped to frames.
//!
//! Multi-part values (Center X/Y, Color R/G/B/A) start joined: one lane, keyed as one, and they can't be
//! eased. Split them to get one curve per part, each with its own keys and easing; Join lines them up again.

use std::collections::BTreeMap;

use eframe::egui::{self, Align2, Color32, FontId, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, pos2, vec2};

use super::{ACCENT, App};
use crate::anim::{Curve, Interp};
use crate::comp::{Comp, Node, Op, SHAPE};
use crate::monitor::Fps;
use crate::timeline::ClipRef;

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
    Color32::from_rgb(240, 150, 70),
    Color32::from_rgb(90, 170, 250),
    Color32::from_rgb(120, 210, 110),
    Color32::from_rgb(235, 110, 170),
    Color32::from_rgb(230, 210, 80),
    Color32::from_rgb(170, 130, 240),
    Color32::from_rgb(80, 210, 200),
    Color32::from_rgb(230, 80, 80),
];

/// The clip's source range, the playhead in it, and its frame rate: the panels' time axis.
struct Axis {
    t0: i64,
    t1: i64,
    now: i64,
    fps: Fps,
    rect: Rect,
}

impl Axis {
    fn x(&self, t: i64) -> f32 {
        self.rect.left() + (t - self.t0) as f32 / (self.t1 - self.t0).max(1) as f32 * self.rect.width()
    }
    fn t(&self, x: f32) -> i64 {
        let t = self.t0 + ((x - self.rect.left()) / self.rect.width() * (self.t1 - self.t0) as f32) as i64;
        self.fps.snap(t.clamp(self.t0, self.t1 - 1))
    }
    fn shows(&self, t: i64) -> bool {
        (self.t0..=self.t1).contains(&t)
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
        Some(Axis { t0, t1, now: fps.snap(self.clip_time(r)), fps, rect })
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
            (self.key_drag, self.handle_drag) = (None, None);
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
        self.status = match ease(&mut comp, &self.key_sel, i) {
            0 if self.key_sel.is_empty() => "Select keys in the Keyframes or Spline panel first".into(),
            0 => "Joined values can't be eased; split them first".into(),
            n => format!("{n} key(s): {}", i.label()),
        };
        self.set_comp(r, comp);
    }

    /// Move the dragged keys along: the one that was grabbed goes to the frame `to`, and to the value `v` (Spline
    /// panel; joined values keep theirs). Never onto another key of the same value, nor out of the clip.
    fn drag_keys(&mut self, r: ClipRef, comp: &mut Comp, to: i64, v: Option<f32>) {
        let (Some(d), Some(c)) = (&self.key_drag, self.timeline.get(r)) else { return };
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
        let by = (to - d.t).max(fps.snap(a) - first).min(fps.snap(b - 1) - last);
        let mut new = d.before.clone();
        for n in &mut new.nodes {
            let single: Vec<String> = n.anim.keys().filter(|k| n.joined_group(k).is_none()).cloned().collect();
            for (name, c) in &mut n.anim {
                let goes = |t: i64| moving.contains(&(n.id, name.clone(), t));
                for k in c.keys.iter_mut().filter(|k| goes(k.t)) {
                    k.t = fps.snap(k.t + by);
                    k.v += v.filter(|_| single.contains(name)).map_or(0.0, |v| v - d.v);
                }
                c.keys.sort_by_key(|k| k.t);
                if c.keys.windows(2).any(|k| k[0].t == k[1].t) {
                    return;
                }
            }
            if let Op::Polygon(p) = &mut n.op {
                let count = p.keys.len();
                p.keys = std::mem::take(&mut p.keys).into_iter().map(|(t, s)| (if moving.contains(&(n.id, SHAPE.into(), t)) { fps.snap(t + by) } else { t }, s)).collect();
                if p.keys.len() < count {
                    return;
                }
            }
        }
        *comp = new;
        self.key_sel = d.sel.iter().map(|(id, names, t)| (*id, names.clone(), fps.snap(t + by))).collect();
    }

    /// Ctrl+wheel zooms the panels round the pointer, middle-drag and a sideways wheel move along the clip.
    fn key_zoom(&mut self, ui: &egui::Ui, r: ClipRef, area: &egui::Response, axis: &Axis) {
        let (zoom, wheel, pointer) = ui.input(|i| (i.zoom_delta() as f64, i.smooth_scroll_delta.x, i.pointer.hover_pos()));
        let Some(p) = pointer.filter(|_| area.contains_pointer()) else { return };
        let (_, a, b) = self.key_view.filter(|v| v.0 == r).unwrap_or((r, 0.0, 1.0));
        let by = if area.dragged_by(egui::PointerButton::Middle) { area.drag_delta().x } else { wheel };
        let (a, b) = (a - (by / axis.rect.width()) as f64 * (b - a), b - (by / axis.rect.width()) as f64 * (b - a));
        let at = a + ((p.x - axis.rect.left()) / axis.rect.width()).clamp(0.0, 1.0) as f64 * (b - a);
        // Down to about ten frames across.
        let least = self.timeline.get(r).map_or(1.0, |c| self.clip_fps(r).time_of(10) as f64 / c.len().max(1) as f64).min(1.0);
        let len = ((b - a) / zoom).clamp(least, 1.0);
        let from = (at - (at - a) / (b - a) * len).clamp(0.0, 1.0 - len);
        self.key_view = (len < 1.0).then_some((r, from, from + len));
    }

    /// The panels' title: a button shows the whole clip again.
    fn key_title(&mut self, ui: &mut egui::Ui, name: &str) {
        super::widgets::title(ui, name, |ui| {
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
        self.key_title(ui, "Keyframes");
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
                let resp = ui.interact(Rect::from_center_size(c, vec2(12.0, 12.0)), ui.make_persistent_id(("key", *id, &lane_names, t)), Sense::click_and_drag());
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
        if let Some(pos) = ui.input(|i| i.pointer.interact_pos()).filter(|_| self.key_drag.as_ref().is_some_and(|d| d.range.is_none())) {
            self.drag_keys(r, comp, axis.t(pos.x), None);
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

    fn spline_ui(&mut self, ui: &mut egui::Ui, r: ClipRef, comp: &mut Comp) {
        let Some(id) = self.comp_sel.filter(|&id| comp.node(id).is_some()) else {
            ui.strong("Spline");
            ui.weak("Select a node to see its animation curves.");
            return;
        };
        let mut node_lanes = lanes(comp.node(id).unwrap());
        node_lanes.retain(|l| l.label != SHAPE); // no single value to draw
        let groups = comp.node(id).unwrap().groups();
        let split_groups: Vec<&str> = groups.iter().map(|g| g.0).filter(|g| comp.node(id).unwrap().split.contains(*g)).collect();
        // Each single value gets a colour; joined parts are drawn grey (they can't be edited here).
        let all: Vec<String> = node_lanes.iter().flat_map(|l| l.names.clone()).collect();
        let color = |k: &str| COLORS[all.iter().position(|n| n == k).unwrap_or(0) % COLORS.len()];
        let editable = |k: &str| node_lanes.iter().any(|l| !l.joined && l.names[0] == k);

        self.key_title(ui, "Spline");
        ui.horizontal_wrapped(|ui| {
            ui.weak(&comp.node(id).unwrap().name);
            ui.separator();
            for l in &node_lanes {
                if l.joined {
                    ui.label(RichText::new(format!("{} (joined)", l.label)).color(Color32::from_gray(150)));
                    if ui.small_button("Split").on_hover_text(format!("Give {} its own curves so you can ease them", l.names.join(", "))).clicked() {
                        comp.node_mut(id).unwrap().split_group(&l.label);
                    }
                } else {
                    let mut on = !self.spline_hidden.contains(&l.label);
                    if ui.toggle_value(&mut on, RichText::new(&l.label).color(color(&l.label))).on_hover_text("Show or hide this curve").changed() {
                        if on {
                            self.spline_hidden.remove(&l.label);
                        } else {
                            self.spline_hidden.insert(l.label.clone());
                        }
                    }
                }
            }
            for g in split_groups {
                if ui.small_button(format!("Join {g}")).on_hover_text("Key the parts together again (their keys are lined up; the motion doesn't change)").clicked() {
                    comp.node_mut(id).unwrap().join_group(g);
                }
            }
        });
        let picked: Vec<KeySel> = self.key_sel.iter().filter(|s| s.0 == id && s.1.len() == 1 && editable(&s.1[0])).cloned().collect();
        ui.horizontal(|ui| match picked.first() {
            Some((_, names, _)) => {
                ui.label(if picked.len() == 1 { format!("{} key:", names[0]) } else { format!("{} keys:", picked.len()) });
                let interp = |s: &KeySel| comp.node(id)?.anim.get(&s.1[0]).and_then(|c| c.find(s.2).filter(|&i| c.keys[i].bend[1].is_none()).map(|i| c.keys[i].interp));
                let current = interp(&picked[0]).filter(|i| picked.iter().all(|s| interp(s) == Some(*i)));
                for i in Interp::ALL {
                    if ui.selectable_label(current == Some(i), i.label()).on_hover_text("How this key travels to the next one, without what its handles did").clicked() {
                        ease(comp, &picked, i);
                    }
                }
                if ui.button("Delete").clicked() {
                    delete_all(comp, &picked);
                    self.key_sel.clear();
                }
            }
            None if node_lanes.iter().any(|l| l.joined) => {
                ui.weak("Joined values (like Center X/Y) move as one: split them to ease each part.");
            }
            None => {
                ui.weak("Click a key for its handles · drag to move · double-click a curve to add a key");
            }
        });

        let (full, bg) = ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
        let p = ui.painter_at(full);
        p.rect_filled(full, 0.0, super::widgets::PANEL);
        let Some(axis) = self.axis(r, full.shrink2(vec2(46.0, 10.0))) else { return };
        self.key_zoom(ui, r, &bg, &axis);
        // The button above may have deleted a curve's last key.
        let there = |k: &str| comp.node(id).is_some_and(|n| n.anim.contains_key(k));
        let visible: Vec<String> = all.iter().filter(|k| !self.spline_hidden.contains(*k) && there(k)).cloned().collect();
        if visible.is_empty() {
            let msg = if all.is_empty() { "This node has no animated values" } else { "Every curve is hidden" };
            p.text(full.center(), Align2::CENTER_CENTER, msg, FontId::proportional(12.0), Color32::from_gray(110));
            return;
        }
        // Fit the value axis to what's shown.
        let node = comp.node(id).unwrap();
        let samples = 200;
        let (mut lo, mut hi) = (f32::MAX, f32::MIN);
        for k in &visible {
            let c = &node.anim[k];
            for i in 0..=samples {
                let v = c.value(axis.t0 + (axis.t1 - axis.t0) * i / samples).unwrap_or(0.0);
                (lo, hi) = (lo.min(v), hi.max(v));
            }
            c.keys.iter().filter(|k| axis.shows(k.t)).for_each(|key| (lo, hi) = (lo.min(key.v), hi.max(key.v)));
            for (_, _, t) in picked.iter().filter(|s| s.1[0] == *k && axis.shows(s.2)) {
                let i = c.find(*t).unwrap_or(usize::MAX);
                (0..2).filter_map(|side| c.handle(i, side)).for_each(|h| (lo, hi) = (lo.min(c.keys[i].v + h[1]), hi.max(c.keys[i].v + h[1])));
            }
        }
        let pad = ((hi - lo) * 0.1).max(0.05 * hi.abs().max(1.0));
        let (lo, hi) = self.key_drag.as_ref().and_then(|d| d.range).or(self.handle_drag.as_ref().map(|d| d.range)).unwrap_or((lo - pad, hi + pad));
        let y = |v: f32| axis.rect.bottom() - (v - lo) / (hi - lo) * axis.rect.height();
        let v_of = |y: f32| lo + (axis.rect.bottom() - y) / axis.rect.height() * (hi - lo);
        for i in 0..=4 {
            let v = lo + (hi - lo) * i as f32 / 4.0;
            p.line_segment([pos2(axis.rect.left(), y(v)), pos2(axis.rect.right(), y(v))], Stroke::new(1.0, Color32::from_gray(38)));
            p.text(pos2(full.left() + 4.0, y(v)), Align2::LEFT_CENTER, format!("{v:.2}"), FontId::monospace(9.0), Color32::from_gray(110));
        }
        for k in &visible {
            let c = &node.anim[k];
            let line: Vec<Pos2> = (0..=samples).map(|i| axis.t0 + (axis.t1 - axis.t0) * i / samples).map(|t| pos2(axis.x(t), y(c.value(t).unwrap_or(0.0)))).collect();
            let stroke = if editable(k) { Stroke::new(1.5, color(k)) } else { Stroke::new(1.0, Color32::from_gray(90)) };
            p.add(egui::Shape::line(line, stroke));
        }
        if axis.shows(axis.now) {
            axis.paint(&p);
        }
        let band = self.key_band(ui, &bg, true);
        let mut many = None;

        // Keys of single values: drag in time and value, click to select for easing.
        for k in visible.iter().filter(|k| editable(k)) {
            for key in comp.node(id).unwrap().anim[k].keys.clone() {
                let c = pos2(axis.x(key.t), y(key.v));
                if !axis.rect.expand(6.0).x_range().contains(c.x) {
                    continue;
                }
                let names = vec![k.clone()];
                let this = (id, names.clone(), key.t);
                if band.is_some_and(|b| b.contains(c)) && !self.key_sel.contains(&this) {
                    self.key_sel.push(this.clone());
                }
                let resp = ui.interact(Rect::from_center_size(c, vec2(12.0, 12.0)), ui.make_persistent_id(("spline-key", id, k.as_str(), key.t)), Sense::click_and_drag());
                let selected = self.key_sel.contains(&this);
                let stroke = Stroke::new(if selected { 2.0 } else { 1.0 }, if selected { Color32::WHITE } else { Color32::from_gray(20) });
                p.rect(Rect::from_center_size(c, vec2(7.0, 7.0)), 1.0, color(k), stroke, StrokeKind::Middle);
                self.press_key(ui, &resp, comp, this, key.v, Some((lo, hi)));
                let lane = Lane { label: k.clone(), names, joined: false };
                let n = comp.node_mut(id).unwrap();
                resp.context_menu(|ui| if self.key_sel.len() > 1 { many = many_menu(ui, self.key_sel.len()).or(many) } else { key_menu(ui, n, Some(&lane), key.t) });
            }
        }
        // Handles of the selected ones. Drawn over the keys, so one that's pulled in can be got out again.
        let per = axis.rect.width() / (axis.t1 - axis.t0).max(1) as f32;
        for (_, names, t) in picked.iter().filter(|s| visible.contains(&s.1[0]) && self.key_drag.is_none()) {
            let Some(c) = comp.node(id).and_then(|n| n.anim.get(&names[0])).cloned() else { continue };
            let Some(i) = c.find(*t) else { continue };
            let from = pos2(axis.x(*t), y(c.keys[i].v));
            for side in 0..2 {
                let Some(h) = c.handle(i, side) else { continue };
                let at = pos2(from.x + h[0] * per, y(c.keys[i].v + h[1]));
                let resp = ui.interact(Rect::from_center_size(at, vec2(14.0, 14.0)), ui.make_persistent_id(("spline-handle", id, &names[0], *t, side)), Sense::drag()).on_hover_text("Pull to shape the curve. Hold Alt to pull this side by itself.");
                let on = resp.hovered() || self.handle_drag.as_ref().is_some_and(|d| (&d.name, d.key, d.side) == (&names[0], i, side));
                p.line_segment([from, at], Stroke::new(1.0, Color32::from_gray(170)));
                p.circle(at, if on { 5.0 } else { 4.0 }, if on { Color32::WHITE } else { color(&names[0]) }, Stroke::new(1.0, Color32::from_gray(20)));
                if resp.drag_started_by(egui::PointerButton::Primary) {
                    self.handle_drag = Some(HandleDrag { both: c.even(i) && !ui.input(|i| i.modifiers.alt), before: c.clone(), name: names[0].clone(), key: i, side, range: (lo, hi) });
                }
            }
        }
        if let (Some(d), Some(pos)) = (&self.handle_drag, ui.input(|i| i.pointer.interact_pos()))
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
        if let Some(pos) = ui.input(|i| i.pointer.interact_pos()).filter(|_| self.key_drag.as_ref().is_some_and(|d| d.range.is_some())) {
            self.drag_keys(r, comp, axis.t(pos.x), Some(v_of(pos.y)));
        }
        if bg.double_clicked()
            && let Some(pos) = bg.interact_pointer_pos()
        {
            // A double-click near a single value's curve adds a key on it.
            let t = axis.t(pos.x);
            let value = |k: &String| comp.node(id).and_then(|n| n.anim.get(k)).and_then(|c| c.value(t)).unwrap_or(0.0);
            let near = visible.iter().filter(|k| editable(k)).min_by(|a, b| (y(value(a)) - pos.y).abs().total_cmp(&(y(value(b)) - pos.y).abs()));
            if let Some(k) = near.filter(|k| (y(value(k)) - pos.y).abs() < 14.0).cloned() {
                let v = value(&k);
                comp.node_mut(id).unwrap().anim.get_mut(&k).unwrap().set(t, v);
                self.key_sel = vec![(id, vec![k], t)];
            }
        } else if bg.clicked()
            && let Some(pos) = bg.interact_pointer_pos()
        {
            self.key_sel.clear();
            self.seek_clip(r, axis.t(pos.x));
        }
    }
}
