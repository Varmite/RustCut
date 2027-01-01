//! Compose page: the node editor, node inspector, a viewer with on-screen handles, and tracking jobs.

use std::ops::RangeInclusive;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;

use eframe::egui::{self, Align, Align2, Color32, FontId, Layout, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, pos2, vec2};

use super::keys::{KEYS_W, Lane, around, key_buttons, key_menu};
use super::widgets::{LINE, STRIP, bare, dial, empty_state, grid_drag, middle_drag, node_grid, pane, pressed_in, round_fill, round_stroke, section_head, snap, split_line, strip, title, tool_button, wire};
use super::{ACCENT, App, DragMedia, Msg};
use crate::carry::Shot;
use crate::flow::Fill;
use crate::monitor::Fps;
use crate::player::{Layer, Reels, Seg, Stack};
use crate::comp::{Adapt, Blend, Combine, Comp, FRAME, FxPart, Img, Mix, Node, Op, PlanarOp, PointOp, SHAPE};
use crate::decode::{Decoder, VIDEO, VideoOut};
use crate::mf;
use crate::fx::Fx;
use crate::text::{self, Align as TextAlign, Text};
use crate::timeline::{ClipRef, Kind, SEC, Timeline};
use crate::smart;
use crate::track::{self, Channel, Gray, IDENTITY, Mat3, Motion, PlanarParams, apply, invert, mul};

/// A node tile: 6 grid cells wide, one high, or two when it has several inputs to tell apart.
fn tile(n: &Node) -> egui::Vec2 {
    vec2(144.0, if n.inputs.len() > 1 { 48.0 } else { 24.0 })
}
/// Width (pixels) frames are decoded at for tracking.
const TRACK_WIDTH: u32 = 960;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Handle {
    Center,
    Corner(usize),
    /// The box round a picture or title: its inside, its corners and its knob.
    Move,
    Size,
    Turn,
}

pub enum TrackMsg {
    Reference(i64),
    Point(i64, [f32; 2]),
    Planar(i64, Mat3),
    /// A smart mask of the frame at a time; strokes drawn within the span belong to that frame.
    Mask(i64, (i64, i64), Arc<str>),
    Done(Result<String, String>),
}

/// What a track is for: a composition's node, or a colour node (its smart mask).
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Target {
    Node(u32),
    Grade(usize),
    /// The window of a colour node.
    Window(usize),
}

pub struct TrackJob {
    pub clip: ClipRef,
    pub target: Target,
    pub stop: Arc<AtomicBool>,
    before: Timeline,
}

/// Picked in a node's menu: a keyboard action on the selected nodes, or something for just this one.
enum NodeAct {
    Run(&'static str),
    Disconnect,
}

/// Inputs by kind: the picture, what goes over it, a mask.
fn port_color(input: &str) -> Color32 {
    match input {
        "Mask" => Color32::from_rgb(90, 150, 230),
        "Foreground" => Color32::from_rgb(110, 200, 120),
        _ => Color32::from_rgb(222, 182, 50),
    }
}

fn tint(op: &Op) -> Color32 {
    match op {
        Op::MediaIn | Op::Clip { .. } | Op::MediaOut => Color32::from_rgb(72, 72, 80),
        Op::Background { .. } | Op::Rectangle(_) | Op::Ellipse(_) | Op::Polygon(_) => Color32::from_rgb(88, 68, 116),
        Op::Merge { .. } => Color32::from_rgb(56, 90, 138),
        Op::Transform(_) | Op::Inspector(_) | Op::Fade(_) => Color32::from_rgb(52, 108, 112),
        Op::Blur { .. } | Op::Sharpen { .. } | Op::Glow { .. } | Op::Vignette { .. } | Op::Grain { .. } => Color32::from_rgb(112, 92, 48),
        Op::Gradient { .. } | Op::Text(_) => Color32::from_rgb(88, 68, 116),
        Op::Fx(f) => match f.spec().map_or("", |s| s.cat) {
            "Generators" => Color32::from_rgb(88, 68, 116),
            "Color" | "Looks" => Color32::from_rgb(124, 68, 68),
            "Warp" | "Transform" => Color32::from_rgb(52, 108, 112),
            _ => Color32::from_rgb(112, 92, 48),
        },
        Op::Dissolve { .. } => Color32::from_rgb(56, 90, 138),
        Op::Stretch { .. } | Op::Trails { .. } => Color32::from_rgb(128, 78, 44),
        Op::Invert => Color32::from_rgb(124, 68, 68),
        Op::ChromaKey { .. } | Op::LumaKey { .. } | Op::Smart(_) => Color32::from_rgb(70, 110, 60),
        Op::ColorCorrect { .. } | Op::ColorSpace(_) => Color32::from_rgb(124, 68, 68),
        Op::Tracker(_) | Op::PlanarTracker(_) | Op::PlanarTransform { .. } => Color32::from_rgb(46, 106, 72),
    }
}

/// Add a node, wired to the selected one (Media Out: what feeds it): a mask to its mask input, a generator merged
/// over it, any other into the chain after it. Without a selection it's loose, at `pos`.
pub(super) fn add_node(comp: &mut Comp, op: Op, sel: Option<u32>, pos: [f32; 2]) -> u32 {
    let id = comp.add(op, pos.map(snap));
    wire_in(comp, id, sel);
    id
}

/// Wire a loose node to the selected one (`add_node`) and put it beside that.
fn wire_in(comp: &mut Comp, id: u32, sel: Option<u32>) {
    let Some(op) = comp.node(id).map(|n| n.op.clone()) else { return };
    let shape = matches!(op, Op::Rectangle(_) | Op::Ellipse(_) | Op::Polygon(_));
    // The first node of an empty composition (Mini Composition) goes straight to Media Out.
    if let Some(out) = comp.output().filter(|&o| !shape && sel.is_none_or(|s| s == o) && comp.nodes.len() == 2 && comp.node(o).is_some_and(|n| n.inputs[0].is_none())) {
        comp.connect(id, out, 0);
        return;
    }
    let sel = sel.and_then(|s| comp.node(s)).and_then(|n| if n.op == Op::MediaOut && !shape { n.inputs[0] } else { Some(n.id) });
    let mask = |n: &Node| n.op.inputs().iter().position(|i| *i == "Mask").filter(|&k| n.inputs[k].is_none());
    let to = sel.filter(|&s| if shape { comp.node(s).and_then(mask).is_some() } else { !op.is_source() || !comp.is_shape(s) });
    let Some(n) = to.and_then(|s| comp.node(s)) else { return };
    let (s, mask, generator) = (n.id, mask(n), op.is_source());
    // The Edit page's crop and position come last: the new node works on the picture before them.
    let before = n.inputs.first().copied().flatten().filter(|_| matches!(n.op, Op::Inspector(_)));
    let at = comp.free_spot(id, [snap(n.pos[0] + if generator { 0.0 } else { 24.0 }), snap(n.pos[1] + 72.0)]);
    comp.node_mut(id).unwrap().pos = at;
    if shape {
        comp.connect(id, s, mask.unwrap_or(0));
    } else if let Some(src) = before {
        if generator {
            comp.merge_into(id, src, s, 0);
        } else {
            comp.insert_into(id, src, s, 0);
        }
    } else if generator {
        comp.merge_over(s, id);
    } else {
        comp.insert_after(s, id);
    }
}

/// Motion blur: on or off, and how long the shutter is open, as a speed or as an angle at `fps`.
pub(super) fn shutter_ui(ui: &mut egui::Ui, shutter: &mut i64, fps: crate::monitor::Fps) {
    let frame = fps.time_of(1).max(1) as f32;
    let mut on = *shutter > 0;
    ui.horizontal(|ui| {
        if ui.checkbox(&mut on, "Motion Blur").on_hover_text("Blur what moves, as a camera's open shutter does").changed() {
            *shutter = if on { (frame / 2.0) as i64 } else { 0 };
        }
        if !on {
            return;
        }
        let (mut speed, mut angle) = (SEC as f32 / *shutter as f32, *shutter as f32 / frame * 360.0);
        let tip = "Shutter speed: how long each frame is exposed. Slower blurs more";
        if ui.add(egui::DragValue::new(&mut speed).prefix("1/").suffix(" s").range(1.0..=4000.0).speed(0.5).max_decimals(1)).on_hover_text(tip).changed() {
            *shutter = (SEC as f32 / speed) as i64;
        }
        let tip = "The same as a shutter angle: 180° is half of each frame, the usual look of film; 360° all of it";
        if ui.add(egui::DragValue::new(&mut angle).suffix("°").range(1.0..=720.0).speed(1.0).max_decimals(0)).on_hover_text(tip).changed() {
            *shutter = (angle / 360.0 * frame) as i64;
        }
    });
}

/// The Add Node menu.
fn add_menu(ui: &mut egui::Ui, comp: &mut Comp, sel: Option<u32>, pos: [f32; 2]) -> Option<u32> {
    let mut added = None;
    for cat in ["Generate", "Composite", "Transform", "Time", "Warp", "Filter", "Blur", "Light", "Stylize", "Texture", "Repair", "Color", "Looks", "Matte", "Mask", "Tracking"] {
        ui.menu_button(cat, |ui| {
            ui.set_max_height(520.0);
            for (c, op) in Op::catalog() {
                if c == cat && ui.button(op.label()).clicked() {
                    added = Some(add_node(comp, op, sel, pos));
                    ui.close();
                }
            }
        });
    }
    added
}

fn slider(ui: &mut egui::Ui, label: &str, v: &mut f32, range: RangeInclusive<f32>, default: f32) {
    dial(ui, label, v, range, false, default);
}

fn xy(ui: &mut egui::Ui, label: &str, v: &mut [f32; 2]) {
    dial(ui, &format!("{label} X"), &mut v[0], 0.0..=1.0, false, 0.5);
    dial(ui, &format!("{label} Y"), &mut v[1], 0.0..=1.0, false, 0.5);
}

fn combo<T: PartialEq + Copy>(ui: &mut egui::Ui, label: &str, v: &mut T, options: &[(T, &str)]) {
    let current = options.iter().find(|o| o.0 == *v).map_or("", |o| o.1);
    egui::ComboBox::from_label(label).selected_text(current).show_ui(ui, |ui| {
        for (o, name) in options {
            ui.selectable_value(v, *o, *name);
        }
    });
}

/// An effect's colours. Its other settings are sliders with keyframes.
pub fn fx_colors(ui: &mut egui::Ui, f: &mut Fx) {
    let Some(s) = f.spec() else {
        ui.weak("This version doesn't know this effect, so it does nothing.");
        return;
    };
    f.colors.extend(s.colors.iter().skip(f.colors.len()).map(|c| c.1));
    for (c, (name, _)) in f.colors.iter_mut().zip(s.colors) {
        ui.horizontal(|ui| {
            ui.label(*name);
            ui.color_edit_button_rgba_unmultiplied(c);
        });
    }
}

fn text_ui(ui: &mut egui::Ui, t: &mut Text) {
    ui.add(egui::TextEdit::multiline(&mut t.text).desired_rows(2).desired_width(f32::INFINITY)).on_hover_text("{time} shows the clip's running time");
    text_style_ui(ui, t);
}

pub(super) fn text_style_ui(ui: &mut egui::Ui, t: &mut Text) {
    egui::ComboBox::from_id_salt("font").selected_text(&t.font).width(180.0).height(400.0).show_ui(ui, |ui| {
        for f in text::fonts() {
            ui.selectable_value(&mut t.font, f.clone(), f);
        }
    });
    ui.horizontal(|ui| {
        ui.toggle_value(&mut t.bold, "Bold");
        ui.toggle_value(&mut t.italic, "Italic");
        ui.separator();
        for (a, name) in [(TextAlign::Left, "Left"), (TextAlign::Center, "Center"), (TextAlign::Right, "Right")] {
            ui.selectable_value(&mut t.align, a, name);
        }
    });
    ui.horizontal_wrapped(|ui| {
        for (name, c) in [("Text", &mut t.color), ("Outline", &mut t.outline_color), ("Shadow", &mut t.shadow_color), ("Box", &mut t.box_color)] {
            ui.label(name);
            ui.color_edit_button_rgba_unmultiplied(c);
        }
    });
}

const CHANNELS: [(Channel, &str); 4] = [(Channel::Luma, "Luma"), (Channel::Red, "Red"), (Channel::Green, "Green"), (Channel::Blue, "Blue")];

/// Backward/forward tracking buttons. Returns (forward, all the way) when one is pressed, and whether Stop was.
fn track_controls(ui: &mut egui::Ui, running: bool) -> (Option<(bool, bool)>, bool) {
    let (mut go, mut stop) = (None, false);
    ui.horizontal(|ui| {
        ui.label("Track");
        ui.add_enabled_ui(!running, |ui| {
            if tool_button(ui, "⏮", false, "Track backward to the start of the clip").clicked() {
                go = Some((false, true));
            }
            if tool_button(ui, "⏪", false, "Track one frame backward").clicked() {
                go = Some((false, false));
            }
            if tool_button(ui, "⏩", false, "Track one frame forward").clicked() {
                go = Some((true, false));
            }
            if tool_button(ui, "⏭", false, "Track forward to the end of the clip").clicked() {
                go = Some((true, true));
            }
        });
        if ui.add_enabled(running, egui::Button::new("⏹ Stop")).clicked() {
            stop = true;
        }
    });
    (go, stop)
}

/// Remove keys before/after `t` (or all).
fn clear_ui<T>(ui: &mut egui::Ui, map: &mut std::collections::BTreeMap<i64, T>, t: i64) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.label("Clear");
        if ui.button("All").clicked() {
            map.clear();
            changed = true;
        }
        if ui.button("Before").on_hover_text("Keys before the current frame").clicked() {
            map.retain(|&k, _| k >= t);
            changed = true;
        }
        if ui.button("After").on_hover_text("Keys after the current frame").clicked() {
            map.retain(|&k, _| k <= t);
            changed = true;
        }
    });
    changed
}

impl App {
    /// Two viewers over the nodes (the node being looked at, and the output), the inspector down the right.
    pub(super) fn compose_page(&mut self, ui: &mut egui::Ui) {
        let target = self.look_clip();
        if self.key_clip != target {
            self.key_clip = target;
            self.key_sel.clear();
            self.node_rename = None;
        }
        let (w, h) = (ui.available_width(), ui.available_height());
        if self.panels.comp_inspector {
            egui::Panel::right("comp-inspector").resizable(true).default_size((w * 0.164).max(300.0)).frame(pane()).show(ui, |ui| {
                title(ui, "Inspector", |_| {});
                egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| self.node_inspector(ui, target));
            });
        }
        if self.panels.comp_pool {
            egui::Panel::left("comp-pool").resizable(true).default_size((w * 0.2).max(400.0)).frame(bare()).show(ui, |ui| {
                egui::Panel::left("comp-bins").resizable(true).default_size(130.0).frame(pane()).show(ui, |ui| self.bins_ui(ui));
                egui::CentralPanel::default().frame(pane()).show(ui, |ui| self.pool_ui(ui, super::Page::Compose));
            });
        }
        if self.panels.comp_strip {
            egui::Panel::bottom("comp-clips").exact_size(super::color::STRIP_TILE.y + 16.0).frame(pane()).show(ui, |ui| self.clip_strip(ui, target));
        }
        let anim = self.show_keys || self.show_spline;
        self.key_focus &= anim;
        if self.panels.comp_nodes || anim {
            egui::Panel::bottom("nodes").resizable(true).default_size(h * 0.44).min_size(200.0).frame(bare()).show(ui, |ui| {
                if anim {
                    let w = ui.available_width() * if self.panels.comp_nodes { 0.45 } else { 1.0 };
                    let area = egui::Panel::right("anim").resizable(self.panels.comp_nodes).default_size(w).min_size(240.0).frame(pane()).show(ui, |ui| self.anim_panels(ui, target)).response.rect;
                    self.key_focus = pressed_in(ui, area).unwrap_or(self.key_focus);
                }
                if self.panels.comp_nodes {
                    egui::CentralPanel::default().frame(pane()).show(ui, |ui| self.node_editor(ui, target));
                }
            });
        }
        egui::Panel::bottom("comp-transport").exact_size(62.0).frame(bare()).show(ui, |ui| self.comp_transport(ui, target));
        let half = ui.available_width() / 2.0;
        egui::Panel::left("node-viewer").resizable(true).default_size(half).frame(pane()).show(ui, |ui| self.node_viewer(ui, target));
        egui::CentralPanel::default().frame(pane()).show(ui, |ui| self.comp_viewer(ui, target));
    }

    /// The clip's frames as a ruler, and under it the range, the buttons and the current frame.
    fn comp_transport(&mut self, ui: &mut egui::Ui, target: Option<ClipRef>) {
        let audio = self.audio.clone();
        let (bar, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::click_and_drag());
        let p = ui.painter_at(bar);
        p.rect_filled(bar, 0.0, STRIP);
        p.hline(bar.x_range(), bar.bottom(), Stroke::new(1.0, LINE));
        let area = bar.shrink2(vec2(12.0, 0.0));
        let fps = self.fps();
        // Frames are counted from the clip's start on the timeline.
        let clip = target.and_then(|r| self.timeline.get(r)).map(|c| (c.start, c.len()));
        let frames = clip.map_or(0, |(_, len)| fps.frame_of(len).max(1));
        let now = clip.map_or(0, |(start, _)| fps.frame_of(self.timeline_mon.playhead - start).clamp(0, frames - 1));
        if let Some((start, _)) = clip {
            let x = |f: i64| area.left() + area.width() * f as f32 / frames as f32;
            let step = [1, 2, 5, 10, 20, 50, 100, 200, 500, 1000, 2000, 5000, 10_000, 50_000].into_iter().find(|s| *s as f32 * area.width() / frames as f32 >= 46.0).unwrap_or(500_000);
            for f in (0..frames).step_by(step as usize) {
                p.vline(x(f), bar.bottom() - 9.0..=bar.bottom() - 1.0, Stroke::new(1.0, Color32::from_gray(90)));
                p.text(pos2(x(f) + 3.0, bar.top() + 10.0), Align2::LEFT_CENTER, f, FontId::proportional(10.0), Color32::from_gray(140));
            }
            for m in self.timeline.markers.iter().filter(|m| (start..start + fps.time_of(frames)).contains(&m.t)) {
                super::edit::paint_marker(&p, x(fps.frame_of(m.t - start)), bar.top(), m.color);
            }
            p.vline(x(now), bar.y_range(), Stroke::new(2.0, super::edit::PLAYHEAD));
            if let Some(q) = resp.interact_pointer_pos().filter(|_| resp.is_pointer_button_down_on()) {
                let f = (((q.x - area.left()) / area.width()).clamp(0.0, 1.0) * frames as f32) as i64;
                self.timeline_mon.seek(&audio, fps.snap(start + fps.time_of(f.min(frames - 1))));
            }
        }
        let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::hover());
        let part = |ui: &mut egui::Ui, r: Rect, l: Layout| ui.new_child(egui::UiBuilder::new().max_rect(r).layout(l));
        let inner = row.shrink2(vec2(12.0, 0.0));
        let mut left = part(ui, inner, Layout::left_to_right(Align::Center));
        self.mute_button(&mut left);
        left.weak(format!("0  –  {}", (frames - 1).max(0))).on_hover_text("The clip's frames");
        part(ui, inner, Layout::right_to_left(Align::Center)).label(RichText::new(now.to_string()).strong()).on_hover_text("Current frame");
        let w = 6.0 * 26.0 + 5.0 * ui.spacing().item_spacing.x;
        self.transport_buttons(&mut part(ui, Rect::from_center_size(row.center(), vec2(w, row.height())), Layout::left_to_right(Align::Center)), false);
    }

    fn node_editor(&mut self, ui: &mut egui::Ui, target: Option<ClipRef>) {
        let Some(r) = target else {
            ui.strong("Nodes");
            let rect = ui.available_rect_before_wrap();
            empty_state(ui, rect, "No clip here", "Move the playhead over a clip on the timeline to build its composition");
            return;
        };
        let orig = self.comp_of(r);
        let mut comp = orig.clone();
        let name = self.timeline.get(r).map(|c| self.media[c.media].name.clone()).unwrap_or_default();
        let at = [(240.0 - self.comp_pan.x) / self.comp_zoom.max(0.1), (160.0 - self.comp_pan.y) / self.comp_zoom.max(0.1)];
        // One click for the nodes used most; the rest are in the menu.
        strip(ui, |ui| {
            let common = ["Background", "Gradient", "Text", "", "Merge", "Transform", "Camera Shake", "Time Stretcher", "Blur", "Color Correct", "", "Rectangle", "Ellipse", "Polygon", "Chroma Key", "", "Tracker", "Planar Tracker"];
            let w = common.iter().map(|n| if n.is_empty() { 9.0 } else { 26.0 } + ui.spacing().item_spacing.x).sum::<f32>();
            ui.add_space(((ui.available_width() - w) / 2.0).max(0.0));
            for n in common {
                if n.is_empty() {
                    split_line(ui);
                } else if tool_button(ui, n, false, &format!("Add {n}")).clicked()
                    && let Some((_, op)) = Op::catalog().into_iter().find(|(_, op)| op.label() == n)
                {
                    self.comp_sel = Some(add_node(&mut comp, op, self.comp_sel, at));
                }
            }
        });
        title(ui, "Nodes", |ui| {
            ui.weak("?").on_hover_text(format!("Drag a box to select (Ctrl adds) · middle-drag or wheel pans · Ctrl+wheel zooms, {} fits\nDrag an output anywhere onto a node, or right onto one of its inputs; onto another output it merges over that node\nA new node is wired to the selected one: generators merge over it, masks go to its mask input · double-click a node, its dots, or {} and {} show it in a viewer\nDrag clips from the media pool here to use their pictures too\nShift+drag takes a node out of its wires and puts it into the wire it's dropped on · {} swaps a node's inputs · right-click to add ({}), or find one by name ({})", self.keymap.label("zoom_fit"), self.keymap.label("view_left"), self.keymap.label("view_right"), self.keymap.label("swap_inputs"), self.keymap.label("add_node"), self.keymap.label("find_node")));
            if ui.button("Reset").on_hover_text("Remove every node: the clip shows as shot").clicked() {
                comp = Comp::new();
                (self.comp_sel, self.comp_view, self.comp_right) = (None, None, None);
            }
            if ui.button("Fit").on_hover_text(format!("Show every node ({})", self.keymap.label("zoom_fit"))).clicked() {
                self.comp_zoom = 0.0;
            }
            if self.comp_zoom != 1.0 && ui.button(format!("{:.0}%", self.comp_zoom * 100.0)).on_hover_text("Nodes at their normal size").clicked() {
                self.comp_zoom = 1.0;
            }
            super::widgets::drop_menu(ui, "Add Node", |ui| {
                if let Some(id) = add_menu(ui, &mut comp, self.comp_sel, at) {
                    self.comp_sel = Some(id);
                }
            });
            ui.weak(&name);
        });

        let (rect, bg) = ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
        let painter = ui.painter_at(rect);
        if self.comp_zoom == 0.0 {
            let all = comp.nodes.iter().fold(Rect::NOTHING, |all, n| all.union(Rect::from_min_size(n.pos.into(), tile(n))));
            let room = (rect.size() - vec2(48.0, 48.0)) / all.size();
            self.comp_zoom = room.min_elem().clamp(0.25, 1.0);
            self.comp_pan = rect.size() / 2.0 - all.center().to_vec2() * self.comp_zoom;
        }
        if bg.contains_pointer() && let Some(p) = ui.input(|i| i.pointer.hover_pos()) {
            // Around the pointer.
            let zoom = (self.comp_zoom * ui.input(|i| i.zoom_delta())).clamp(0.25, 2.0);
            let at = p - rect.min;
            self.comp_pan = at + (self.comp_pan - at) * (zoom / self.comp_zoom);
            self.comp_zoom = zoom;
        }
        let zoom = self.comp_zoom;
        node_grid(&painter, rect, self.comp_pan, zoom);
        // Selection follows the inspector's node unless several are selected.
        self.comp_multi.retain(|id| comp.node(*id).is_some());
        match self.comp_sel {
            Some(s) if !self.comp_multi.contains(&s) => self.comp_multi = vec![s],
            None if self.comp_band.is_none() => self.comp_multi.clear(),
            _ => {}
        }
        let ctrl = ui.input(|i| i.modifiers.command);
        // Middle-drag and the wheel pan; a left drag on empty canvas selects.
        self.comp_pan += middle_drag(ui, rect);
        if bg.hovered() {
            self.comp_pan += ui.input(|i| i.smooth_scroll_delta);
        }
        if bg.clicked() && !ctrl {
            self.comp_sel = None;
            self.comp_multi.clear();
        }
        let origin = rect.min + self.comp_pan;
        let node_rect = |n: &Node| Rect::from_min_size(origin + egui::Vec2::from(n.pos) * zoom, tile(n) * zoom);
        if bg.drag_started_by(egui::PointerButton::Primary)
            && self.comp_wire.is_none()
            && let Some(p) = bg.interact_pointer_pos()
        {
            self.comp_band = Some((((p - origin) / zoom).to_pos2(), if ctrl { self.comp_multi.clone() } else { Vec::new() }));
        }
        let mut band_rect = None;
        if let Some((start, base)) = self.comp_band.clone() {
            match ui.input(|i| i.pointer.interact_pos()).filter(|_| ui.input(|i| i.pointer.primary_down())) {
                Some(p) => {
                    let b = Rect::from_two_pos(origin + start.to_vec2() * zoom, p);
                    let mut sel = base;
                    for n in &comp.nodes {
                        if node_rect(n).intersects(b) && !sel.contains(&n.id) {
                            sel.push(n.id);
                        }
                    }
                    self.comp_sel = sel.first().copied();
                    self.comp_multi = sel;
                    band_rect = Some(b);
                }
                None => self.comp_band = None,
            }
        }
        let in_port = |n: &Node, k: usize| {
            let r = node_rect(n);
            pos2(r.left(), r.top() + r.height() * (k as f32 + 1.0) / (n.inputs.len() as f32 + 1.0))
        };
        let out_port = |n: &Node| pos2(node_rect(n).right(), node_rect(n).center().y);

        // A node being Shift-dragged goes into the wire it lies on, the one nearest its middle.
        let over = |a: Pos2, b: Pos2, r: Rect| {
            let to = |p: Pos2| (p - r.center()) / (r.size() / 2.0);
            let (a, d) = (to(a), to(b) - to(a));
            (a + d * (-a.dot(d) / d.length_sq().max(1e-6)).clamp(0.0, 1.0)).length()
        };
        let mut slot: Option<(f32, (u32, u32, usize))> = None;
        for n in &comp.nodes {
            for (k, src) in n.inputs.iter().enumerate() {
                if let Some(s) = src.and_then(|s| comp.node(s)) {
                    let (a, b) = (out_port(s), in_port(n, k));
                    wire(&painter, a, b, port_color(n.op.inputs()[k]));
                    if let Some(p) = self.comp_pull.filter(|&p| p != n.id && p != s.id).and_then(|p| comp.node(p)).filter(|p| comp.fits_wire(p.id, s.id)) {
                        let d = over(a, b, node_rect(p));
                        if d <= 1.2 && slot.is_none_or(|s| d < s.0) {
                            slot = Some((d, (s.id, n.id, k)));
                        }
                    }
                }
            }
        }
        if let Some((_, (s, n, k))) = slot
            && let (Some(s), Some(n)) = (comp.node(s), comp.node(n))
        {
            painter.line_segment([out_port(s), in_port(n, k)], Stroke::new(4.0, ACCENT));
        }

        let pointer = ui.input(|i| i.pointer.interact_pos().or(i.pointer.hover_pos()));
        let mut act: Option<(u32, NodeAct)> = None;
        let mut moved: Option<(u32, egui::Vec2)> = None;
        let mut view = None;
        for idx in 0..comp.nodes.len() {
            let id = comp.nodes[idx].id;
            let is_io = matches!(comp.nodes[idx].op, Op::MediaIn | Op::MediaOut);
            let resp = ui.interact(node_rect(&comp.nodes[idx]), ui.make_persistent_id(("comp-node", id)), Sense::click_and_drag());
            if ctrl && resp.clicked() {
                // Ctrl+click adds or removes a node.
                match self.comp_multi.iter().position(|&m| m == id) {
                    Some(i) => {
                        self.comp_multi.remove(i);
                        self.comp_sel = self.comp_multi.first().copied();
                    }
                    None => {
                        self.comp_multi.push(id);
                        self.comp_sel = Some(id);
                    }
                }
            } else if resp.clicked() || resp.drag_started_by(egui::PointerButton::Primary) {
                if !self.comp_multi.contains(&id) {
                    self.comp_multi = vec![id];
                }
                self.comp_sel = Some(id);
            } else if resp.secondary_clicked() && !self.comp_multi.contains(&id) {
                (self.comp_sel, self.comp_multi) = (Some(id), vec![id]);
            }
            if let Some(to) = grid_drag(ui, &resp, comp.nodes[idx].pos, zoom) {
                let p = comp.nodes[idx].pos;
                moved = Some((id, vec2(to[0] - p[0], to[1] - p[1])));
            }
            if resp.double_clicked() {
                self.view_node(id, false);
            }
            let viewed = [self.comp_view == Some(id), self.right_node() == Some(id)];
            resp.context_menu(|ui| {
                for (right, on, off, action) in [(false, "View on the Left", "Clear Left Viewer", "view_left"), (true, "View on the Right", "Output in Right Viewer", "view_right")] {
                    if ui.add(egui::Button::new(if viewed[right as usize] { off } else { on }).shortcut_text(self.keymap.label(action))).clicked() {
                        self.view_node(id, right);
                    }
                }
                let off = comp.nodes[idx].off;
                for (action, text, on) in [
                    ("bypass_node", if off { "Switch On" } else { "Bypass" }, !is_io),
                    ("rename_node", "Rename", true),
                    ("swap_inputs", "Swap Inputs", comp.nodes[idx].inputs.len() > 1),
                    ("", "", true),
                    ("cut", "Cut", !is_io),
                    ("copy", "Copy", !is_io),
                    ("paste", "Paste", !self.node_board.0.is_empty()),
                    ("delete", "Delete", !is_io),
                ] {
                    if text.is_empty() {
                        ui.separator();
                    } else if ui.add_enabled(on, egui::Button::new(text).shortcut_text(self.keymap.label(action))).clicked() {
                        act = Some((id, NodeAct::Run(action)));
                    }
                }
                if ui.button("Disconnect Inputs").clicked() {
                    act = Some((id, NodeAct::Disconnect));
                }
            });

            let n = &comp.nodes[idx];
            let nr = node_rect(n);
            round_fill(&painter, nr, 5.0, if n.off { Color32::from_gray(52) } else { tint(&n.op) });
            let outline = if self.comp_sel == Some(id) {
                Stroke::new(2.0, ACCENT)
            } else if self.comp_multi.contains(&id) {
                Stroke::new(2.0, ACCENT.gamma_multiply(0.6))
            } else {
                Stroke::new(1.0, Color32::from_gray(18))
            };
            round_stroke(&painter, nr, 5.0, outline, StrokeKind::Outside);
            // A dot for each viewer: click one to see the node there.
            for right in [false, true] {
                let at = nr.left_bottom() + vec2(if right { 21.0 } else { 12.0 }, -7.0) * zoom;
                let dot = ui.interact(Rect::from_center_size(at, vec2(9.0, 11.0) * zoom), ui.make_persistent_id(("comp-dot", id, right)), Sense::click());
                painter.circle_filled(at, 2.8 * zoom, if viewed[right as usize] { Color32::WHITE } else { Color32::from_black_alpha(if dot.hovered() { 40 } else { 110 }) });
                if dot.on_hover_text(if right { "Show in the right viewer" } else { "Show in the left viewer" }).clicked() {
                    view = Some((id, right));
                }
            }
            painter.hline(nr.shrink(3.0).x_range(), nr.bottom() - 2.0, Stroke::new(1.0, Color32::from_rgb(110, 150, 200)));
            painter.with_clip_rect(nr.shrink(4.0)).text(nr.center() - vec2(0.0, 1.0), Align2::CENTER_CENTER, &n.name, FontId::proportional((23.0 * zoom).round() / 2.0), Color32::from_gray(if n.off { 130 } else { 235 }));

            if n.op != Op::MediaOut {
                let p = out_port(n);
                painter.rect_filled(Rect::from_center_size(p, vec2(7.0, 7.0)), 0.0, Color32::from_gray(230));
                let pr = ui.interact(Rect::from_center_size(p, vec2(20.0, 20.0)), ui.make_persistent_id(("comp-out", id)), Sense::drag());
                if pr.drag_started_by(egui::PointerButton::Primary) {
                    self.comp_wire = Some(id);
                }
            }
            let names = n.op.inputs();
            let ports: Vec<(Pos2, Option<u32>)> = (0..n.inputs.len()).map(|k| (in_port(n, k), n.inputs[k])).collect();
            for (k, (p, src)) in ports.into_iter().enumerate() {
                let color = if src.is_some() { port_color(names[k]) } else { port_color(names[k]).gamma_multiply(0.7) };
                painter.add(egui::Shape::convex_polygon(vec![p + vec2(-5.0, -5.0), p + vec2(4.0, 0.0), p + vec2(-5.0, 5.0)], color, Stroke::NONE));
                let ir = ui.interact(Rect::from_center_size(p, vec2(14.0, 14.0)), ui.make_persistent_id(("comp-in", id, k)), Sense::drag()).on_hover_text(names[k]);
                // Grabbing a connected input picks its wire up again.
                if ir.drag_started_by(egui::PointerButton::Primary)
                    && let Some(src) = src
                {
                    comp.nodes[idx].inputs[k] = None;
                    self.comp_wire = Some(src);
                }
            }
        }

        if let Some((id, right)) = view {
            self.view_node(id, right);
        }

        // Dragging a selected node moves the whole selection.
        if let Some((id, d)) = moved {
            // With Shift just this node, out of its wires; it stays out until it's let go.
            let io = comp.node(id).is_none_or(|n| matches!(n.op, Op::MediaIn | Op::MediaOut));
            if ui.input(|i| i.modifiers.shift) && !io && self.comp_pull.is_none() {
                comp.detach(id);
                (self.comp_pull, self.comp_sel, self.comp_multi) = (Some(id), Some(id), vec![id]);
            }
            let group = if self.comp_multi.contains(&id) { self.comp_multi.clone() } else { vec![id] };
            for n in comp.nodes.iter_mut().filter(|n| group.contains(&n.id)) {
                n.pos[0] += d.x;
                n.pos[1] += d.y;
            }
        }
        if let Some(b) = band_rect {
            painter.rect(b, 0.0, ACCENT.gamma_multiply(0.12), Stroke::new(1.0, ACCENT), StrokeKind::Inside);
        }
        if let Some(id) = self.comp_pull
            && !ui.input(|i| i.pointer.any_down())
        {
            if let Some((_, (src, to, k))) = slot
                && !comp.insert_into(id, src, to, k)
            {
                self.status = "That connection would make a loop".into();
            }
            self.comp_pull = None;
        }
        if let Some(src) = self.comp_wire {
            // On an output (or a node that has only that), the picture is laid over that node with a new Merge.
            let at_input = |n: &Node, p: Pos2| (0..n.inputs.len()).any(|k| in_port(n, k).distance(p) < 8.0);
            let onto = pointer.filter(|_| !comp.is_shape(src)).and_then(|p| comp.nodes.iter().rev().find(|n| n.id != src && n.op != Op::MediaOut && !comp.is_shape(n.id) && (out_port(n).distance(p) < 10.0 || n.op.is_source() && node_rect(n).contains(p) && !at_input(n, p)))).map(|n| n.id);
            // Anywhere else on a node will do; right on one of its inputs means that one.
            let target = pointer.filter(|_| onto.is_none()).and_then(|p| comp.nodes.iter().rev().find(|n| n.id != src && !n.inputs.is_empty() && node_rect(n).expand(10.0).contains(p)).map(|n| (p, n)));
            let drop_target = target.and_then(|(p, n)| {
                let near = (0..n.inputs.len()).map(|k| (in_port(n, k).distance(p), k)).filter(|d| d.0 < 8.0).min_by(|a, b| a.0.total_cmp(&b.0));
                near.map(|d| d.1).or(comp.best_input(src, n.id)).map(|k| (n.id, k))
            });
            if let (Some(s), Some(p)) = (comp.node(src), pointer) {
                match drop_target.and_then(|(to, k)| Some((comp.node(to)?, k))) {
                    Some((n, k)) => {
                        let (at, name) = (in_port(n, k), n.op.inputs()[k]);
                        wire(&painter, out_port(s), at, port_color(name));
                        round_stroke(&painter, node_rect(n), 5.0, Stroke::new(2.0, port_color(name)), StrokeKind::Outside);
                        painter.circle_stroke(at, 7.0, Stroke::new(2.0, port_color(name)));
                        painter.text(node_rect(n).center_bottom() + vec2(0.0, 4.0), Align2::CENTER_TOP, name, FontId::proportional(11.0), port_color(name));
                    }
                    None => {
                        wire(&painter, out_port(s), p, ACCENT);
                        if let Some(n) = onto.and_then(|n| comp.node(n)) {
                            round_stroke(&painter, node_rect(n), 5.0, Stroke::new(2.0, ACCENT), StrokeKind::Outside);
                            painter.circle_stroke(out_port(n), 7.0, Stroke::new(2.0, ACCENT));
                            painter.text(node_rect(n).center_bottom() + vec2(0.0, 4.0), Align2::CENTER_TOP, "Merge over", FontId::proportional(11.0), ACCENT);
                        }
                    }
                }
            }
            if !ui.input(|i| i.pointer.any_down()) {
                if let Some((to, k)) = drop_target
                    && !comp.connect(src, to, k)
                {
                    self.status = "That connection would make a loop".into();
                }
                if let Some(bg) = onto {
                    self.comp_sel = Some(comp.merge_over(bg, src));
                }
                self.comp_wire = None;
            }
        }
        // Clips from the pool: into the wire or over the node they're let go on, else loose.
        if let Some(p) = pointer.filter(|p| rect.contains(*p) && bg.dnd_hover_payload::<DragMedia>().is_some()) {
            let node = comp.nodes.iter().rev().find(|n| node_rect(n).contains(p)).map(|n| n.id);
            let c = &comp;
            let wires = c.nodes.iter().flat_map(|n| n.inputs.iter().enumerate().filter_map(move |(k, s)| Some((c.node((*s)?)?, n, k))));
            let near = wires.filter(|(_, n, k)| n.op.inputs()[*k] != "Mask").map(|(s, n, k)| {
                let (a, b) = (out_port(s), in_port(n, k));
                let u = ((p - a).dot(b - a) / (b - a).length_sq().max(1e-6)).clamp(0.0, 1.0);
                ((a + (b - a) * u).distance(p), a, b, (s.id, n.id, k))
            });
            let hit = near.filter(|w| node.is_none() && w.0 < 10.0).min_by(|a, b| a.0.total_cmp(&b.0));
            match (&hit, node.and_then(|n| comp.node(n))) {
                (Some((_, a, b, _)), _) => _ = painter.line_segment([*a, *b], Stroke::new(4.0, ACCENT)),
                (None, Some(n)) => round_stroke(&painter, node_rect(n), 5.0, Stroke::new(2.0, ACCENT), StrokeKind::Outside),
                _ => {}
            }
            if let Some(files) = super::widgets::dropped::<DragMedia>(&bg) {
                let from = self.timeline.get(r).map_or(0, |c| c.file_range().0);
                let (mut wire, mut at) = (hit.map(|h| h.3), (p - origin) / zoom);
                self.comp_multi.clear();
                for m in files.0.iter().map(|&i| &self.media[i]).filter(|m| m.info.has_video()) {
                    let id = comp.add(Op::Clip { path: m.path.clone(), shift: -from }, [snap(at.x), snap(at.y)]);
                    comp.node_mut(id).unwrap().name = m.path.file_stem().map_or_else(|| m.name.clone(), |s| s.to_string_lossy().into_owned());
                    match (wire, node) {
                        (Some((src, to, k)), _) => {
                            // Laid over what comes along this wire only.
                            let merge = comp.merge_into(id, src, to, k);
                            wire = Some((merge, to, k));
                        }
                        (None, Some(n)) => wire_in(&mut comp, id, Some(n)),
                        _ => {}
                    }
                    at.y += 48.0;
                    self.comp_multi.push(id);
                }
                self.comp_sel = self.comp_multi.first().copied();
                if self.comp_multi.is_empty() {
                    self.status = "Sound has no place in a composition; put it on an audio track".into();
                }
            }
        }
        let mut paste = None;
        bg.context_menu(|ui| {
            let at = (ui.min_rect().left_top() - origin) / zoom;
            if let Some(id) = add_menu(ui, &mut comp, None, [at.x, at.y]) {
                self.comp_sel = Some(id);
            }
            ui.separator();
            if ui.add_enabled(!self.node_board.0.is_empty(), egui::Button::new("Paste").shortcut_text(self.keymap.label("paste"))).clicked() {
                paste = Some([at.x, at.y]);
            }
        });
        // The Add Node shortcut: the same menu, adding after the selected node.
        if let Some(p) = self.node_menu {
            let p = rect.clamp(p);
            let mut open = true;
            egui::Popup::context_menu(&bg).id(bg.id.with("add-node")).at_position(p).open_bool(&mut open).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
                let at = (p - origin) / zoom;
                if let Some(id) = self.find_menu(ui, &mut comp, [at.x, at.y]) {
                    self.node_last = comp.node(id).map(|n| n.op.label());
                    (self.comp_sel, self.comp_multi) = (Some(id), vec![id]);
                    ui.close();
                }
            });
            self.node_menu = open.then_some(p);
            if !open {
                self.node_find = None;
            }
        }
        match act {
            Some((id, NodeAct::Disconnect)) => {
                if let Some(n) = comp.node_mut(id) {
                    n.inputs.iter_mut().for_each(|i| *i = None);
                }
            }
            Some((id, NodeAct::Run(_))) if !self.comp_multi.contains(&id) => (self.comp_sel, self.comp_multi) = (Some(id), vec![id]),
            _ => {}
        }
        // Renaming on the tile: Enter or a click elsewhere keeps the name, Escape doesn't.
        if let Some((id, mut name)) = self.node_rename.take()
            && let Some(at) = comp.node(id).map(node_rect)
        {
            let field = bg.id.with("rename");
            let resp = ui.put(at, egui::TextEdit::singleline(&mut name).id(field).align(Align2::CENTER_CENTER));
            if resp.lost_focus() {
                if !name.trim().is_empty() && !ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    comp.node_mut(id).unwrap().name = name.trim().into();
                }
            } else {
                if !resp.has_focus() {
                    // All of the old name selected, so typing replaces it.
                    let (from, to) = (egui::text::CCursor::new(0), egui::text::CCursor::new(name.chars().count()));
                    let mut state = egui::text_edit::TextEditState::default();
                    state.cursor.set_char_range(Some(egui::text::CCursorRange::two(from, to)));
                    state.store(ui.ctx(), field);
                    resp.request_focus();
                }
                self.node_rename = Some((id, name));
            }
        }
        if comp != orig {
            self.set_comp(r, comp);
        }
        match act {
            // Not through the shortcut, which may be for the pool or a keyframe panel under the menu.
            Some((_, NodeAct::Run("delete"))) => self.delete_node(),
            Some((_, NodeAct::Run(action))) => self.run_action(action, &ui.ctx().clone()),
            _ => {}
        }
        if paste.is_some() {
            self.paste_nodes(paste);
        }
    }

    /// The Add Node menu with a search over it: type part of a name, arrows, Enter. Enter alone adds the last one again.
    fn find_menu(&mut self, ui: &mut egui::Ui, comp: &mut Comp, at: [f32; 2]) -> Option<u32> {
        let fresh = self.node_find.is_none();
        let (search, row) = self.node_find.get_or_insert_default();
        let hint = self.node_last.map_or("Search nodes".into(), |l| format!("Search, or Enter: {l}"));
        let field = ui.add(egui::TextEdit::singleline(search).hint_text(hint).desired_width(180.0));
        if fresh {
            field.request_focus();
        }
        if field.changed() {
            *row = 0;
        }
        let needle = search.trim().to_lowercase();
        let enter = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        if needle.is_empty() {
            let last = self.node_last.filter(|_| enter).and_then(|l| Op::catalog().into_iter().find(|(_, op)| op.label() == l));
            return last.map(|(_, op)| add_node(comp, op, self.comp_sel, at)).or_else(|| add_menu(ui, comp, self.comp_sel, at));
        }
        let mut found: Vec<Op> = Op::catalog().into_iter().map(|c| c.1).filter(|op| op.label().to_lowercase().contains(&needle)).collect();
        found.sort_by_key(|op| (!op.label().to_lowercase().starts_with(&needle), op.label()));
        found.truncate(12);
        let step = ui.input(|i| i.num_presses(egui::Key::ArrowDown) as isize - i.num_presses(egui::Key::ArrowUp) as isize);
        *row = row.saturating_add_signed(step).min(found.len().saturating_sub(1));
        let mut pick = enter.then_some(*row);
        for (i, op) in found.iter().enumerate() {
            if ui.selectable_label(i == *row, op.label()).clicked() {
                pick = Some(i);
            }
        }
        if found.is_empty() {
            ui.weak("No node by that name");
        }
        let op = pick.filter(|&i| i < found.len()).map(|i| found.swap_remove(i))?;
        Some(add_node(comp, op, self.comp_sel, at))
    }

    /// Show a node in the left or the right viewer; the same again puts back nothing, or on the right the output.
    pub(super) fn view_node(&mut self, id: u32, right: bool) {
        if !right {
            self.comp_view = (self.comp_view != Some(id)).then_some(id);
        } else if let Some(r) = self.look_clip() {
            let output = self.comp_of(r).output() == Some(id);
            self.comp_right = (!output && self.right_node() != Some(id)).then_some((id, r));
        }
    }

    /// The nodes that commands are for.
    fn picked_nodes(&self) -> Vec<u32> {
        match self.comp_sel {
            Some(s) if !self.comp_multi.contains(&s) => vec![s],
            _ => self.comp_multi.clone(),
        }
    }

    /// Let the picture pass the selected nodes by, or work them again if they're all switched off.
    pub(super) fn bypass_nodes(&mut self) {
        let Some(r) = self.look_clip() else { return };
        let (mut comp, ids) = (self.comp_of(r), self.picked_nodes());
        let mut nodes: Vec<&mut Node> = comp.nodes.iter_mut().filter(|n| ids.contains(&n.id) && !matches!(n.op, Op::MediaIn | Op::MediaOut)).collect();
        if nodes.is_empty() {
            return self.status = "Select a node to bypass it".into();
        }
        let off = !nodes.iter().all(|n| n.off);
        nodes.iter_mut().for_each(|n| n.off = off);
        self.set_comp(r, comp);
    }

    pub(super) fn copy_nodes(&mut self, ctx: &egui::Context) {
        let Some(r) = self.look_clip() else { return };
        let nodes = self.comp_of(r).copy(&self.picked_nodes());
        if nodes.is_empty() {
            return self.status = "Select nodes to copy them (Media In, Media Out and Inspector stay with their clip)".into();
        }
        self.status = format!("Copied {} node(s)", nodes.len());
        ctx.copy_text(self.status.clone()); // see `copy_clips`
        self.node_board = (nodes, self.timeline.get(r).map_or_else(Default::default, |c| (c.file_range().0, c.first())));
    }

    /// Paste the copied nodes: a single one is wired to the selected node as if it was added there. `at`: loose, there.
    pub(super) fn paste_nodes(&mut self, at: Option<[f32; 2]>) {
        let Some(r) = self.look_clip().filter(|_| !self.node_board.0.is_empty()) else { return };
        let (mut comp, (mut nodes, from)) = (self.comp_of(r), self.node_board.clone());
        let to = self.timeline.get(r).map_or(from, |c| (c.file_range().0, c.first()));
        nodes.iter_mut().for_each(|n| n.shift(to.0 - from.0, from.1, to.1));
        let corner: [f32; 2] = std::array::from_fn(|i| nodes.iter().map(|n| n.pos[i]).fold(f32::MAX, f32::min));
        let by = at.map_or([24.0, 48.0], |at| std::array::from_fn(|i| snap(at[i] - corner[i])));
        let ids = comp.paste(&nodes, by);
        if let (None, &[one]) = (at, &ids[..]) {
            wire_in(&mut comp, one, self.comp_sel);
        }
        (self.comp_sel, self.comp_multi) = (ids.first().copied(), ids);
        self.set_comp(r, comp);
    }

    /// Swap the first two inputs of every selected node that has them (a merge's background and foreground).
    pub(super) fn swap_inputs(&mut self) {
        let Some(r) = self.look_clip() else { return };
        let (mut comp, ids) = (self.comp_of(r), self.picked_nodes());
        let mut any = false;
        for n in comp.nodes.iter_mut().filter(|n| ids.contains(&n.id) && n.inputs.len() > 1) {
            n.inputs.swap(0, 1);
            any = true;
        }
        if any {
            self.set_comp(r, comp);
        } else {
            self.status = "Select a node with two inputs to swap them".into();
        }
    }

    /// Delete every selected node (Media In/Out stay).
    pub(super) fn delete_node(&mut self) {
        let Some(r) = self.look_clip() else { return };
        let mut comp = self.comp_of(r);
        let doomed: Vec<u32> = self.comp_multi.iter().chain(&self.comp_sel).copied().filter(|&id| comp.node(id).is_some_and(|n| !matches!(n.op, Op::MediaIn | Op::MediaOut))).collect();
        if !doomed.is_empty() {
            for id in doomed {
                comp.remove(id);
                if self.comp_view == Some(id) {
                    self.comp_view = None;
                }
            }
            self.comp_sel = None;
            self.set_comp(r, comp);
        }
    }

    fn node_inspector(&mut self, ui: &mut egui::Ui, target: Option<ClipRef>) {
        let Some(r) = target else { return };
        let orig = self.comp_of(r);
        let Some(id) = self.comp_sel.filter(|&id| orig.node(id).is_some()) else {
            ui.weak("Select a node to see its settings.");
            return;
        };
        self.inspect_node(ui, r, orig, id);
    }

    /// The other selected clips of `r`'s kind, which a change of `r` in the inspector changes too (not on Compose and Color).
    pub(super) fn selected_with(&self, r: ClipRef) -> Vec<ClipRef> {
        let mut all: Vec<ClipRef> = Vec::new();
        for c in self.selection.iter().flat_map(|&s| self.timeline.with_links(s)) {
            if c.kind == r.kind && !all.contains(&c) && self.timeline.get(c).is_some_and(|c| !c.caption) {
                all.push(c);
            }
        }
        if !matches!(self.page, super::Page::Edit | super::Page::Sound) || !all.contains(&r) {
            return Vec::new();
        }
        all.retain(|c| *c != r);
        all
    }

    /// `edit` the Inspector node of those clips: its id, the time of its keys at the playhead, and `Node::follow`'s `k`.
    fn edit_selected_with(&mut self, r: ClipRef, edit: impl Fn(&mut crate::comp::Comp, u32, i64, [f32; 2])) {
        let [w, h] = self.clip_size(r);
        for c in self.selected_with(r) {
            let own = self.clip_size(c);
            let mut comp = self.comp_of(c);
            let id = comp.inspector();
            let (was, t) = (comp.clone(), self.key_time(c, &comp.node(id).unwrap().op, self.timeline_mon.playhead));
            edit(&mut comp, id, t, [w / own[0].max(1.0), h / own[1].max(1.0)]);
            if comp != was {
                self.set_comp(c, comp);
            }
        }
    }

    /// Settings of node `id` in clip `r`'s composition. Saves only if they differ from `orig`.
    pub(super) fn inspect_node(&mut self, ui: &mut egui::Ui, r: ClipRef, orig: crate::comp::Comp, id: u32) {
        let mut comp = orig.clone();
        let t = self.clip_time(r);
        let fps = self.clip_fps(r);
        let trackers: Vec<(u32, String)> = comp.nodes.iter().filter(|n| matches!(n.op, Op::PlanarTracker(_))).map(|n| (n.id, n.name.clone())).collect();
        let running = self.track_job.is_some();
        let (mut go, mut stop, mut smart_go, mut shape_key) = (None, false, None, false);
        let node = comp.node_mut(id).unwrap();
        let clip_fx = matches!(node.op, Op::Inspector(_));
        if !clip_fx {
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut node.name).desired_width(150.0));
                ui.weak(node.op.label());
            });
            ui.add_space(6.0);
        }
        // Edit the values as they are at the playhead; `edit_at` turns changes to animated ones into keys.
        let kt = self.key_time(r, &node.op, self.timeline_mon.playhead);
        let mut op = node.op_at(kt).into_owned();
        let (was, shutter) = (op.clone(), node.shutter);
        let mut reset = None;
        if clip_fx && section_head(ui, "Transform", "Position, size, rotation and flips back to default, keyframes too") {
            reset = Some(FxPart::Transform);
        }
        match &mut op {
            Op::MediaIn => {
                ui.weak("The clip's own picture. Wire a mask (Polygon, Ellipse…) into it to cut it out.");
            }
            Op::Clip { path, shift } => {
                let name = |p: &Path| p.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                ui.label(name(path)).on_hover_text(path.display().to_string());
                let from = self.timeline.get(r).map_or(0, |c| c.file_range().0);
                let mut frame = fps.frame_of(*shift + from);
                ui.horizontal(|ui| {
                    ui.label("Starts at frame");
                    let end = self.media.iter().find(|m| &m.path == path).map_or(i64::MAX, |m| fps.frame_of(m.info.duration));
                    if ui.add(egui::DragValue::new(&mut frame).range(-end..=end)).on_hover_text("Which of its frames shows at the clip's first one").changed() {
                        *shift = fps.time_of(frame) - from;
                    }
                });
                ui.weak("Runs along with the clip; its first and last frames hold. Its sound isn't played.");
            }
            Op::ColorSpace(c) => super::color::cst_ui(ui, c),
            Op::MediaOut => {
                ui.weak("What the clip shows on the timeline and in renders.");
            }
            Op::Background { color } => {
                ui.horizontal(|ui| {
                    ui.label("Color");
                    ui.color_edit_button_rgba_unmultiplied(color);
                });
            }
            Op::Merge { mode, xform, .. } => {
                let modes: Vec<(Blend, &str)> = Blend::ALL.iter().map(|b| (*b, b.label())).collect();
                combo(ui, "Apply mode", mode, &modes);
                ui.horizontal(|ui| {
                    ui.label("Foreground");
                    ui.checkbox(&mut xform.flip_h, "Flip horizontal");
                    ui.checkbox(&mut xform.flip_v, "Flip vertical");
                });
            }
            Op::Transform(x) | Op::Inspector(crate::comp::ClipFx { xform: x, .. }) => {
                ui.horizontal(|ui| {
                    ui.checkbox(&mut x.flip_h, "Flip horizontal");
                    ui.checkbox(&mut x.flip_v, "Flip vertical");
                });
            }
            Op::Blur { lock, .. } => {
                ui.checkbox(lock, "Same size both ways");
            }
            Op::ColorCorrect { .. } | Op::Fade(_) | Op::Invert | Op::Sharpen { .. } | Op::Glow { .. } | Op::Vignette { .. } | Op::Grain { .. } | Op::Dissolve { .. } => {}
            Op::Gradient { start, end, radial, .. } => {
                ui.horizontal(|ui| {
                    ui.label("Start");
                    ui.color_edit_button_rgba_unmultiplied(start);
                    ui.label("End");
                    ui.color_edit_button_rgba_unmultiplied(end);
                    ui.checkbox(radial, "Radial");
                });
            }
            Op::ChromaKey { key, .. } => {
                ui.horizontal(|ui| {
                    ui.label("Key colour");
                    ui.color_edit_button_rgb(key);
                    for (name, c) in [("Green", [0.0, 1.0, 0.0]), ("Blue", [0.0, 0.0, 1.0])] {
                        if ui.small_button(name).clicked() {
                            *key = c;
                        }
                    }
                });
            }
            Op::LumaKey { invert, .. } => {
                ui.checkbox(invert, "Invert (keep the darker parts)");
            }
            Op::Fx(f) => fx_colors(ui, f),
            Op::Text(t) => text_ui(ui, t),
            Op::Stretch { fill, .. } => {
                combo(ui, "Between frames", fill, &[(Fill::Ai, "AI (RIFE)"), (Fill::Flow, "Optical Flow"), (Fill::Blend, "Blend"), (Fill::Nearest, "Repeat")]);
                ui.weak(match fill {
                    Fill::Ai => "A model draws the pictures between two frames. Copes best with large and tangled movement; needs a good graphics card to play.",
                    Fill::Flow => "Makes the pictures between two frames by following what moves. Smooth, and works on every PC.",
                    Fill::Blend => "Fades from each frame to the next. Quicker, but movement looks double.",
                    Fill::Nearest => "Shows each frame again until the next one.",
                });
                if *fill == Fill::Ai && !crate::smart::RIFE.installed() {
                    ui.weak("Until its model is here, Optical Flow fills in.");
                    self.rife_ui(ui);
                }
                if ui.button("Edit Curve").on_hover_text("Shows its keys in the Spline panel. Pull their handles to speed up or slow down gently.").clicked() {
                    self.show_spline = true;
                    self.spline_hidden.remove(crate::comp::FRAME);
                    self.key_sel = node.anim.get(crate::comp::FRAME).into_iter().flat_map(|c| &c.keys).map(|k| (id, vec![crate::comp::FRAME.to_string()], k.t)).collect();
                }
                ui.weak("Source Frame is the frame of the clip shown at the playhead. Fewer frames between two keys is slower, the same frame twice holds, going down plays backwards. To speed up or slow down gently, pull the handles of its keys in the Spline panel.")
                    .on_hover_text("0 is the clip's first frame. A new node has keys at the clip's first and last frame, so nothing changes until you set others. Picture only: the clip keeps its length and sound. Everything wired in before this node is shown at that frame too, keyframes included.");
            }
            Op::Trails { mix, .. } => {
                combo(ui, "Mix", mix, &[(Mix::Average, "Average"), (Mix::Lighten, "Lighten"), (Mix::Behind, "Behind")]);
                ui.weak(match mix {
                    Mix::Average => "Smears what moves over the frames before.",
                    Mix::Lighten => "Bright things leave light trails.",
                    Mix::Behind => "Older frames behind a cut-out or a title.",
                });
                ui.weak("Echoes is how many older frames show, Spacing how many frames lie between two of them.").on_hover_text("Put it after a Time Stretcher, not before. Older frames start at the file's beginning, also before the clip's own start.");
            }
            Op::Smart(m) => smart_go = self.smart_ui(ui, m, r),
            Op::Rectangle(s) => {
                ui.horizontal(|ui| {
                    ui.checkbox(&mut s.invert, "Invert");
                    ui.checkbox(&mut s.squircle, "Squircle corners").on_hover_text("Rounded corners as squircles (smoother than circular arcs); set the Corner radius");
                });
            }
            Op::Ellipse(s) => {
                ui.checkbox(&mut s.invert, "Invert");
            }
            Op::Polygon(s) => {
                ui.horizontal(|ui| {
                    ui.checkbox(&mut s.invert, "Invert");
                    let mut sides = (s.smooth, s.spline);
                    combo(ui, "Sides", &mut sides, &[((false, false), "Straight"), ((true, false), "Curves"), ((true, true), "Soft curves")]);
                    (s.smooth, s.spline) = sides;
                    if ui.button("Draw Again").clicked() {
                        (s.points, s.open) = (Vec::new(), true);
                        s.keys.clear();
                    }
                });
                ui.weak(if s.open {
                    "Click in the viewer for each point, and the first one again to close the shape."
                } else {
                    "Drag points in the viewer. Click on the line to add one, right-click a point to remove it."
                });
                if !s.open {
                    let times = s.keys.keys().filter(|t| **t != kt).filter_map(|t| self.timeline.get(r).map(|c| (c, c.when(*t)))).filter(|(c, t)| (c.start..c.end()).contains(t));
                    let near = around(times.map(|t| t.1), self.timeline_mon.playhead);
                    ui.horizontal(|ui| {
                        let (key, go) = key_buttons(ui, SHAPE, s.keys.contains_key(&kt), !s.keys.is_empty(), near);
                        if let Some(t) = go {
                            self.timeline_mon.seek(&self.audio.clone(), t);
                        }
                        shape_key = key.clicked();
                        ui.label("Shape");
                        if s.keys.is_empty() {
                            ui.weak("the same all along");
                        } else {
                            ui.weak("moving a point adds a key here");
                            if ui.button("Hold").on_hover_text("Keep the shape as it is here, all along").clicked() {
                                (s.points, s.keys) = (s.shape_at(kt), Default::default());
                            }
                        }
                    });
                }
            }
            Op::Tracker(p) => {
                (go, stop) = track_controls(ui, running);
                ui.weak(format!("{} tracked frames. Drag the box in the viewer onto a distinct spot, then track.", p.path.len()));
                ui.separator();
                combo(ui, "Operation", &mut p.operation, &[(PointOp::None, "None"), (PointOp::Stabilize, "Stabilize"), (PointOp::MatchMove, "Match Move")]);
                if p.operation == PointOp::MatchMove {
                    ui.weak("Moves the Foreground input with the point, over the Background.");
                }
                combo(ui, "Channel", &mut p.channel, &CHANNELS);
                combo(ui, "Adaptive mode", &mut p.adapt, &[(Adapt::None, "None (first frame's pattern)"), (Adapt::EveryFrame, "Every frame")]);
                xy(ui, "Position", &mut p.center);
                slider(ui, "Pattern width", &mut p.pattern[0], 0.005..=0.25, 0.03);
                slider(ui, "Pattern height", &mut p.pattern[1], 0.005..=0.25, 0.03);
                slider(ui, "Search width", &mut p.search[0], 0.005..=0.4, 0.06);
                slider(ui, "Search height", &mut p.search[1], 0.005..=0.4, 0.06);
                ui.horizontal(|ui| {
                    ui.label(format!("Reference: {}", p.reference.map_or("set when tracking starts".into(), |r| fps.timecode(r))));
                    if ui.button("Set to Current Frame").clicked() {
                        p.reference = Some(p.path.range(..=t).next_back().map_or(t, |(k, _)| *k));
                    }
                });
                if clear_ui(ui, &mut p.path, t) && p.path.is_empty() {
                    p.reference = None;
                }
            }
            Op::PlanarTracker(p) => {
                (go, stop) = track_controls(ui, running);
                ui.weak(format!("{} tracked frames. Drag the corners in the viewer around a flat surface, then track.", p.track.len()));
                ui.separator();
                combo(ui, "Operation", &mut p.operation, &[(PlanarOp::Track, "Track"), (PlanarOp::Steady, "Steady"), (PlanarOp::CornerPin, "Corner Pin")]);
                if p.operation == PlanarOp::CornerPin {
                    ui.weak("Pins the Foreground input into the tracked area, over the Background.");
                }
                let motions: Vec<(Motion, &str)> = Motion::ALL.iter().map(|m| (*m, m.label())).collect();
                combo(ui, "Motion type", &mut p.motion, &motions);
                combo(ui, "Channel", &mut p.channel, &CHANNELS);
                let mut n = p.max_features as f32;
                dial(ui, "Max features", &mut n, 20.0..=1000.0, false, 200.0);
                p.max_features = n.round() as _;
                slider(ui, "Feature spacing (px)", &mut p.min_distance, 2.0..=50.0, 8.0);
                dial(ui, "Detection threshold", &mut p.quality, 0.001..=0.3, true, 0.02);
                slider(ui, "Precision (px)", &mut p.precision, 0.25..=5.0, 1.5);
                ui.horizontal(|ui| {
                    ui.label(format!("Reference: {}", p.reference.map_or("set when tracking starts".into(), |r| fps.timecode(r))));
                });
                ui.horizontal(|ui| {
                    if ui.button("Set Reference to Current Frame").on_hover_text("Keep the area where it is now and start over from this frame").clicked() {
                        p.polygon = p.quad(t);
                        p.track.clear();
                        p.reference = None;
                    }
                    if ui.button("Reset Area").clicked() {
                        p.polygon = crate::comp::Planar::default().polygon;
                        p.track.clear();
                        p.reference = None;
                    }
                });
                if clear_ui(ui, &mut p.track, t) && p.track.is_empty() {
                    p.reference = None;
                }
            }
            Op::PlanarTransform { tracker, invert } => {
                let name = tracker.and_then(|id| trackers.iter().find(|t| t.0 == id)).map_or("None", |t| t.1.as_str());
                egui::ComboBox::from_label("Planar tracker").selected_text(name).show_ui(ui, |ui| {
                    ui.selectable_value(tracker, None, "None");
                    for (id, name) in &trackers {
                        ui.selectable_value(tracker, Some(*id), name);
                    }
                });
                ui.checkbox(invert, "Invert (undo the motion)");
                ui.weak("Moves its input the way the tracked surface moves: draw a mask at the reference frame and it follows.");
            }
        }

        // Animatable values: ◇ starts animating (a key here), ◆ marks a key here (click to remove it).
        // Joined parts (Center X/Y, colour) share one key button.
        let mut toggles = Vec::new();
        let (mut go_key, mut menu) = (None, None);
        let (now, clip) = (self.timeline_mon.playhead, self.timeline.get(r).cloned());
        let animated: Vec<String> = node.anim.keys().cloned().collect();
        let keyed_here = |name: &str| node.anim.get(name).is_some_and(|c| c.find(kt).is_some());
        let mut first_of_group = std::collections::HashSet::new();
        let defaults = op.default_values();
        let sizes = op.xform_mut().map(|x| x.sizes.is_some());
        let mut two = sizes;
        let own = self.clip_size(r);
        for p in op.params() {
            if let ("Size" | "Size X", Some(two)) = (p.name, &mut two) {
                ui.horizontal(|ui| {
                    ui.add_space(KEYS_W + ui.spacing().item_spacing.x);
                    let mut one = !*two;
                    ui.checkbox(&mut one, "Use size and aspect").on_hover_text("On: one size, and an aspect that makes the picture wider or narrower. Off: a size across (X) and one down (Y).");
                    *two = !one;
                });
            }
            match p.name {
                "Crop Left" if clip_fx && { shutter_ui(ui, &mut node.shutter, self.fps()); section_head(ui, "Cropping", "No cropping, keyframes too") } => reset = Some(FxPart::Crop),
                "Opacity" if clip_fx => {
                    if section_head(ui, "Composite", "Normal mode and fully opaque, keyframes too") {
                        reset = Some(FxPart::Opacity);
                    }
                    self.blend_ui(ui, r, reset == Some(FxPart::Opacity));
                }
                _ => {}
            }
            ui.horizontal(|ui| {
                let group = node.joined_group(p.name);
                let shows_key = group.is_none_or(|g| first_of_group.insert(g.0));
                if shows_key {
                    let what = group.map_or(p.name.to_string(), |g| format!("{} ({})", g.0, g.1.join(", ")));
                    let (curve, here) = (node.anim.get(p.name), keyed_here(p.name));
                    let times = curve.iter().flat_map(|c| &c.keys).filter(|k| k.t != kt).filter_map(|k| clip.as_ref().map(|c| (c, c.when(k.t)))).filter(|(c, t)| (c.start..c.end()).contains(t));
                    let (key, go) = key_buttons(ui, &what, here, curve.is_some(), around(times.map(|t| t.1), now));
                    go_key = go.or(go_key);
                    if key.clicked() {
                        toggles.push(p.name);
                    }
                    if here {
                        key.context_menu(|ui| {
                            let lane = Lane { label: group.map_or(p.name, |g| g.0).into(), names: node.linked(p.name), joined: group.is_some() };
                            let mut n = node.clone();
                            key_menu(ui, &mut n, Some(&lane), kt);
                            menu = Some(n).filter(|n| n != node);
                        });
                    }
                } else {
                    ui.add_space(KEYS_W + ui.spacing().item_spacing.x);
                }
                let log = sizes.is_some() && matches!(p.name, "Size" | "Aspect" | "Size X" | "Size Y");
                // The Inspector node uses editing words for its transform.
                let label = match p.name {
                    "Center X" if clip_fx => "Position X",
                    "Center Y" if clip_fx => "Position Y",
                    "Angle" if clip_fx => "Rotation",
                    n => n,
                };
                let default = defaults.iter().find(|d| d.0 == p.name).map_or(*p.value, |d| d.1);
                if p.name == FRAME {
                    ui.label(label);
                    ui.add(egui::DragValue::new(p.value).speed(0.2).range(p.range).max_decimals(2)).on_hover_text("Drag, or click to type");
                    return;
                }
                // The Inspector shows the timeline's pixels, counted from the middle and upwards, and percent.
                let (mid, k) = match p.name {
                    "Center X" if clip_fx => (0.5, own[0]),
                    "Center Y" if clip_fx => (0.5, -own[1]),
                    "Crop Left" | "Crop Right" if clip_fx => (0.0, own[0]),
                    "Crop Top" | "Crop Bottom" if clip_fx => (0.0, own[1]),
                    "Opacity" if clip_fx => (0.0, 100.0),
                    _ => (0.0, 1.0),
                };
                let show = |v: f32| (v - mid) * k + 0.0; // + 0.0: no "-0"
                let (a, b, mut v) = (show(*p.range.start()), show(*p.range.end()), show(*p.value));
                let shown = v;
                dial(ui, label, &mut v, a.min(b)..=a.max(b), log, show(default));
                if v != shown {
                    *p.value = mid + v / k;
                }
            });
        }
        if op.inputs() == ["Mask"] && !op.is_source() && node.inputs[0].is_some() {
            ui.horizontal(|ui| {
                ui.label("With the mask before it").on_hover_text("What this shape does to the mask wired into it");
                for c in Combine::ALL {
                    ui.selectable_value(&mut node.combine, c, format!("{c:?}"));
                }
            });
        }
        if !clip_fx && op.moves() {
            shutter_ui(ui, &mut node.shutter, self.fps());
        }
        if let Some((g, _)) = node.groups().into_iter().find(|g| node.split.contains(g.0) && g.1.iter().any(|d| animated.iter().any(|a| a == d))) {
            ui.weak(format!("{g} is split: each part has its own keys and easing (Join in the Spline panel)."));
        }
        let now = op.clone();
        node.edit_at(kt, op);
        if let Some(two) = two {
            node.use_sizes(two);
        }
        let blur = Some(node.shutter).filter(|s| *s != shutter);
        if shape_key {
            node.toggle_key(SHAPE, kt);
        }
        for name in toggles {
            node.toggle_key(name, kt);
        }
        if let Some(n) = menu {
            *node = n;
        }
        if let Some(t) = go_key {
            self.timeline_mon.seek(&self.audio.clone(), t);
        }
        if let Some(part) = reset {
            comp.reset_clip_fx(part);
        }
        if comp != orig {
            self.set_comp(r, comp);
        }
        if clip_fx && (reset.is_some() || now != was || two != sizes || blur.is_some()) {
            self.edit_selected_with(r, |c, id, t, k| {
                if let Some(n) = c.node_mut(id) {
                    n.follow(t, &was, &now, k);
                    if let Some(two) = two.filter(|_| two != sizes) {
                        n.use_sizes(two);
                    }
                    n.shutter = blur.unwrap_or(n.shutter);
                }
                if let Some(part) = reset {
                    c.reset_clip_fx(part);
                }
            });
        }
        if stop && let Some(j) = &self.track_job {
            j.stop.store(true, Ordering::Relaxed);
        }
        if let Some((forward, all)) = go {
            self.start_track(r, Target::Node(id), vec![(t, forward, all)], ui.ctx());
        }
        if let Some(go) = smart_go {
            self.start_smart(r, Target::Node(id), go, ui.ctx());
        }
        if let Some(j) = &self.track_job {
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(if j.target == Target::Node(id) { "Tracking…" } else { "Another tracker is running" });
            });
        }
    }

    /// The left viewer: one node's picture (double-click a node to pick it).
    fn node_viewer(&mut self, ui: &mut egui::Ui, target: Option<ClipRef>) {
        let comp = target.map(|r| self.comp_of(r));
        let shown = self.comp_view.and_then(|v| comp.as_ref()?.node(v)).map(|n| n.name.clone());
        strip(ui, |ui| {
            let width = self.canvas().map(|c| c[0]).filter(|_| shown.is_some());
            super::widgets::zoom_menu(ui, &mut self.node_mon, width, &mut self.prefs);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                super::widgets::drop_menu(ui, shown.as_deref().unwrap_or("Pick a node"), |ui| {
                    ui.selectable_value(&mut self.comp_view, None, "Nothing");
                    for n in comp.iter().flat_map(|c| &c.nodes).filter(|n| n.op != Op::MediaOut) {
                        ui.selectable_value(&mut self.comp_view, Some(n.id), &n.name);
                    }
                });
            });
        });
        let (rect, resp) = ui.allocate_exact_size(ui.available_size().max(vec2(10.0, 10.0)), Sense::click_and_drag());
        self.node_mon.navigate(ui, &resp);
        self.node_mon.paint(ui, rect, "Double-click a node to see it here");
    }

    fn comp_viewer(&mut self, ui: &mut egui::Ui, target: Option<ClipRef>) {
        let name = self.timelines[self.current_tl].name.clone();
        let node = target.zip(self.right_node()).and_then(|(r, n)| self.comp_of(r).node(n).map(|n| n.name.clone()));
        self.viewer_strip(ui, false, &name, |app, ui| {
            if let Some(n) = node
                && ui.button(format!("{n}  ×")).on_hover_text("This node instead of the output. Click to see the output again").clicked()
            {
                app.comp_right = None;
            }
        });
        let (rect, resp) = ui.allocate_exact_size(ui.available_size().max(vec2(10.0, 10.0)), Sense::click_and_drag());
        let moving = self.timeline_mon.navigate(ui, &resp);
        self.timeline_mon.paint(ui, rect, "Move the playhead over a clip");
        // A middle-drag over a handle moves the picture, not the handle: it draws, but gets no drag.
        let resp = if moving { ui.interact(rect, resp.id.with("moving"), Sense::hover()) } else { resp };
        if let (Some(r), Some(sel)) = (target, self.comp_sel)
            && let Some(img) = self.clip_rect(r, rect)
        {
            self.overlays(ui, &resp, rect, img, r, self.comp_of(r), sel);
        }
    }

    /// The Edit page's box round the selected clip at the playhead: a title's own text, else the inspector's settings.
    pub(super) fn clip_box(&mut self, ui: &egui::Ui, resp: &egui::Response, rect: Rect) {
        let refs = self.selection.first().map_or_else(Vec::new, |&r| self.timeline.with_links(r));
        let Some(r) = refs.into_iter().find(|r| r.kind == Kind::Video) else { return };
        let here = self.timeline.get(r).is_some_and(|c| !c.disabled && !c.caption && (c.start..c.end()).contains(&self.timeline_mon.playhead));
        let Some(img) = self.clip_rect(r, rect).filter(|_| here && !self.timeline.video[r.track].locked) else { return };
        let mut comp = self.comp_of(r);
        let kt = self.clip_fps(r).snap(self.clip_time(r));
        // A title that was moved as a picture stays one: its text isn't where its own settings say.
        let moved = comp.nodes.iter().any(|n| matches!(&*n.op_at(kt), Op::Inspector(c) if !c.xform.is_still()));
        let texts: Vec<(u32, [f32; 4])> = comp.nodes.iter().filter(|n| !moved && !n.off).filter_map(|n| match &*n.op_at(kt) {
            Op::Text(t) => Some((n.id, crate::text::area(t, img.width() / img.height())?)),
            _ => None,
        }).collect();
        if ui.input(|i| i.pointer.primary_pressed()) && let Some(p) = resp.hover_pos() {
            let p = (p - img.min) / img.size();
            let on = texts.iter().rev().find(|(_, a)| (a[0]..a[2]).contains(&p.x) && (a[1]..a[3]).contains(&p.y));
            self.comp_sel = on.map(|t| t.0).or(self.comp_sel);
        }
        let sel = texts.iter().find(|t| Some(t.0) == self.comp_sel).or(texts.first()).map(|t| t.0);
        let sel = sel.unwrap_or_else(|| comp.inspector()); // only saved once it's dragged
        self.overlays(ui, resp, rect, img, r, comp, sel);
    }

    /// Dynamic Zoom's start and end over the whole picture: drag inside a box to move it, a corner to size it.
    pub(super) fn zoom_overlay(&mut self, ui: &egui::Ui, resp: &egui::Response, rect: Rect, r: ClipRef) {
        use crate::timeline::Zoom;
        let (Some(img), Some(zoom)) = (self.clip_rect(r, rect), self.timeline.get(r).and_then(|c| c.zoom)) else { return };
        let place = |z: &Zoom| z.parts().map(|(m, size)| Rect::from_center_size(img.min + vec2(m[0], m[1]) * img.size(), img.size() / size));
        let boxes = place(&zoom);
        let corners = |b: Rect| [b.left_top(), b.right_top(), b.right_bottom(), b.left_bottom()];
        // The end first: where both are the same, that's the one to pull away. Inside both, the smaller one.
        let near = |p: Pos2| {
            let corner = [1, 0].into_iter().flat_map(|i| corners(boxes[i]).map(|c| (i, c.distance(p)))).filter(|c| c.1 < 14.0).min_by(|a, b| a.1.total_cmp(&b.1));
            let inside = || [1, 0].into_iter().filter(|&i| boxes[i].contains(p)).min_by(|&a, &b| boxes[a].area().total_cmp(&boxes[b].area()));
            corner.map(|c| (c.0, true)).or_else(|| inside().map(|i| (i, false)))
        };
        let painter = ui.painter().with_clip_rect(rect);
        for (b, (name, color)) in boxes.into_iter().zip([("Start", Color32::from_rgb(90, 200, 110)), ("End", Color32::from_rgb(230, 85, 75))]) {
            painter.rect_stroke(b, 0.0, Stroke::new(1.5, color), egui::StrokeKind::Inside);
            for p in corners(b) {
                painter.circle(p, 5.0, Color32::from_black_alpha(120), Stroke::new(1.5, color));
            }
            // At opposite corners, so both can be read where the boxes are the same.
            let (at, align) = if name == "Start" { (b.left_top() + vec2(9.0, 7.0), egui::Align2::LEFT_TOP) } else { (b.right_bottom() - vec2(9.0, 7.0), egui::Align2::RIGHT_BOTTOM) };
            painter.text(at + vec2(1.0, 1.0), align, name, egui::FontId::proportional(13.0), Color32::from_black_alpha(200));
            painter.text(at, align, name, egui::FontId::proportional(13.0), color);
        }
        let id = resp.id.with("zoom");
        if resp.drag_started_by(egui::PointerButton::Primary)
            && let Some(p) = ui.input(|i| i.pointer.press_origin())
        {
            ui.data_mut(|d| d.insert_temp(id, near(p).map(|(i, size)| (i, size, zoom, p))));
        }
        let held = ui.data(|d| d.get_temp::<Option<(usize, bool, Zoom, Pos2)>>(id)).flatten().filter(|_| resp.dragged_by(egui::PointerButton::Primary));
        if let Some((_, sizing)) = held.map(|h| (h.0, h.1)).or(resp.hover_pos().and_then(near)) {
            ui.ctx().set_cursor_icon(if sizing { egui::CursorIcon::Crosshair } else { egui::CursorIcon::Move });
        }
        if let (Some((i, sizing, start, from)), Some(p)) = (held, resp.interact_pointer_pos()) {
            let ((mid, size), c, by) = (start.parts()[i], place(&start)[i].center(), (p - from) / img.size());
            let new = if sizing { (mid, (size * from.distance(c) / p.distance(c).max(1.0)).clamp(1.0, 4.0)) } else { ([mid[0] + by.x, mid[1] + by.y], size) };
            let mut z = start;
            *(if i == 0 { &mut z.from } else { &mut z.to }) = new;
            let kept = z.parts()[i]; // so the inspector shows where it really is
            *(if i == 0 { &mut z.from } else { &mut z.to }) = kept;
            if z != zoom {
                self.look_before.get_or_insert_with(|| self.timeline.clone());
                for r in self.selected_with(r).into_iter().chain([r]) {
                    if let Some(c) = self.timeline.get_mut(r) {
                        c.zoom = Some(z);
                    }
                }
            }
        }
    }

    /// On-screen controls for the selected node: a box to move, size and turn a picture, tracker boxes, planar corners.
    #[allow(clippy::too_many_arguments)]
    fn overlays(&mut self, ui: &egui::Ui, resp: &egui::Response, clip: Rect, img: Rect, r: ClipRef, orig: Comp, sel: u32) {
        let Some(node) = orig.node(sel) else { return };
        if let Op::Smart(m) = &node.op {
            let mut m = m.clone();
            if self.smart_overlay(ui, resp, clip, img, r, &mut m) {
                let mut comp = orig.clone();
                comp.node_mut(sel).unwrap().op = Op::Smart(m);
                self.set_comp(r, comp);
                self.start_smart(r, Target::Node(sel), super::smart::Go::Frame, ui.ctx());
            }
            return;
        }
        if matches!(node.op, Op::Polygon(_)) {
            return self.polygon_overlay(ui, resp, clip, img, r, orig, sel);
        }
        let t = self.clip_time(r);
        let to_s = |p: [f32; 2]| pos2(img.left() + p[0] * img.width(), img.top() + p[1] * img.height());
        let to_n = |q: Pos2| [(q.x - img.left()) / img.width(), (q.y - img.top()) / img.height()];
        let hu = img.height();
        let painter = ui.painter().with_clip_rect(clip);
        let line = Stroke::new(1.5, Color32::from_rgb(255, 210, 90));
        let mut handles: Vec<(Handle, Pos2)> = Vec::new();
        let kt = self.clip_fps(r).snap(t);
        let shown = node.op_at(kt);
        let mut quad = None;
        match &*shown {
            Op::Transform(x) | Op::Merge { xform: x, .. } | Op::Inspector(crate::comp::ClipFx { xform: x, .. }) => {
                let m = x.matrix((img.width() as usize).max(1), (img.height() as usize).max(1));
                quad = Some([[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]].map(|c| to_s(apply(&m, c).map(|v| v as f32))));
                // The knob is on a stalk from the middle, so it's in view however big the picture is.
                let (c, a) = (to_s(x.center), x.angle.to_radians());
                let knob = c - vec2(a.sin(), a.cos()) * 44.0;
                painter.line_segment([c, knob], line);
                painter.circle_filled(c, 2.5, line.color);
                handles.push((Handle::Turn, knob));
            }
            Op::Text(x) => quad = crate::text::area(x, img.width() / hu).map(|[l, t, r, b]| [[l, t], [r, t], [r, b], [l, b]].map(to_s)),
            Op::Rectangle(s) | Op::Ellipse(s) => {
                let c = to_s(s.center);
                let a = -s.angle.to_radians();
                let pt = |u: f32, v: f32| c + vec2((u * a.cos() - v * a.sin()) * hu, (u * a.sin() + v * a.cos()) * hu);
                let (hw, hh) = (s.size[0] / 2.0, s.size[1] / 2.0);
                let outline: Vec<Pos2> = if matches!(*shown, Op::Ellipse(_)) {
                    (0..=48).map(|i| (i as f32 / 48.0) * std::f32::consts::TAU).map(|k| pt(hw * k.cos(), hh * k.sin())).collect()
                } else {
                    // The mask's real corners: circular or squircle, at its corner radius.
                    let mut v: Vec<Pos2> = crate::comp::rounded_outline(hw, hh, s.corner, if s.squircle { 4.0 } else { 2.0 }, 10).into_iter().map(|q| pt(q[0], q[1])).collect();
                    v.push(v[0]);
                    v
                };
                painter.add(egui::Shape::line(outline, line));
                handles.extend([(Handle::Center, c), (Handle::Corner(0), pt(hw, hh))]);
            }
            Op::Tracker(p) => {
                let path: Vec<Pos2> = p.path.values().map(|v| to_s(*v)).collect();
                if path.len() > 1 {
                    painter.add(egui::Shape::line(path, Stroke::new(1.0, Color32::from_rgb(120, 200, 255))));
                }
                let c = to_s(p.pos(t));
                painter.rect_stroke(Rect::from_center_size(c, vec2(p.search[0], p.search[1]) * 2.0 * hu), 0.0, Stroke::new(1.0, Color32::from_gray(200)), StrokeKind::Middle);
                painter.rect_stroke(Rect::from_center_size(c, vec2(p.pattern[0], p.pattern[1]) * 2.0 * hu), 0.0, line, StrokeKind::Middle);
                handles.push((Handle::Center, c));
            }
            Op::PlanarTracker(p) => {
                let quad: Vec<Pos2> = p.quad(t).iter().map(|q| to_s(*q)).collect();
                painter.add(egui::Shape::closed_line(quad.clone(), line));
                handles.extend(quad.into_iter().enumerate().map(|(i, q)| (Handle::Corner(i), q)));
            }
            Op::Fx(f) if f.name == "Corner Pin" => {
                let quad = crate::fx::corners(f).map(to_s);
                painter.add(egui::Shape::closed_line(quad.to_vec(), line));
                handles.extend(quad.into_iter().enumerate().map(|(i, q)| (Handle::Corner(i), q)));
            }
            _ => {}
        }
        if let Some(q) = quad {
            painter.add(egui::Shape::closed_line(q.to_vec(), line));
            handles.extend(q.map(|p| (Handle::Size, p)));
        }
        let near = |p: Pos2| {
            let inside = |q: [Pos2; 4]| {
                let side = |i: usize| { let (a, b) = (q[i], q[(i + 1) % 4] - q[i]); b.x * (p - a).y - b.y * (p - a).x };
                (0..4).all(|i| side(i) >= 0.0) || (0..4).all(|i| side(i) <= 0.0)
            };
            let on = handles.iter().filter(|h| h.1.distance(p) < 14.0).min_by(|a, b| a.1.distance(p).total_cmp(&b.1.distance(p))).map(|h| h.0);
            on.or(quad.filter(|q| inside(*q)).map(|_| Handle::Move))
        };
        if let Some(h) = self.overlay_drag.or(resp.hover_pos().and_then(near)) {
            ui.ctx().set_cursor_icon(match h {
                Handle::Move | Handle::Center => egui::CursorIcon::Move,
                Handle::Size | Handle::Corner(_) => egui::CursorIcon::Crosshair,
                Handle::Turn => egui::CursorIcon::Grab,
            });
        }
        for (_, p) in &handles {
            painter.circle(*p, 5.0, Color32::from_black_alpha(120), Stroke::new(1.5, Color32::WHITE));
        }
        if resp.drag_started_by(egui::PointerButton::Primary)
            && let Some(p) = ui.input(|i| i.pointer.press_origin())
        {
            self.overlay_drag = near(p);
            ui.data_mut(|d| d.insert_temp(resp.id, (shown.clone().into_owned(), p)));
        }
        if let (Some(h), Some(p)) = (self.overlay_drag, resp.interact_pointer_pos())
            && resp.dragged_by(egui::PointerButton::Primary)
        {
            // How things were when the drag began, and where.
            let Some((start, from)) = ui.data(|d| d.get_temp::<(Op, Pos2)>(resp.id)) else { return };
            let straight = ui.input(|i| i.modifiers.shift);
            let by = match p - from {
                d if !straight => d,
                d if d.x.abs() > d.y.abs() => vec2(d.x, 0.0),
                d => vec2(0.0, d.y),
            };
            let place = |c: [f32; 2]| [c[0] + by.x / img.width(), c[1] + by.y / img.height()];
            let grow = |c: [f32; 2]| p.distance(to_s(c)) / from.distance(to_s(c)).max(1.0);
            let n = to_n(p);
            let frame = self.clip_fps(r).time_of(1);
            let mut comp = orig.clone();
            let mut moved = None;
            if let Some(node) = comp.node_mut(sel) {
                // Centres go through `edit_at` so an animated centre gets a key here.
                let mut edited = node.op_at(kt).into_owned();
                match (&mut edited, h) {
                    (Op::Transform(x) | Op::Merge { xform: x, .. } | Op::Inspector(crate::comp::ClipFx { xform: x, .. }), _) => {
                        let (Op::Transform(was) | Op::Merge { xform: was, .. } | Op::Inspector(crate::comp::ClipFx { xform: was, .. })) = &start else { return };
                        let c = to_s(was.center);
                        match h {
                            Handle::Move => x.center = place(was.center),
                            Handle::Size => {
                                let k = grow(was.center);
                                x.size = (was.size * k).clamp(0.01, 10.0);
                                x.sizes = was.sizes.map(|s| s.map(|v| (v * k).clamp(0.01, 10.0)));
                            }
                            _ => {
                                let a = (was.angle + ((from - c).angle() - (p - c).angle()).to_degrees() + 180.0).rem_euclid(360.0) - 180.0;
                                x.angle = if straight { (a / 15.0).round() * 15.0 } else { a };
                            }
                        }
                    }
                    (Op::Text(x), _) => {
                        let Op::Text(was) = &start else { return };
                        if h == Handle::Move {
                            x.center = place(was.center);
                        } else {
                            x.size = (was.size * grow(was.center)).clamp(0.01, 1.0);
                        }
                    }
                    (Op::Fx(f), Handle::Corner(i)) => f.v.iter_mut().skip(2 * i).zip(n).for_each(|(v, n)| *v = n.clamp(-1.0, 2.0)),
                    (Op::Rectangle(s) | Op::Ellipse(s), Handle::Center) => s.center = n,
                    (Op::Rectangle(s) | Op::Ellipse(s), Handle::Corner(_)) => {
                        let (d, (sin, cos)) = ((p - to_s(s.center)) / hu, (-s.angle.to_radians()).sin_cos());
                        s.size = [d.x * cos + d.y * sin, d.y * cos - d.x * sin].map(|v| (v.abs() * 2.0).clamp(0.0, 4.0));
                    }
                    _ => {}
                }
                moved = Some((node.op_at(kt).into_owned(), edited.clone()));
                node.edit_at(kt, edited);
                match (&mut node.op, h) {
                    (Op::Tracker(p), Handle::Center) => {
                        // On a tracked frame, correct that frame; otherwise move where tracking starts.
                        match p.path.range(..=t).next_back().map(|(k, _)| *k) {
                            Some(k) if t - k < frame => {
                                p.path.insert(k, n);
                            }
                            _ => p.center = n,
                        }
                    }
                    (Op::PlanarTracker(p), Handle::Corner(i)) => {
                        if let Some(inv) = invert(&p.h(t)) {
                            p.polygon[i] = apply(&inv, [n[0] as f64, n[1] as f64]).map(|v| v as f32);
                        }
                    }
                    _ => {}
                }
            }
            if comp != orig {
                self.set_comp(r, comp);
                if let Some((was, now)) = moved.filter(|m| matches!(m.0, Op::Inspector(_))) {
                    self.edit_selected_with(r, |c, id, t, k| c.node_mut(id).into_iter().for_each(|n| n.follow(t, &was, &now, k)));
                }
            }
        }
        if !ui.input(|i| i.pointer.any_down()) {
            self.overlay_drag = None;
        }
    }

    /// A polygon's points in the viewer: draw it click by click, then drag, add and remove points.
    #[allow(clippy::too_many_arguments)]
    fn polygon_overlay(&mut self, ui: &egui::Ui, resp: &egui::Response, clip: Rect, img: Rect, r: ClipRef, mut comp: Comp, sel: u32) {
        let kt = self.clip_fps(r).snap(self.clip_time(r));
        let Some(Op::Polygon(shown)) = comp.node(sel).map(|n| n.op_at(kt).into_owned()) else { return };
        // Points are kept as they are before the node's own move, turn and zoom.
        let (w, h) = (img.width() as usize, img.height() as usize);
        let there = shown.xform.matrix(w.max(1), h.max(1));
        let Some(back) = invert(&there) else { return };
        let to_s = |p: [f32; 2]| pos2(img.left() + p[0] * img.width(), img.top() + p[1] * img.height());
        let place = |p: [f32; 2]| to_s(apply(&there, p.map(f64::from)).map(|v| v as f32));
        let from = |q: Pos2| apply(&back, [((q.x - img.left()) / img.width()) as f64, ((q.y - img.top()) / img.height()) as f64]).map(|v| v as f32);
        let spots: Vec<Pos2> = shown.points.iter().map(|p| place(*p)).collect();
        let painter = ui.painter().with_clip_rect(clip);
        let line = Stroke::new(1.5, Color32::from_rgb(255, 210, 90));
        let outline: Vec<Pos2> = if shown.open { spots.clone() } else { shown.outline(w.max(1), h.max(1)).into_iter().map(to_s).collect() };
        let near = |q: Pos2| (0..spots.len()).filter(|&i| spots[i].distance(q) < 10.0).min_by(|&a, &b| spots[a].distance(q).total_cmp(&spots[b].distance(q)));
        let hover = resp.hover_pos();
        if shown.open {
            painter.add(egui::Shape::line(outline.clone(), line));
            if let (Some(last), Some(q)) = (spots.last(), hover) {
                painter.line_segment([*last, q], Stroke::new(1.0, line.color.gamma_multiply(0.6)));
            }
        } else {
            painter.add(egui::Shape::closed_line(outline.clone(), line));
            if shown.smooth && shown.spline {
                painter.add(egui::Shape::closed_line(spots.clone(), Stroke::new(1.0, line.color.gamma_multiply(0.35))));
            }
        }
        for (i, p) in spots.iter().enumerate() {
            let hot = hover.and_then(near) == Some(i) || self.overlay_drag == Some(Handle::Corner(i));
            painter.circle(*p, if hot { 6.0 } else { 4.5 }, if hot { line.color } else { Color32::from_black_alpha(140) }, Stroke::new(1.5, Color32::WHITE));
        }
        let before = comp.clone();
        let Some(Op::Polygon(poly)) = comp.node_mut(sel).map(|n| &mut n.op) else { return };
        let at = resp.interact_pointer_pos();
        if shown.open {
            ui.ctx().set_cursor_icon(if hover.is_some() { egui::CursorIcon::Crosshair } else { egui::CursorIcon::Default });
            // On the press, so a hand that moves a little while clicking still sets the point.
            if let Some(q) = ui.input(|i| i.pointer.primary_pressed().then(|| i.pointer.interact_pos()).flatten()).filter(|_| resp.hovered()) {
                if poly.points.len() >= 3 && near(q) == Some(0) {
                    poly.open = false;
                    poly.keys.insert(kt, poly.points.clone()); // from here on it's animated, as moving points elsewhere shows
                } else {
                    poly.points.push(from(q));
                }
            }
        } else {
            if let Some(q) = ui.input(|i| i.pointer.primary_pressed().then(|| i.pointer.interact_pos()).flatten()).filter(|_| resp.hovered()) {
                self.overlay_drag = near(q).map(Handle::Corner).or_else(|| {
                    // The outline has as many pieces between two points for every pair of them.
                    let per = outline.len() / spots.len().max(1);
                    let off = |i: usize| {
                        let (a, b) = (outline[i], outline[(i + 1) % outline.len()]);
                        let k = ((q - a).dot(b - a) / (b - a).length_sq().max(1e-6)).clamp(0.0, 1.0);
                        (a + (b - a) * k).distance(q)
                    };
                    let i = (0..outline.len()).min_by(|&a, &b| off(a).total_cmp(&off(b))).filter(|&i| off(i) < 7.0)?;
                    let (side, per) = (i / per.max(1), per.max(1));
                    let (a, b) = (outline[i], outline[(i + 1) % outline.len()]);
                    let k = ((q - a).dot(b - a) / (b - a).length_sq().max(1e-6)).clamp(0.0, 1.0);
                    poly.add_point(side, ((i % per) as f32 + k) / per as f32);
                    if poly.keys.is_empty() || poly.keys.contains_key(&kt) {
                        poly.move_point(side + 1, from(q), kt);
                    }
                    Some(Handle::Corner(side + 1))
                });
            }
            if let (Some(Handle::Corner(i)), Some(q)) = (self.overlay_drag, at.filter(|_| resp.dragged()))
            {
                poly.move_point(i, from(q), kt);
            }
            if resp.secondary_clicked() && poly.points.len() > 3 && let Some(i) = at.and_then(near) {
                poly.remove_point(i);
            }
        }
        if comp != before {
            self.set_comp(r, comp);
        }
        if !ui.input(|i| i.pointer.any_down()) {
            self.overlay_drag = None;
        }
    }

    /// Camera Shake on the Edit page: a button that adds it, then its settings.
    pub(super) fn shake_ui(&mut self, ui: &mut egui::Ui, r: ClipRef) {
        let mut comp = self.comp_of(r);
        let found = comp.nodes.iter().find(|n| matches!(&n.op, Op::Fx(f) if f.name == "Camera Shake")).map(|n| n.id);
        let press = ui.horizontal(|ui| {
            ui.label("Camera Shake");
            ui.button(if found.is_some() { "Remove" } else { "Add" }).on_hover_text("Move the picture as if the camera was held by hand").clicked()
        });
        match found {
            Some(id) if press.inner => {
                comp.remove(id);
                self.set_comp(r, comp);
            }
            None if press.inner => {
                comp.add_effect(Op::Fx(crate::fx::Fx::named("Camera Shake")));
                self.set_comp(r, comp);
            }
            Some(id) => {
                ui.push_id("shake", |ui| self.inspect_node(ui, r, comp, id));
            }
            None => {}
        }
    }

    /// The Edit page's simple stabilizer: one "Stabilizer" point tracker (Stabilize) right after Media In,
    /// tracking the middle of the picture through the whole clip. Fine-tune it on the Compose page.
    pub(super) fn stabilize_ui(&mut self, ui: &mut egui::Ui, r: ClipRef) {
        let comp = self.comp_of(r);
        let found = comp.nodes.iter().find_map(|n| match &n.op {
            Op::Tracker(p) if n.name == "Stabilizer" => Some((n.id, p.path.len())),
            _ => None,
        });
        let mut go = false;
        ui.horizontal(|ui| {
            ui.label("Stabilization");
            if let Some(j) = &self.track_job {
                ui.spinner();
                ui.weak("Tracking…");
                if ui.button("Stop").clicked() {
                    j.stop.store(true, Ordering::Relaxed);
                }
                return;
            }
            let tip = "Track the middle of the picture through the clip and hold it still";
            go = ui.button(if found.is_some() { "Track Again" } else { "Stabilize" }).on_hover_text(tip).clicked();
            if let Some((id, _)) = found
                && ui.button("Remove").clicked()
            {
                let mut c = comp.clone();
                c.remove(id);
                self.set_comp(r, c);
            }
        });
        if let Some((_, n)) = found {
            ui.weak(format!("{n} frames tracked. Raise Zoom to hide the moving edges; adjust the tracked spot on the Compose page."));
        }
        if !go {
            return;
        }
        let mut c = comp;
        let id = match found {
            Some((id, _)) => id,
            None => {
                let track = crate::comp::PointTrack {
                    operation: PointOp::Stabilize,
                    pattern: [0.06, 0.06],
                    search: [0.1, 0.1],
                    adapt: Adapt::EveryFrame, // the scene changes slowly over a long clip
                    ..Default::default()
                };
                let id = c.add(Op::Tracker(track), [230.0, 0.0]);
                c.node_mut(id).unwrap().name = "Stabilizer".into();
                if let Some(input) = c.nodes.iter().find(|n| n.op == Op::MediaIn).map(|n| n.id) {
                    c.insert_after(input, id);
                }
                id
            }
        };
        if let Some(Op::Tracker(p)) = c.node_mut(id).map(|n| &mut n.op) {
            p.path.clear();
            p.reference = None;
        }
        self.set_comp(r, c);
        if let Some(before) = self.look_before.take() {
            self.commit(before); // adding the node is its own undo step, before the track's
        }
        // Track the whole clip from its first frame.
        let (start, from) = self.timeline.get(r).map_or((0, 0), |c| (c.start, c.file_range().0)); // backwards, the file's first is the clip's last
        self.timeline_mon.seek(&self.audio.clone(), start);
        self.start_track(r, Target::Node(id), vec![(from, true, true)], ui.ctx());
    }

    /// Track in one or more passes: (from, forward, the whole way or one frame).
    pub(super) fn start_track(&mut self, r: ClipRef, target: Target, passes: Vec<(i64, bool, bool)>, ctx: &egui::Context) {
        let Some(c) = self.timeline.get(r).cloned() else { return };
        if self.track_job.is_some() || self.is_locked(r) {
            return;
        }
        let path = self.media[c.media].path.clone();
        let fps = Fps::of(&self.media[c.media].info);
        let comp = self.comp_of(r).paced((if c.rate.speed < 0.0 { -fps.0 } else { fps.0 }, fps.1));
        let op = match target {
            Target::Node(id) => comp.node(id).map(|n| n.op.clone()),
            Target::Grade(i) => self.grade_of(r).nodes().nth(i).and_then(|n| n.smart.clone()).map(Op::Smart),
            // Its shape moves, turns and grows with what's under it.
            Target::Window(i) => self.grade_of(r).nodes().nth(i).and_then(|n| n.window.clone()).map(|w| {
                let info = &self.media[c.media].info;
                let polygon = w.corners(info.width as f32 / info.height.max(1) as f32);
                Op::PlanarTracker(crate::comp::Planar { polygon, reference: Some(0), motion: track::Motion::TranslationRotationScale, track: w.track, ..Default::default() })
            }),
        };
        let Some(op) = op else { return };
        // A stroke and the mask it makes are one undo step.
        let before = self.look_before.take().unwrap_or_else(|| self.timeline.clone());
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, ctx, flag) = (self.tx.clone(), ctx.clone(), stop.clone());
        let (range, best) = (c.file_range(), self.prefs.smart_best);
        std::thread::spawn(move || {
            let (mut result, mut tracker) = (Ok(String::new()), smart::Tracker::default());
            tracker.best = best;
            for (from, forward, all) in passes {
                if result.is_ok() && !flag.load(Ordering::Relaxed) {
                    result = run_track(&path, &comp, target, &op, &mut tracker, from, range, forward, all, &tx, &ctx, &flag);
                }
            }
            let _ = tx.send(Msg::Track(flag, TrackMsg::Done(result)));
            ctx.request_repaint();
        });
        self.timeline_mon.pause(&self.audio);
        self.track_job = Some(TrackJob { clip: r, target, stop, before });
        self.status = "Tracking…".into();
    }

    /// Stop a running tracker and keep what it has, before the timeline it writes to is swapped or closed.
    pub(super) fn end_track(&mut self) {
        if let Some(job) = self.track_job.take() {
            job.stop.store(true, Ordering::Relaxed);
            self.commit(job.before);
        }
    }

    /// A tracker knows its colour node by number only: stop it before the nodes of clip `r` change places.
    pub(super) fn end_grade_track(&mut self, r: ClipRef) {
        if self.track_job.as_ref().is_some_and(|j| j.clip == r && !matches!(j.target, Target::Node(_))) {
            self.end_track();
        }
    }

    pub(super) fn on_track(&mut self, from: Arc<AtomicBool>, m: TrackMsg) {
        // A tracker that was ended may still have messages on the way.
        let Some(job) = self.track_job.as_ref().filter(|j| Arc::ptr_eq(&j.stop, &from)) else { return };
        let (r, target) = (job.clip, job.target);
        if let TrackMsg::Done(result) = m {
            let job = self.track_job.take().unwrap();
            self.status = result.unwrap_or_else(|e| e);
            self.commit(job.before);
            return;
        }
        let Some(c) = self.timeline.get_mut(r) else { return };
        let (start, src_in, rate) = (c.start, c.src_in, c.rate.clone());
        let mut follow = None;
        if let TrackMsg::Mask(t, span, mask) = m {
            let found = match target {
                Target::Node(id) => c.comp.as_mut().and_then(|c| Arc::make_mut(c).node_mut(id)).and_then(|n| if let Op::Smart(m) = &mut n.op { Some(m) } else { None }),
                Target::Grade(i) => c.grade.as_mut().map(Arc::make_mut).filter(|g| i <= g.more.len()).and_then(|g| g.node_mut(i).smart.as_mut()),
                Target::Window(_) => None,
            };
            if let Some(s) = found {
                s.strokes.iter_mut().filter(|s| (span.0..span.1).contains(&s.t)).for_each(|s| s.t = t);
                s.masks.insert(t, mask);
                follow = Some(t);
            }
        } else if let Target::Window(i) = target {
            if let (TrackMsg::Planar(t, h), Some(w)) = (m, c.grade.as_mut().map(Arc::make_mut).filter(|g| i <= g.more.len()).and_then(|g| g.node_mut(i).window.as_mut())) {
                w.track.insert(t, h);
                follow = Some(t);
            }
        } else if let Target::Node(id) = target
            && let Some(n) = Arc::make_mut(c.comp.get_or_insert_with(Default::default)).node_mut(id)
        {
            match (&mut n.op, m) {
                (Op::Tracker(p), TrackMsg::Reference(t)) => p.reference = Some(t),
                (Op::PlanarTracker(p), TrackMsg::Reference(t)) => p.reference = Some(t),
                (Op::Tracker(p), TrackMsg::Point(t, v)) => {
                    p.path.insert(t, v);
                    follow = Some(t);
                }
                (Op::PlanarTracker(p), TrackMsg::Planar(t, h)) => {
                    p.track.insert(t, h);
                    follow = Some(t);
                }
                _ => {}
            }
        }
        // The viewer follows the tracker.
        if let Some(t) = follow {
            self.timeline_mon.jump(start + (rate.when(t) - src_in).max(0));
        }
    }
}

/// Decode the clip from `from` onwards (or backwards) and track node `node` through it, streaming results.
#[allow(clippy::too_many_arguments)]
fn run_track(path: &Path, comp: &Comp, target: Target, op: &Op, tracker: &mut smart::Tracker, from: i64, range: (i64, i64), forward: bool, all: bool, tx: &Sender<Msg>, ctx: &egui::Context, stop: &Arc<AtomicBool>) -> Result<String, String> {
    let e = |e: windows::core::Error| e.message();
    mf::init_thread().map_err(e)?;
    // Fine edges are found in the whole picture.
    let max_width = if matches!(op, Op::Smart(_)) && tracker.best { 4096 } else { TRACK_WIDTH };
    let mut dec = Decoder::open(path, None, VideoOut::Rgb { max_width }, false).map_err(e)?;
    let (w, h) = (dec.width as usize, dec.height as usize);
    let channel = match op {
        Op::Tracker(p) => p.channel,
        Op::PlanarTracker(p) => p.channel,
        _ => Channel::Luma,
    };
    let send = |m: TrackMsg| {
        let _ = tx.send(Msg::Track(stop.clone(), m));
        ctx.request_repaint();
    };
    // A tracker sees what arrives at its Background input.
    // A colour node's mask sees the finished composition.
    // With other files or other moments in what it sees, that's put together as the viewer does.
    let view = if let Target::Node(id) = target { comp.node(id).and_then(|n| n.inputs.first().copied().flatten()) } else { None };
    let sees = view.is_some() || !matches!(target, Target::Node(_));
    let mut mixed = (sees && (comp.stretches(view) || comp.needs(view, 0).iter().any(|n| n.path.is_some()))).then(|| {
        let seg = Seg { path: Some(path.to_path_buf()), comp: Some(Arc::new(comp.clone())), view, ..Seg::default() };
        (Reels::new(None, max_width), Stack { size: (w as u32, h as u32), fps: Fps(30, 1), phase: 0, layers: vec![Layer { seg, ..Layer::default() }] })
    });
    let mut look = |time: i64, rgba: Vec<u8>| {
        if let Some((reels, stack)) = &mut mixed {
            // What can't be decoded was told by the viewer.
            return stack.render(reels, time, w, h).map_or(rgba, |i| i.to_rgba());
        }
        let img = Img::from_rgba(&rgba, w, h);
        match target {
            Target::Node(id) => comp.input_image(id, 0, &img, time).to_rgba(),
            _ if comp.is_passthrough(None) => rgba,
            _ => comp.render(img, time, None).to_rgba(),
        }
    };
    let mut gray = |time: i64, rgba: Vec<u8>| Gray::from_rgba(&look(time, rgba), w, h, channel);

    // The frame on screen at `from`, and (going forward) the one after it.
    dec.seek(from).map_err(e)?;
    let (mut first, mut pending) = (None, None);
    while let Some(s) = dec.read(VIDEO).map_err(e)? {
        if first.is_some() && s.time > from {
            pending = Some(s);
            break;
        }
        let past = s.time > from;
        first = Some(s);
        if past {
            break;
        }
    }
    let first = first.ok_or("No picture at the playhead")?;
    let t0 = first.time;
    let frame = SEC * dec.info.fps.1 as i64 / dec.info.fps.0.max(1) as i64;
    let rgba0 = dec.to_rgba(&first).map_err(e)?;
    drop(first);

    let (mut buf, mut end) = (Vec::new(), t0);
    let mut next_frame = || -> Result<Option<(i64, Vec<u8>)>, String> {
        let s = if forward {
            let s = match pending.take() {
                Some(s) => Some(s),
                None => dec.read(VIDEO).map_err(e)?,
            };
            s.filter(|s| s.time < range.1)
        } else {
            // Backwards: decode chunks forward (large frames in short ones, they take much memory), then hand them out in reverse.
            let chunk = if w > 1920 { (SEC / 4).max(frame * 2) } else { SEC };
            if buf.is_empty() {
                if end <= range.0 {
                    return Ok(None);
                }
                dec.seek((end - chunk).max(range.0)).map_err(e)?;
                while let Some(s) = dec.read(VIDEO).map_err(e)? {
                    if s.time >= end {
                        break;
                    }
                    if s.time >= range.0 {
                        buf.push(s);
                    }
                }
                match buf.first() {
                    Some(f) => end = f.time,
                    None => return Ok(None),
                }
            }
            buf.pop()
        };
        s.map(|s| Ok((s.time, dec.to_rgba(&s).map_err(e)?))).transpose()
    };

    let limit = if all { usize::MAX } else { 1 };
    let mut count = 0usize;
    let when = |t: i64| format!("{:.2} s into the clip", (t - range.0) as f64 / SEC as f64);
    match op {
        Op::Smart(m) => {
            let mut held = smart::MODEL.lock().unwrap_or_else(|p| p.into_inner());
            if held.as_ref().is_none_or(|m| m.best != tracker.best) {
                *held = None; // its memory first
                *held = Some(smart::Loaded::load(tracker.best).map_err(|x| format!("The Smart Mask model could not start: {}", x.message()))?);
            }
            let smart::Loaded { eyes, model, edges, .. } = held.as_mut().unwrap();
            tracker.restart();
            // The Best model is large: it looks at every few frames, and what it finds is carried to those between.
            let every: usize = if !tracker.best || !all { 1 } else if w * h > 2_500_000 { 4 } else { 8 };
            // Each on its own thread, so the graphics card never waits: this one decodes and prepares frames, while the
            // model looks at one, follows the thing in the one before that, and finds the fine edges of those before.
            let (feed, frames) = std::sync::mpsc::sync_channel::<(Arc<Shot>, Option<Vec<f32>>)>(every.div_ceil(2));
            let (show, views) = std::sync::mpsc::sync_channel::<(Arc<Shot>, Option<windows::core::Result<smart::Seen>>)>(1);
            let (pass_on, found) = std::sync::mpsc::sync_channel::<(Arc<Shot>, Arc<str>)>(every);
            // Two threads ask it.
            let (eyes, turn) = (&*eyes, &std::sync::Mutex::new(()));
            let see = move |picture: &[f32]| {
                let _turn = turn.lock().unwrap_or_else(|p| p.into_inner());
                eyes.see(picture)
            };
            let (send, when) = (&send, &when);
            let ran = std::thread::scope(|s| {
                let looking = s.spawn(move || {
                    let ready = mf::init_thread();
                    for (shot, picture) in frames {
                        if show.send((shot, picture.map(|p| ready.clone().and_then(|_| see(&p))))).is_err() {
                            break;
                        }
                    }
                });
                let model = s.spawn(move || -> Result<usize, String> {
                    mf::init_thread().map_err(e)?;
                    let mut count = 0;
                    let mut last: Option<(Arc<Shot>, Vec<f32>)> = None;
                    let mut wait: Vec<Arc<Shot>> = Vec::new();
                    for (shot, seen) in views {
                        if count > 0 && stop.load(Ordering::Relaxed) {
                            break;
                        }
                        let Some(seen) = seen else {
                            wait.push(shot);
                            continue;
                        };
                        if !tracker.knows_something() && !shot.points.iter().any(|p| p.1) {
                            return Err("Draw over the person or thing first".into());
                        }
                        let wrong = |t: i64| move |x: windows::core::Error| format!("Smart Mask stopped {}: {}", when(t), x.message());
                        let mask = seen.and_then(|seen| tracker.next(model, seen, &shot.points)).map_err(wrong(shot.t))?;
                        let sure = if every > 1 { smart::unpack(&mask) } else { Vec::new() };
                        let mut done = Vec::new();
                        if let Some((before, old)) = &last {
                            let mut look = |s: &Shot| see(&smart::picture(&s.rgba, w, h)).and_then(|seen| tracker.find(model, seen, &[], false)).map(|m| smart::unpack(&m)).map_err(wrong(s.t));
                            let between = crate::carry::between((before, old), &wait, (&shot, &sure), [w, h], &mut look)?;
                            done.extend(wait.drain(..).zip(between.iter().map(|m| smart::pack(m))));
                        }
                        done.push((shot.clone(), mask));
                        last = Some((shot, sure));
                        for d in done {
                            // Closed: the third thread stopped, and says why below.
                            if pass_on.send(d).is_err() {
                                return Ok(count);
                            }
                            count += 1;
                        }
                    }
                    Ok(count)
                });
                let edges = s.spawn(move || -> Result<(), String> {
                    mf::init_thread().map_err(e)?;
                    let mut fine = edges.as_ref().map(|e| crate::matte::Following::new(e, [w, h]));
                    let mut from = t0;
                    for next in found.into_iter().map(Some).chain([None]) {
                        let Some(fine) = &mut fine else {
                            if let Some((shot, mask)) = next {
                                send(TrackMsg::Mask(shot.t, shot.span, mask));
                            }
                            continue;
                        };
                        from = next.as_ref().map_or(from, |n| n.0.t);
                        for (shot, mask, alpha) in fine.next(next).map_err(|x| format!("Smart Mask stopped {}: {}", when(from), x.message()))? {
                            let name = crate::matte::keep(&alpha, w, h).map_err(|x| format!("The fine edges couldn't be saved: {x}"))?;
                            send(TrackMsg::Mask(shot.t, shot.span, format!("{mask}#{name}").into()));
                        }
                    }
                    Ok(())
                });
                let prepared = (|| {
                    let (mut next, mut n) = (Some((t0, rgba0)), 0);
                    while let Some((t, rgba)) = next {
                        let rgba = look(t, rgba);
                        next = if all && !stop.load(Ordering::Relaxed) { next_frame()? } else { None };
                        // Timecodes are rounded, so a frame may start a hair late.
                        let span = if n == 0 { (t.min(from), (t + frame).max(from + 1)) } else { (t - SEC / 1000, t + frame - SEC / 1000) };
                        let points = m.points(span);
                        let key = n % every == 0 || next.is_none() || !points.is_empty();
                        let picture = key.then(|| smart::picture(&rgba, w, h));
                        let planes = (every > 1).then(|| crate::carry::Planes::of(&rgba, w, h));
                        // Closed: the model stopped, and says why below.
                        if feed.send((Arc::new(Shot { t, span, rgba, planes, points }), picture)).is_err() {
                            break;
                        }
                        n += 1;
                    }
                    Ok::<_, String>(())
                })();
                drop(feed);
                let count = model.join().map_err(|_| "Smart Mask stopped unexpectedly")?;
                looking.join().map_err(|_| "Smart Mask stopped unexpectedly")?;
                edges.join().map_err(|_| "Smart Mask stopped unexpectedly")??;
                let count = count?;
                prepared.map(|_| count)
            });
            // A graphics card that was reset can't go on with what it had loaded: the next run starts afresh.
            if ran.is_err() {
                *held = None;
            }
            count = ran?;
            if !all {
                return Ok("Selected. Track to follow it through the clip".into());
            }
        }
        Op::Tracker(p) => {
            let g0 = gray(t0, rgba0);
            let px = |v: f32| ((v * h as f32) as usize).max(3);
            let (half, search) = ([px(p.pattern[0]), px(p.pattern[1])], [px(p.search[0]), px(p.search[1])]);
            let to_px = |q: [f32; 2]| [q[0] * w as f32 - 0.5, q[1] * h as f32 - 0.5];
            let to_norm = |q: [f32; 2]| [(q[0] + 0.5) / w as f32, (q[1] + 0.5) / h as f32];
            let mut pos = to_px(p.pos(t0));
            if p.reference.is_none() {
                send(TrackMsg::Reference(t0));
            }
            send(TrackMsg::Point(t0, to_norm(pos)));
            let mut tpl = track::template(&g0, pos, half);
            let mut vel = [0f32; 2];
            while count < limit && !stop.load(Ordering::Relaxed) {
                let Some((t, rgba)) = next_frame()? else { break };
                let g = gray(t, rgba);
                let guess = [pos[0] + vel[0], pos[1] + vel[1]];
                let found = track::match_template(&g, &tpl, guess, search)
                    .filter(|m| m.1 > 0.6)
                    .ok_or_else(|| format!("Lost the point {} after {count} frames. Try a bigger search area or a more distinct pattern.", when(t)))?
                    .0;
                vel = [found[0] - pos[0], found[1] - pos[1]];
                pos = found;
                send(TrackMsg::Point(t, to_norm(pos)));
                if p.adapt == Adapt::EveryFrame {
                    tpl = track::template(&g, pos, half);
                }
                count += 1;
            }
        }
        Op::PlanarTracker(p) => {
            let g0 = gray(t0, rgba0);
            let params = PlanarParams { motion: p.motion, max_features: p.max_features as usize, min_distance: p.min_distance, quality: p.quality, precision: p.precision };
            let mut hm = if p.reference.is_none() { IDENTITY } else { p.h(t0) };
            if p.reference.is_none() {
                send(TrackMsg::Reference(t0));
            }
            send(TrackMsg::Planar(t0, hm));
            let mut prev = track::pyramid(&g0, 4);
            while count < limit && !stop.load(Ordering::Relaxed) {
                let Some((t, rgba)) = next_frame()? else { break };
                let cur = track::pyramid(&gray(t, rgba), 4);
                let region: Vec<[f32; 2]> = p
                    .polygon
                    .iter()
                    .map(|q| {
                        let n = apply(&hm, [q[0] as f64, q[1] as f64]);
                        [(n[0] * w as f64 - 0.5) as f32, (n[1] * h as f64 - 0.5) as f32]
                    })
                    .collect();
                let (m, _) = track::planar_step(&prev, &cur, &region, &params).map_err(|err| format!("{err} {} (after {count} frames)", when(t)))?;
                hm = mul(&track::px_to_norm(&m, w, h), &hm);
                send(TrackMsg::Planar(t, hm));
                prev = cur;
                count += 1;
            }
        }
        _ => {}
    }
    Ok(if stop.load(Ordering::Relaxed) { format!("Tracking stopped after {count} frames") } else { format!("Tracked {count} frame(s)") })
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::comp::{Planar, PointTrack};
    use crate::mf::{EncodeSettings, Encoder};

    /// A 960x540 clip of a texture panning 3 px left and 2 px up per frame, through the real encoder.
    pub fn panning_clip(path: &Path, frames: i64) {
        mf::init_thread().unwrap();
        let (w, h) = (960usize, 540usize);
        let tex = track::tests::texture(1100, 640, 7);
        let enc = Encoder::create(path, None, &EncodeSettings { width: w as u32, height: h as u32, fps: (30, 1), bitrate: 20_000_000, hevc: false, audio: true, ..Default::default() }).unwrap();
        let frame = SEC / 30;
        for f in 0..frames as usize {
            let mut nv12 = vec![128u8; w * h * 3 / 2];
            for y in 0..h {
                for x in 0..w {
                    nv12[y * w + x] = (16.0 + 219.0 * tex.px[(y + 20 + 2 * f) * tex.w + x + 20 + 3 * f]) as u8;
                }
            }
            enc.write(enc.video, &mf::sample_from_bytes(&nv12).unwrap(), f as i64 * frame, frame).unwrap();
        }
        enc.finish().unwrap();
    }

    fn track(path: &Path, op: Op, forward: bool, from: i64) -> (Result<String, String>, Vec<TrackMsg>) {
        let mut comp = Comp::new();
        let id = comp.add(op, [0.0, 0.0]);
        let src = comp.nodes[0].id;
        comp.connect(src, id, 0);
        let (tx, rx) = std::sync::mpsc::channel();
        let op = comp.node(id).unwrap().op.clone();
        let r = run_track(path, &comp, Target::Node(id), &op, &mut smart::Tracker::default(), from, (0, 20 * SEC / 30), forward, true, &tx, &egui::Context::default(), &Arc::new(AtomicBool::new(false)));
        (r, rx.try_iter().filter_map(|m| if let Msg::Track(_, m) = m { Some(m) } else { None }).collect())
    }

    fn memory() -> String {
        let out = std::process::Command::new("tasklist").args(["/fi", &format!("PID eq {}", std::process::id()), "/fo", "csv", "/nh"]).output().unwrap();
        String::from_utf8_lossy(&out.stdout).trim().rsplit("\",\"").next().unwrap_or("").into()
    }

    /// Best on two seconds of 1080p, as the app runs it: frames a second, how far off, and memory.
    #[test]
    #[ignore]
    fn best_track_speed() {
        const N: usize = 60;
        // How far the camera moves a frame, in pixels.
        let pan = std::env::var("PAN").map_or(0.0, |v| v.parse().unwrap());
        let path = std::env::temp_dir().join(format!("rustcut-walker-{pan}.mp4"));
        let (w, h) = (1920, 1080);
        if !path.exists() {
            mf::init_thread().unwrap();
            let set = EncodeSettings { width: w as u32, height: h as u32, fps: (30, 1), bitrate: 30_000_000, ..Default::default() };
            let enc = Encoder::create(&path, None, &set).unwrap();
            for f in 0..N {
                let nv12 = crate::comp::rgba_to_nv12(&smart::tests::walker(w, h, f, pan).0, w, h);
                enc.write(enc.video, &mf::sample_from_bytes(&nv12).unwrap(), f as i64 * SEC / 30, SEC / 30).unwrap();
            }
            enc.finish().unwrap();
        }
        let mut comp = Comp::new();
        let stroke = smart::Stroke { t: 0, points: vec![[0.3, 0.2], [0.3, 0.3], [0.3, 0.47]], add: true };
        let id = comp.add(Op::Smart(smart::SmartMask { strokes: vec![stroke], ..Default::default() }), [0.0, 0.0]);
        comp.connect(comp.nodes[0].id, id, 0);
        let op = comp.node(id).unwrap().op.clone();
        let mut tracker = smart::Tracker::default();
        tracker.best = true;
        for round in 0..std::env::var("ROUNDS").map_or(2, |v| v.parse().unwrap()) {
            let (tx, rx) = std::sync::mpsc::channel();
            let watch = std::thread::spawn(move || {
                let (mut masks, mut times) = (Vec::new(), Vec::new());
                for m in rx {
                    if let Msg::Track(_, TrackMsg::Mask(t, _, m)) = m {
                        masks.push((t, m));
                        times.push(std::time::Instant::now());
                    }
                }
                (masks, times)
            });
            run_track(&path, &comp, Target::Node(id), &op, &mut tracker, 0, (0, 10 * SEC), true, true, &tx, &egui::Context::default(), &Arc::new(AtomicBool::new(false))).unwrap();
            drop(tx);
            let (masks, times) = watch.join().unwrap();
            assert_eq!(masks.len(), N);
            let mut off = Vec::new();
            for (t, m) in &masks {
                let (_, truth) = smart::tests::walker(w, h, (*t as f64 * 30.0 / SEC as f64).round() as usize, pan);
                let k = crate::matte::of(m).unwrap().at(w, h);
                off.push(k.iter().zip(&truth).map(|(a, b)| (a - b).abs()).sum::<f32>() / truth.iter().sum::<f32>() * 100.0);
            }
            let took = (times[N - 1] - times[9]).as_secs_f64() / (N - 10) as f64;
            println!("round {round}: {:.1} fps ({:.0} ms), off by {:.2} % (worst {:.2}), memory {}", 1.0 / took, took * 1000.0, off.iter().sum::<f32>() / N as f32, off.iter().cloned().fold(0.0, f32::max), memory());
        }
    }

    #[test]
    fn trackers_follow_a_pan_through_real_video() {
        let path = std::env::temp_dir().join("rustcut-track-test.mp4");
        panning_clip(&path, 20);
        let (dx, dy) = (-3.0 / 960.0, -2.0 / 540.0);

        // Point tracker, forward from frame 0: every frame lands on the pan.
        let (r, msgs) = track(&path, Op::Tracker(PointTrack::default()), true, 0);
        r.unwrap();
        let pts: Vec<(i64, [f32; 2])> = msgs.iter().filter_map(|m| if let TrackMsg::Point(t, p) = m { Some((*t, *p)) } else { None }).collect();
        assert_eq!(pts.len(), 20);
        let (first, last) = (pts[0].1, pts[19].1);
        assert!(((last[0] - first[0]) - 19.0 * dx).abs() < 1.5 / 960.0, "{first:?} → {last:?}");
        assert!(((last[1] - first[1]) - 19.0 * dy).abs() < 1.5 / 540.0, "{first:?} → {last:?}");

        // The Edit page stabilizer's settings (bigger pattern, re-taken every frame) don't drift either.
        let stab = PointTrack { operation: PointOp::Stabilize, pattern: [0.06, 0.06], search: [0.1, 0.1], adapt: Adapt::EveryFrame, ..PointTrack::default() };
        let (r, msgs) = track(&path, Op::Tracker(stab), true, 0);
        r.unwrap();
        let pts: Vec<[f32; 2]> = msgs.iter().filter_map(|m| if let TrackMsg::Point(_, p) = m { Some(*p) } else { None }).collect();
        assert_eq!(pts.len(), 20);
        let (first, last) = (pts[0], pts[19]);
        assert!(((last[0] - first[0]) - 19.0 * dx).abs() < 2.0 / 960.0 && ((last[1] - first[1]) - 19.0 * dy).abs() < 2.0 / 540.0, "stabilizer: {first:?} → {last:?}");

        // Behind a Time Stretcher at half speed everything goes half as far.
        let mut comp = Comp::new();
        let slow = comp.stretch(0.5, Fill::Flow);
        let id = comp.add(Op::Tracker(PointTrack::default()), [0.0; 2]);
        comp.connect(comp.nodes[0].id, slow, 0);
        comp.connect(slow, id, 0);
        let (tx, rx) = std::sync::mpsc::channel();
        run_track(&path, &comp, Target::Node(id), &comp.node(id).unwrap().op, &mut smart::Tracker::default(), 0, (0, 20 * SEC / 30), true, true, &tx, &egui::Context::default(), &Arc::new(AtomicBool::new(false))).unwrap();
        let pts: Vec<[f32; 2]> = rx.try_iter().filter_map(|m| if let Msg::Track(_, TrackMsg::Point(_, p)) = m { Some(p) } else { None }).collect();
        assert_eq!(pts.len(), 20);
        assert!((pts[19][0] - pts[0][0] - 9.5 * dx).abs() < 1.5 / 960.0, "{:?} → {:?}", pts[0], pts[19]);

        // Planar tracker, backward from the last frame: the area moves the other way, and H stays a pure shift.
        let planar = Planar { motion: Motion::Perspective, ..Planar::default() };
        let (r, msgs) = track(&path, Op::PlanarTracker(planar), false, 19 * SEC / 30);
        r.unwrap();
        let hs: Vec<Mat3> = msgs.iter().filter_map(|m| if let TrackMsg::Planar(_, h) = m { Some(*h) } else { None }).collect();
        assert_eq!(hs.len(), 20);
        let h = hs[19];
        let c = apply(&h, [0.5, 0.5]);
        assert!((c[0] - 0.5 + 19.0 * dx as f64).abs() < 2.0 / 960.0 && (c[1] - 0.5 + 19.0 * dy as f64).abs() < 2.0 / 540.0, "{h:?}");
        let _ = std::fs::remove_file(&path);
    }
}
