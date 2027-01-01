//! Edit page: media pool, source and timeline viewers, inspector and the multi-track timeline.

use std::collections::HashSet;

use eframe::egui::{self, Align, Align2, Color32, CursorIcon, FontId, Layout, Rect, RichText, Sense, Stroke, StrokeKind, pos2, vec2};

use super::keys::{KEYS_W, around, key_buttons};
use super::widgets::{LINE, PANEL, STRIP, bare, dial, dropped, empty_state, mode_button, pane, round_fill, round_stroke, split_line, strip, title, tool_button};
use super::effects::{CutRef, DragFx, library};
use super::{ACCENT, App, cutting, DragMedia, Page, SourceEdit, Then, Tool};
use crate::decode::is_generator;
use crate::monitor::{Fps, paint_fit};
use crate::timeline::{Clip, ClipRef, Kind, SEC, Timeline};

pub(super) const PLAYHEAD: Color32 = Color32::from_rgb(236, 76, 64);
pub(super) const VIDEO_CLIP: Color32 = Color32::from_rgb(68, 118, 158);
const TITLE_CLIP: Color32 = Color32::from_rgb(112, 76, 138);
const ADJUST_CLIP: Color32 = Color32::from_rgb(120, 104, 70);
/// Its file is missing.
const OFFLINE_CLIP: Color32 = Color32::from_rgb(128, 34, 30);
const AUDIO_CLIP: Color32 = Color32::from_rgb(63, 144, 98);
/// Clip and marker colours (an index into this is what's saved). The first is the usual marker colour.
pub const COLORS: [(&str, Color32); 8] = [
    ("Blue", Color32::from_rgb(90, 170, 230)),
    ("Cyan", Color32::from_rgb(70, 200, 200)),
    ("Green", Color32::from_rgb(95, 190, 95)),
    ("Yellow", Color32::from_rgb(230, 200, 70)),
    ("Orange", Color32::from_rgb(235, 140, 50)),
    ("Red", Color32::from_rgb(220, 75, 75)),
    ("Pink", Color32::from_rgb(230, 120, 190)),
    ("Purple", Color32::from_rgb(150, 110, 225)),
];

/// The playhead: a line with a flag-shaped head at `top`.
pub(super) fn paint_playhead(p: &egui::Painter, x: f32, top: f32, bottom: f32) {
    p.vline(x, top..=bottom, Stroke::new(1.5, PLAYHEAD));
    let head = [(-HEAD, 0.0), (HEAD, 0.0), (HEAD, 7.0), (0.0, 13.0), (-HEAD, 7.0)];
    p.add(egui::Shape::convex_polygon(head.map(|(a, b)| pos2(x + a, top + b)).to_vec(), PLAYHEAD, Stroke::NONE));
}

/// A marker, wider than the playhead's head so it can be seen and grabbed beside it.
pub(super) fn paint_marker(p: &egui::Painter, x: f32, top: f32, color: u8) {
    let shape = [(-MARKER, 0.0), (MARKER, 0.0), (MARKER, 5.0), (0.0, 12.0), (-MARKER, 5.0)];
    p.add(egui::Shape::convex_polygon(shape.map(|(a, b)| pos2(x + a, top + b)).to_vec(), palette(color), Stroke::NONE));
}

pub(super) fn palette(i: u8) -> Color32 {
    COLORS[i as usize % COLORS.len()].1
}

/// A row of colour swatches; true if the pick changed.
pub fn color_picker(ui: &mut egui::Ui, v: &mut u8) -> bool {
    let mut changed = false;
    for (i, (name, c)) in COLORS.iter().enumerate() {
        let (r, resp) = ui.allocate_exact_size(vec2(18.0, 18.0), Sense::click());
        round_fill(&ui.painter(), r.shrink(2.0), 4.0, *c);
        if *v as usize == i {
            round_stroke(&ui.painter(), r, 5.0, Stroke::new(1.5, Color32::WHITE), StrokeKind::Inside);
        }
        if resp.on_hover_text(*name).clicked() {
            *v = i as u8;
            changed = true;
        }
    }
    changed
}
pub(super) fn header_w(timeline: f32) -> f32 {
    (timeline * 0.1015).clamp(190.0, 260.0)
}
/// The line between video and audio.
const SPLIT: f32 = 4.0;
/// Room kept free under the last track: dropping media there makes new tracks.
const NEW_TRACK: f32 = 24.0;
const RULER: f32 = 38.0;
/// Pointer distance (px) from a clip edge that grabs a trim (right on a cut, one that rolls it), and that snapping
/// pulls from.
const EDGE: f32 = 8.0;
const ROLL: f32 = 3.5;
const SNAP: f32 = 8.0;
/// Half as wide as a marker, and as the playhead's head.
const MARKER: f32 = 9.0;
const HEAD: f32 = 6.0;

/// A range of a pool item dragged from the source viewer.
pub struct DragRange {
    media: usize,
    src_in: i64,
    src_out: i64,
}

/// A pointer drag in progress on the timeline. Moves and trims re-apply to `before` every frame,
/// so the preview is exact and one undo step covers the whole drag.
pub enum Drag {
    /// `off`: how far beside the playhead (px) its head was taken.
    Scrub { off: f32 },
    /// Shift keeps the time, Alt leaves the clips and moves copies. `half`: picked by itself if the button comes up
    /// without anything having moved.
    Move { grab: i64, from: ClipRef, refs: Vec<ClipRef>, half: Option<ClipRef>, lanes: Lanes, before: Timeline },
    /// `off`: how far from the edge the pointer took it.
    Trim { r: ClipRef, left: bool, off: i64, how: How, before: Timeline },
    /// Trim tool on a clip's body: shift which part of the source it shows. By its name (`slide`): move it between its
    /// neighbours.
    Slip { r: ClipRef, grab: i64, slide: bool, before: Timeline },
    /// Dragging a clip's fade-in (or fade-out) handle.
    Fade { r: ClipRef, out: bool, before: Timeline },
    /// Dragging the volume line over a waveform, or one of its keys, `by` this far (Shift counts a tenth). `base`
    /// is the clip when the drag began.
    Volume { on: OnVolume, base: Clip, by: egui::Vec2, before: Timeline },
    /// Dragging an end of a transition to change its length.
    Cut { cut: CutRef, before: Timeline },
    /// Dragging a marker along the ruler, or its end (`stretch`). `x`: where it was pressed.
    Marker { index: usize, x: f32, stretch: bool, before: Timeline },
    /// Dragging a track header's border: the height and pointer it began with.
    Height { kind: Kind, track: usize, from: f32, y: f32, before: Timeline },
    /// Drag-select from `from` (a timeline time and y); `base` is kept (Ctrl adds to the selection).
    Select { from: (i64, f32), base: Vec<ClipRef> },
}

/// Where the tracks of one kind were when a drag began. Copies can add tracks, which moves the others under the pointer.
pub struct Lanes {
    rows: Vec<(usize, egui::Rangef)>,
    band: egui::Rangef,
    scroll: f32,
}

/// What's under the pointer on a clip's volume line: one key, or the line, which moves the keys on either side
/// of the pointer (none: the whole clip's volume).
#[derive(Clone, PartialEq)]
pub struct OnVolume {
    r: ClipRef,
    keys: Vec<usize>,
    point: bool,
}

/// What dragging a clip's edge does: just that edge, or with the trim tool, ripple or roll.
#[derive(Clone, Copy, PartialEq)]
pub enum How {
    Plain,
    Ripple,
    Roll,
}

struct Row {
    kind: Kind,
    track: usize,
    rect: Rect,
    /// The part of the timeline its kind of track is scrolled in.
    band: Rect,
}

/// The strip along a clip's bottom that holds its name (all of it on a squeezed track).
fn foot(clip_h: f32) -> f32 {
    if clip_h > 34.0 { 20.0 } else { clip_h }
}

/// Where the volume line sits over the waveform of a clip on `row`, and the height it moves in.
pub(super) fn volume_line(row: Rect, db: f32) -> Option<(f32, f32)> {
    let h = row.height() - 2.0;
    let room = h - foot(h) - 1.0;
    (room > 8.0).then(|| (row.top() + 2.0 + room * super::sound::fader_y(db), room))
}

enum Hit {
    Edge(ClipRef, bool),
    Body(ClipRef),
    Empty,
}

/// What's under `x` on one track. Edges win within `grab` px (a quarter of the clip for tiny clips).
fn hit(tl: &Timeline, kind: Kind, track: usize, x: f32, grab: f32, to_x: impl Fn(i64) -> f32) -> Hit {
    let Some(t) = tl.tracks(kind).get(track) else { return Hit::Empty };
    let mut near = Hit::Empty; // just outside a clip; one that's really under `x` wins
    for c in &t.clips {
        let (x0, x1) = (to_x(c.start), to_x(c.end()));
        let r = ClipRef { kind, track, start: c.start };
        let edge = grab.min((x1 - x0) / 4.0);
        if x >= x0 && x < x1 {
            return if x - x0 <= edge {
                Hit::Edge(r, true)
            } else if x1 - x <= edge {
                Hit::Edge(r, false)
            } else {
                Hit::Body(r)
            };
        }
        if (x1..=x1 + grab).contains(&x) {
            near = Hit::Edge(r, false);
        } else if (x0 - grab..x0).contains(&x) {
            near = Hit::Edge(r, true);
        }
    }
    near
}

/// The closest of `points` to `t`, if within `tol`.
fn snap_to(points: &[i64], t: i64, tol: i64) -> Option<i64> {
    points.iter().copied().filter(|p| (p - t).abs() <= tol).min_by_key(|p| (p - t).abs())
}

/// Where clip `r` of `before` is in `after`, in which clips have moved but none came or went.
pub(super) fn moved_to(before: &Timeline, after: &Timeline, r: ClipRef) -> Option<ClipRef> {
    let i = before.tracks(r.kind)[r.track].clips.iter().position(|c| c.start == r.start)?;
    Some(ClipRef { start: after.tracks(r.kind)[r.track].clips.get(i)?.start, ..r })
}

impl App {
    /// The media pool, the effects, or both with the effects underneath.
    pub(super) fn library_ui(&mut self, ui: &mut egui::Ui, pool: bool, pool_ui: impl FnOnce(&mut Self, &mut egui::Ui)) {
        if !pool {
            egui::CentralPanel::default().frame(pane()).show(ui, |ui| self.effects_ui(ui));
            return;
        }
        if self.effects.on {
            let h = ui.available_height();
            egui::Panel::bottom("effects").resizable(true).default_size(h * 0.5).size_range(120.0..=(h - 120.0).max(120.0)).frame(pane()).show(ui, |ui| self.effects_ui(ui));
        }
        egui::CentralPanel::default().frame(bare()).show(ui, |ui| pool_ui(self, ui));
    }

    pub(super) fn edit_page(&mut self, ui: &mut egui::Ui) {
        let (w, h) = (ui.available_width(), ui.available_height());
        egui::Panel::bottom("timeline").resizable(true).default_size(h * 0.437).min_size(190.0).frame(bare()).show(ui, |ui| {
            if self.panels.mixer[0] {
                self.mixer_panel(ui);
            }
            egui::CentralPanel::default().frame(bare()).show(ui, |ui| self.timeline_ui(ui));
        });
        if self.show_inspector || self.panels.metadata {
            egui::Panel::right("inspector").resizable(true).default_size((w * 0.164).max(290.0)).frame(bare()).show(ui, |ui| {
                if self.show_inspector && self.panels.metadata {
                    egui::Panel::bottom("edit-metadata").resizable(true).default_size(ui.available_height() * 0.45).frame(pane()).show(ui, |ui| self.metadata_ui(ui));
                }
                egui::CentralPanel::default().frame(pane()).show(ui, |ui| if self.show_inspector { self.inspector_ui(ui) } else { self.metadata_ui(ui) });
            });
        }
        // One viewer (the source while it's in use, else the timeline) beside a big pool, or both viewers.
        let two = self.panels.two.unwrap_or(!self.vertical());
        let library = self.show_pool || self.effects.on;
        let pool = |app: &mut Self, ui: &mut egui::Ui| {
            app.library_ui(ui, app.show_pool, |app, ui| {
                egui::Panel::left("edit-bins").resizable(true).default_size((w * 0.078).max(130.0)).frame(pane()).show(ui, |ui| app.bins_ui(ui));
                egui::CentralPanel::default().frame(pane()).show(ui, |ui| app.pool_ui(ui, Page::Edit));
            });
        };
        if self.panels.index {
            egui::Panel::left("edit-index").resizable(true).default_size((w * 0.2).max(340.0)).min_size(220.0).frame(pane()).show(ui, |ui| self.index_ui(ui));
        }
        if !two && library {
            egui::Panel::right("edit-viewer").resizable(true).default_size((w * 0.179).max(270.0)).frame(pane()).show(ui, |ui| {
                let source = self.source_focus && self.source.is_some();
                self.viewer_ui(ui, source)
            });
            egui::CentralPanel::default().frame(bare()).show(ui, |ui| pool(self, ui));
            return;
        }
        if library {
            egui::Panel::left("edit-pool").resizable(true).default_size((w * 0.25).max(360.0)).frame(bare()).show(ui, |ui| pool(self, ui));
        }
        if two {
            let half = ui.available_width() / 2.0;
            egui::Panel::left("source-viewer").resizable(true).default_size(half).frame(pane()).show(ui, |ui| self.viewer_ui(ui, true));
        }
        egui::CentralPanel::default().frame(pane()).show(ui, |ui| {
            let source = !two && self.source_focus && self.source.is_some();
            self.viewer_ui(ui, source)
        });
    }

    pub(super) fn inspector_ui(&mut self, ui: &mut egui::Ui) {
        let clip = self.selection.first().and_then(|&r| self.timeline.get(r).map(|c| (r, c.clone())));
        let media = clip.as_ref().map(|(_, c)| c.media).or(self.selected_media.filter(|&i| i < self.media.len()));
        let name = match (&clip, media) {
            (Some((_, c)), _) if !c.name.is_empty() => format!("Timeline - {}", c.name),
            (Some(_), Some(m)) => format!("Timeline - {}", self.media[m].name),
            (None, Some(m)) => format!("Media Pool - {}", self.media[m].name),
            _ => "Inspector".into(),
        };
        title(ui, &name, |_| {});
        if self.cut_inspector(ui) {
            return;
        }
        let Some(media) = media else {
            let r = ui.available_rect_before_wrap();
            empty_state(ui, r, "Nothing to inspect", "Select a clip on the timeline or in the pool");
            return;
        };
        let halves = clip.as_ref().map_or_else(Vec::new, |(r, _)| self.timeline.with_links(*r));
        let has = |k: Kind| halves.iter().any(|c| c.kind == k);
        let on = [has(Kind::Video), has(Kind::Audio), !halves.is_empty(), true];
        let mut tab = self.inspector_tab(&halves);
        let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 46.0), Sense::hover());
        for (i, (icon, label)) in [("clips", "Video"), ("sound", "Audio"), ("fx", "Effects"), ("pool", "File")].into_iter().enumerate() {
            let r = Rect::from_min_size(pos2(row.left() + i as f32 * row.width() / 4.0, row.top()), vec2(row.width() / 4.0, row.height()));
            let resp = ui.interact(r, ui.scope_id().with(("inspector-tab", i)), Sense::click());
            let c = Color32::from_gray(if !on[i] { 72 } else if tab == i { 240 } else if resp.hovered() { 200 } else { 140 });
            super::widgets::paint_icon(ui.painter(), icon, pos2(r.center().x, r.top() + 15.0), 7.0, c);
            ui.painter().text(pos2(r.center().x, r.top() + 33.0), Align2::CENTER_CENTER, label, FontId::proportional(11.0), c);
            if tab == i {
                ui.painter().hline(r.shrink(8.0).x_range(), r.bottom(), Stroke::new(1.5, ACCENT));
            }
            if on[i] && resp.clicked() {
                (tab, self.panels.inspector_tab) = (i, i);
            }
        }
        ui.painter().hline(ui.clip_rect().x_range(), row.bottom() + 1.0, Stroke::new(1.0, LINE));
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            self.selection_note(ui, tab);
            match (&clip, tab) {
                (Some((r, _)), 0..=2) => self.clip_controls(ui, *r, tab),
                _ => self.file_info(ui, media, clip.as_ref()),
            }
        });
    }

    /// Video (transform, crop, opacity: the clip's Inspector node, so it keyframes and renders like any
    /// node), audio (volume, pan) or effects of a clip and the clips linked to it.
    fn clip_controls(&mut self, ui: &mut egui::Ui, r: ClipRef, tab: usize) {
        let refs = self.timeline.with_links(r);
        let half = |k: Kind| refs.iter().copied().find(|c| c.kind == k);
        if tab == 2 {
            if let Some(v) = half(Kind::Video).filter(|v| self.timeline.get(*v).is_some_and(|c| !c.caption)) {
                self.effects_inspector(ui, v);
            }
            if let Some(a) = half(Kind::Audio) {
                self.sound_inspector(ui, a);
            }
            return;
        }
        if let Some(v) = half(Kind::Video).filter(|v| self.timeline.get(*v).is_some_and(|c| c.caption)) {
            return self.caption_ui(ui, v);
        }
        if let Some(v) = half(Kind::Video).filter(|_| tab == 0) {
            {
                let mut base = self.comp_of(v);
                let id = base.inspector(); // only saved once a value changes
                self.inspect_node(ui, v, base, id);
                self.speed_ui(ui, v);
                self.upscale_ui(ui, v);
                self.dynamic_zoom_ui(ui, v);
                ui.separator();
                self.shake_ui(ui, v);
                // There's nothing to track in a title, generator or adjustment clip.
                if self.timeline.get(v).is_some_and(|c| !is_generator(&self.media[c.media].path)) {
                    ui.separator();
                    self.stabilize_ui(ui, v);
                }
            }
        }
        if let Some(a) = half(Kind::Audio).filter(|_| tab == 1)
            && let Some(c) = self.timeline.get(a)
        {
            // With keyframes, the volume shown and changed is the one at the playhead.
            let t = (c.src_in + self.timeline_mon.playhead - c.start).clamp(c.src_in, (c.src_out - 1).max(c.src_in));
            let mut new = c.clone();
            let was = c.volume_at(t);
            let mut vol = was;
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let here = c.volume_keys.find(t).is_some();
                let near = around(c.volume_keys.keys.iter().map(|k| c.start + k.t - c.src_in).filter(|t| (c.start..c.end()).contains(t)), self.timeline_mon.playhead);
                let (key, go) = key_buttons(ui, "the volume (or Alt+click the line on the waveform)", here, !c.volume_keys.is_empty(), near);
                if let Some(t) = go {
                    self.timeline_mon.seek(&self.audio.clone(), t);
                }
                if key.clicked() {
                    if here {
                        new.remove_volume_key(t);
                    } else {
                        new.add_volume_key(t);
                    }
                }
                dial(ui, "Volume (dB)", &mut vol, -60.0..=20.0, false, 0.0);
            });
            ui.horizontal(|ui| {
                ui.add_space(KEYS_W + ui.spacing().item_spacing.x);
                dial(ui, "Pan", &mut new.pan, -1.0..=1.0, false, 0.0);
            });
            if vol != was {
                new.set_volume(t, vol);
            }
            if new != *c {
                self.look_before.get_or_insert_with(|| self.timeline.clone()); // one undo step per drag
                let (pan, new_pan, now) = (c.pan, new.pan, self.timeline_mon.playhead);
                if let Some(c) = self.timeline.get_mut(a) {
                    *c = new;
                }
                for r in self.selected_with(a) {
                    let Some(c) = self.timeline.get_mut(r) else { continue };
                    if vol != was {
                        c.set_volume((c.src_in + now - c.start).clamp(c.src_in, (c.src_out - 1).max(c.src_in)), vol);
                    }
                    if new_pan != pan {
                        c.pan = new_pan;
                    }
                }
            }
            self.clean_ui(ui, a);
            self.eq_ui(ui, a);
            if half(Kind::Video).is_none() {
                self.speed_ui(ui, a);
            }
        }
    }

    /// How a clip's picture mixes with the tracks below. `reset`: back to normal.
    pub(super) fn blend_ui(&mut self, ui: &mut egui::Ui, r: ClipRef, reset: bool) {
        use crate::comp::Blend;
        let Some(old) = self.timeline.get(r).map(|c| c.blend) else { return };
        let mut new = if reset { Blend::Normal } else { old };
        ui.horizontal(|ui| {
            ui.add_space(KEYS_W + ui.spacing().item_spacing.x);
            ui.weak("Composite mode");
            egui::ComboBox::from_id_salt("clip-blend").selected_text(new.label()).height(360.0).show_ui(ui, |ui| {
                for b in Blend::ALL {
                    ui.selectable_value(&mut new, b, b.label());
                }
            });
        });
        if new != old {
            self.look_before.get_or_insert_with(|| self.timeline.clone());
            for r in self.selected_with(r).into_iter().chain([r]) {
                if let Some(c) = self.timeline.get_mut(r) {
                    c.blend = new;
                }
            }
        }
    }

    /// The inspector's tab: the one last picked, unless this clip (its linked `halves`) has nothing on it.
    fn inspector_tab(&self, halves: &[ClipRef]) -> usize {
        let has = |k: Kind| halves.iter().any(|c| c.kind == k);
        let on = [has(Kind::Video), has(Kind::Audio), !halves.is_empty(), true];
        Some(self.panels.inspector_tab).filter(|t| on[*t]).or_else(|| on.iter().position(|o| *o)).unwrap_or(3)
    }

    /// The clip whose Dynamic Zoom boxes are in the timeline viewer, over its whole picture. While it plays, the
    /// movement shows instead.
    pub(super) fn zoom_clip(&self) -> Option<ClipRef> {
        if !self.zoom_edit || self.page != super::Page::Edit || self.cinema || !self.show_inspector || self.timeline_mon.is_playing() {
            return None;
        }
        let first = *self.selection.first().filter(|r| self.timeline.get(**r).is_some())?;
        let halves = self.timeline.with_links(first);
        let r = halves.iter().copied().find(|r| r.kind == Kind::Video).filter(|_| self.inspector_tab(&halves) == 0)?;
        let c = self.timeline.get(r)?;
        (c.zoom.is_some() && !c.disabled && !c.caption && (c.start..c.end()).contains(&self.timeline_mon.playhead)).then_some(r)
    }

    /// Whether a clip's file has a speed: photos, titles and generators don't.
    fn has_speed(&self, r: ClipRef) -> bool {
        self.timeline.get(r).is_some_and(|c| !c.adjust && !self.media[c.media].info.still)
    }

    fn speed_ui(&mut self, ui: &mut egui::Ui, r: ClipRef) {
        let Some(clip) = self.timeline.get(r).cloned().filter(|_| self.has_speed(r)) else { return };
        let (old, ramp) = (clip.rate.speed, !clip.rate.points.is_empty());
        let frozen = old == 0.0;
        let (mut percent, mut back) = (if frozen { 100.0 } else { (old.abs() * 100.0) as f32 }, old < 0.0);
        let reset = super::widgets::section_head(ui, "Speed", "Normal speed, forwards");
        let shown = percent;
        let refs: Vec<ClipRef> = self.selected_with(r).into_iter().chain([r]).collect();
        if frozen {
            ui.weak("Frozen on one frame. Reset plays it again.");
        } else if ramp {
            ui.checkbox(&mut back, "Play backwards");
            self.speed_points_ui(ui, r, &clip, back);
        } else {
            ui.horizontal(|ui| {
                ui.add_space(KEYS_W + ui.spacing().item_spacing.x);
                dial(ui, "Speed (%)", &mut percent, 10.0..=800.0, true, 100.0).on_hover_text("Change Pitch says whether the sound gets higher and lower with it");
            });
            ui.checkbox(&mut back, "Play backwards");
        }
        if let Some(c) = self.timeline.get(r).filter(|c| r.kind == Kind::Video && c.rate.is_slow()) {
            let mut blend = c.rate.blend;
            if ui.checkbox(&mut blend, "Smooth slow motion").on_hover_text("Blend each frame into the next instead of showing it several times").changed() {
                let before = self.timeline.clone();
                for &r in refs.iter().filter(|r| r.kind == Kind::Video) {
                    if let Some(c) = self.timeline.get_mut(r).filter(|c| c.rate.is_slow()) {
                        c.rate.blend = blend;
                    }
                }
                self.commit(before);
            }
        }
        if !frozen && !clip.rate.is_normal() {
            let mut change = !clip.rate.keep_pitch;
            if ui.checkbox(&mut change, "Change Pitch").on_hover_text("Faster sounds higher and slower sounds lower, as on tape. Off: the sound keeps its pitch").changed() {
                let before = self.timeline.clone();
                self.set_pitch(&refs, change);
                self.commit(before);
            }
        }
        if !frozen && ui.button("Add Speed Point").on_hover_text("Change speed along the clip: put a point here and another one further on, then give each its speed").clicked() {
            return self.add_speed_point(&refs);
        }
        ui.checkbox(&mut self.prefs.ripple_speed, "Move the clips after it").on_hover_text("Otherwise a clip that gets longer stops at the next one");
        if !frozen && r.kind == Kind::Video && ui.add(egui::Button::new("Freeze Frame").shortcut_text(self.keymap.label("freeze"))).on_hover_text("Hold the frame at the playhead for the whole clip").clicked() {
            self.freeze_clips(&refs);
        } else if reset {
            self.change_speed(&refs, 1.0);
        } else if !ramp && (percent != shown || back != (old < 0.0)) {
            // From how it was when the drag began, so the clip doesn't lose anything on the way.
            let (turn, set) = (back != (old < 0.0), (percent != shown).then_some(percent as f64 / 100.0));
            let now = self.timeline.clone();
            let base = self.look_before.get_or_insert_with(|| now.clone()).clone();
            // The selected clips have moved since then. Frozen ones and speed ramps stay as they are.
            let refs: Vec<ClipRef> = refs.into_iter().filter_map(|r| moved_to(&now, &base, r)).filter(|&r| base.get(r).is_some_and(|c| c.rate.speed != 0.0 && c.rate.points.is_empty())).collect();
            self.timeline = self.with_speed(base, &refs, |was| {
                let way = if if turn { back } else { was < 0.0 } { -1.0 } else { 1.0 };
                set.unwrap_or(was.abs()) * way
            });
            self.reselect(&now);
        }
    }

    /// AI Upscale, for clips smaller than 4K.
    fn upscale_ui(&mut self, ui: &mut egui::Ui, r: ClipRef) {
        let refs: Vec<ClipRef> = self.selected_with(r).into_iter().chain([r]).collect();
        let Some(clip) = self.timeline.get(r).filter(|c| !c.adjust && !crate::decode::is_made(&self.media[c.media].path)) else { return };
        let (info, mut on) = (&self.media[clip.media].info, clip.upscale);
        let size = crate::enhance::bigger(info.width as usize, info.height as usize);
        if size.is_none() && !on {
            return;
        }
        ui.separator();
        let hint = "Real-ESRGAN by AMD makes the clip bigger and draws the detail it lacks. For small or old footage, and for zooming in. Shows in renders and exported stills; the viewer shows the clip as it is. Renders take much longer.";
        if ui.checkbox(&mut on, "AI Upscale").on_hover_text(hint).changed() {
            let before = self.timeline.clone();
            for r in refs.into_iter().filter(|r| r.kind == Kind::Video) {
                let made = self.timeline.get(r).is_none_or(|c| c.adjust || c.caption || crate::decode::is_made(&self.media[c.media].path));
                if let Some(c) = self.timeline.get_mut(r).filter(|_| !made) {
                    c.upscale = on;
                }
            }
            self.commit(before);
        }
        if on {
            ui.weak(size.map_or_else(|| "It's about 4K already: nothing changes.".into(), |(w, h)| format!("Rendered from {w} × {h}. The viewer stays as it is.")));
            if !crate::smart::UPSCALE.installed() {
                self.upscaler_ui(ui);
            }
        }
    }

    /// The clip's speed points, one row each.
    fn speed_points_ui(&mut self, ui: &mut egui::Ui, r: ClipRef, c: &crate::timeline::Clip, back: bool) {
        let (fps, mut ease, mut set, mut gone) = (self.fps(), c.rate.ease, None, None);
        for (i, &(at, speed)) in c.rate.points.iter().enumerate() {
            ui.push_id(("speed-point", i), |ui| {
                let t = c.start + at - c.src_in;
                ui.horizontal(|ui| {
                    if ui.add(egui::Button::new(fps.timecode(t.max(0))).small()).on_hover_text("Go to this point").clicked() {
                        self.timeline_mon.seek(&self.audio.clone(), t.clamp(c.start, c.end() - 1));
                    }
                    if ui.small_button("✕").on_hover_text("Remove this point").clicked() {
                        gone = Some(i);
                    }
                    if !(c.start..=c.end()).contains(&t) {
                        ui.weak("outside the clip");
                    }
                });
                let mut percent = (speed * 100.0) as f32;
                ui.horizontal(|ui| {
                    ui.add_space(KEYS_W + ui.spacing().item_spacing.x);
                    dial(ui, "Speed (%)", &mut percent, 10.0..=800.0, true, 100.0).on_hover_text("Change Pitch says whether the sound gets higher and lower with it");
                });
                if percent != (speed * 100.0) as f32 {
                    set = Some((i, percent as f64 / 100.0));
                }
            });
        }
        ui.checkbox(&mut ease, "Change speed gently").on_hover_text("Ease from one point to the next instead of speeding up evenly");
        if let Some(i) = gone.filter(|_| c.rate.points.len() == 1) {
            return self.change_speed(&[r], c.rate.points[i].1 * c.rate.speed.signum());
        }
        if set.is_none() && gone.is_none() && ease == c.rate.ease && back == (c.rate.speed < 0.0) {
            return;
        }
        // From how it was when the drag began: frames are rounded only once.
        let now = self.timeline.clone();
        let base = self.look_before.get_or_insert_with(|| now.clone()).clone();
        let Some(r) = moved_to(&now, &base, r) else { return };
        let Some(mut points) = base.get(r).map(|c| if c.rate.points.is_empty() { Vec::new() } else { c.rate.file_points() }) else { return };
        if let Some((i, speed)) = set
            && let Some(p) = points.get_mut(i)
        {
            p.1 = speed;
        }
        if let Some(i) = gone.filter(|i| *i < points.len()) {
            points.remove(i);
        }
        if !points.is_empty() {
            let mut tl = base;
            tl.retime_all(&[r], self.prefs.ripple_speed, |tl, r, ripple| self.with_points(tl, r, ripple, back, &points, ease));
            self.timeline = tl;
            self.reselect(&now);
        }
    }

    /// `tl` with clip `r` (and its links) going through `points`: moments of its file and the speed there.
    fn with_points(&self, tl: &mut Timeline, r: ClipRef, ripple: bool, back: bool, points: &[(i64, f64)], ease: bool) {
        let (fps, Some(lead)) = (self.fps(), tl.get(r).cloned()) else { return };
        tl.retime(r, |k, media| lead.ramp_for(k, media, back, points, ease), ripple, |m| self.media[m].info.duration, |t| fps.snap(t + fps.time_of(1) / 2));
    }

    /// Do `f` to each clip that has a speed and moves, as one undo step.
    fn retime_clips(&mut self, refs: &[ClipRef], f: impl Fn(&Self, &mut Timeline, ClipRef, bool)) {
        let before = self.timeline.clone();
        let refs: Vec<ClipRef> = refs.iter().copied().filter(|&r| self.has_speed(r) && self.media[before.get(r).unwrap().media].info.duration > 0 && before.get(r).unwrap().rate.speed != 0.0).collect();
        let mut tl = before.clone();
        tl.retime_all(&refs, self.prefs.ripple_speed, |tl, r, ripple| f(self, tl, r, ripple));
        self.timeline = tl;
        self.reselect(&before);
        self.commit(before);
    }

    /// Put a speed point at the playhead, or in the middle of a clip that isn't under it. The clip stays as long as it is.
    pub fn add_speed_point(&mut self, refs: &[ClipRef]) {
        let now = self.fps().snap(self.timeline_mon.playhead);
        self.retime_clips(refs, |app, tl, r, ripple| {
            let c = tl.get(r).unwrap();
            let t = c.src_in + if (c.start..c.end()).contains(&now) { now - c.start } else { c.len() / 2 };
            let (at, speed, back, ease) = (c.rate.edge(t), c.rate.at(t), c.rate.speed < 0.0, c.rate.ease || c.rate.points.is_empty());
            let mut points = c.rate.file_points();
            let frame = Fps::of(&app.media[c.media].info).time_of(1);
            if points.iter().any(|p| (p.0 - at).abs() < frame) {
                return;
            }
            // One gentle change of speed becomes two: with the speed of the moment they'd take longer or shorter together.
            let before = points.iter().filter(|p| p.0 < at).max_by_key(|p| p.0);
            let after = points.iter().filter(|p| p.0 > at).min_by_key(|p| p.0);
            let speed = match (before, after) {
                (Some(&(ta, a)), Some(&(tb, b))) if ease => {
                    let (da, db) = ((at - ta) as f64, (tb - at) as f64);
                    let long = |v: f64| da / (a + v) + db / (v + b) > (da + db) / (a + b);
                    let (mut lo, mut hi) = (a.min(b), a.max(b));
                    for _ in 0..50 {
                        let v = (lo + hi) / 2.0;
                        if long(v) { lo = v } else { hi = v }
                    }
                    hi
                }
                _ => speed,
            };
            points.push((at, speed));
            app.with_points(tl, r, ripple, back, &points, ease);
        });
    }

    /// Give clips one of the ready-made ramps: speeds at even steps from their start to their end.
    pub fn speed_ramp(&mut self, refs: &[ClipRef], speeds: &[f64]) {
        self.retime_clips(refs, |app, tl, r, ripple| {
            let c = tl.get(r).unwrap();
            let (back, (a, b)) = (c.rate.speed < 0.0, (c.rate.edge(c.src_in), c.rate.edge(c.src_out)));
            let points: Vec<_> = speeds.iter().enumerate().map(|(i, v)| (a + (b - a) * i as i64 / (speeds.len() - 1) as i64, *v)).collect();
            app.with_points(tl, r, ripple, back, &points, true);
        });
    }

    /// Dynamic Zoom: a slow move over the whole clip.
    fn dynamic_zoom_ui(&mut self, ui: &mut egui::Ui, r: ClipRef) {
        use crate::timeline::Zoom;
        let Some(old) = self.timeline.get(r).map(|c| c.zoom) else { return };
        let mut new = old;
        if super::widgets::section_head(ui, "Dynamic Zoom", "No movement") {
            new = None;
        }
        let mut on = new.is_some();
        if ui.checkbox(&mut on, "Move slowly over the picture").on_hover_text("From one part of it to another, over the whole clip however long it gets. Made for photos").changed() {
            new = on.then(Zoom::default);
            self.zoom_edit = on;
        }
        if on {
            ui.checkbox(&mut self.zoom_edit, "Boxes in the viewer").on_hover_text("Shows the whole picture with what's seen at the start (green) and the end (red). Drag inside a box to move it, a corner to size it. Play to see the movement");
        }
        if let Some(z) = &mut new {
            for (name, (mid, size)) in [("Start", &mut z.from), ("End", &mut z.to)] {
                ui.push_id(name, |ui| {
                    dial(ui, &format!("{name} Zoom"), size, 1.0..=4.0, false, 1.0);
                    // At 1 the whole picture shows: there's nowhere to move to.
                    ui.add_enabled_ui(*size > 1.0, |ui| {
                        dial(ui, &format!("{name} X"), &mut mid[0], 0.0..=1.0, false, 0.5).on_hover_text("What's in the middle, from left to right");
                        dial(ui, &format!("{name} Y"), &mut mid[1], 0.0..=1.0, false, 0.5).on_hover_text("What's in the middle, from top to bottom");
                    });
                });
            }
            ui.horizontal(|ui| {
                ui.checkbox(&mut z.ease, "Start and stop gently");
                if ui.button("Swap").on_hover_text("Go the other way").clicked() {
                    std::mem::swap(&mut z.from, &mut z.to);
                }
            });
        }
        if new != old {
            self.look_before.get_or_insert_with(|| self.timeline.clone());
            for r in self.selected_with(r).into_iter().chain([r]) {
                if let Some(c) = self.timeline.get_mut(r) {
                    c.zoom = new;
                }
            }
        }
    }

    fn speed_one(&self, tl: &mut Timeline, r: ClipRef, ripple: bool, speed: f64) {
        let fps = self.fps();
        tl.set_speed(r, speed, ripple, |m| self.media[m].info.duration, |t| fps.snap(t + fps.time_of(1) / 2));
    }

    /// `tl` with clips at another speed (`speed`: from the one they have).
    pub(super) fn with_speed(&self, mut tl: Timeline, refs: &[ClipRef], speed: impl Fn(f64) -> f64) -> Timeline {
        let refs: Vec<ClipRef> = refs.iter().copied().filter(|&r| tl.get(r).is_some_and(|c| !c.adjust && !self.media[c.media].info.still)).collect();
        tl.retime_all(&refs, self.prefs.ripple_speed, |tl, r, ripple| {
            let speed = speed(tl.get(r).map_or(1.0, |c| c.rate.speed));
            self.speed_one(tl, r, ripple, speed);
        });
        tl
    }

    /// Play clips at `speed` times normal (negative: backwards), as one undo step.
    pub fn change_speed(&mut self, refs: &[ClipRef], speed: f64) {
        let before = self.timeline.clone();
        self.timeline = self.with_speed(before.clone(), refs, |_| speed);
        self.reselect(&before);
        self.commit(before);
    }

    /// Whether the speed of clips and what they're linked to changes their pitch. Not an undo step by itself.
    fn set_pitch(&mut self, refs: &[ClipRef], change: bool) {
        for r in refs.iter().flat_map(|&r| self.timeline.with_links(r)).collect::<Vec<_>>() {
            if let Some(c) = self.timeline.get_mut(r).filter(|c| !c.rate.is_normal()) {
                c.rate.keep_pitch = !change;
            }
        }
    }

    /// Clips have moved but none came or went: what was selected is still at the same place in its track.
    pub(super) fn reselect(&mut self, before: &Timeline) {
        self.selection = self.selection.iter().filter_map(|&r| moved_to(before, &self.timeline, r)).collect();
    }

    /// Give the selected clips the copied clip's speed, or its speed points (at the same place in the clip).
    pub(super) fn paste_speed(&mut self) {
        let Some(from) = self.clip_board.iter().map(|c| &c.2).find(|c| !c.adjust && !c.caption && c.rate.speed != 0.0 && !self.media[c.media].info.still).cloned() else { return };
        let refs = self.selection.clone();
        if from.rate.points.is_empty() {
            return self.one_step(|app| {
                app.change_speed(&refs, from.rate.speed);
                app.paste_pitch(&from);
            });
        }
        self.one_step(|app| {
            app.retime_clips(&refs, |app, tl, r, ripple| {
                // Backwards a clip starts at the end of its stretch of the file.
                let back = from.rate.speed < 0.0;
                let begin = |c: &Clip| if back { c.file_range().1 } else { c.file_range().0 };
                let d = begin(tl.get(r).unwrap()) - begin(&from);
                let points: Vec<_> = from.rate.file_points().into_iter().map(|(t, v)| (t + d, v)).collect();
                app.with_points(tl, r, ripple, from.rate.speed < 0.0, &points, from.rate.ease);
            });
            app.paste_pitch(&from);
        });
    }

    /// The selected clips, which have `from`'s speed by now, get its choice of pitch too.
    fn paste_pitch(&mut self, from: &Clip) {
        let before = self.timeline.clone();
        self.set_pitch(&self.selection.clone(), !from.rate.keep_pitch);
        self.commit(before);
    }

    /// What Paste Attributes takes along.
    pub(super) fn attributes_ui(&mut self, ui: &mut egui::Ui) {
        let from = |k: Kind| self.clip_board.iter().find(|c| c.0 == k && !c.2.caption).map(|c| &c.2);
        let to = |k: Kind| self.selection.iter().flat_map(|&r| self.timeline.with_links(r)).any(|r| r.kind == k);
        let (video, audio) = (from(Kind::Video).is_some() && to(Kind::Video), from(Kind::Audio).is_some() && to(Kind::Audio));
        let timed = self.clip_board.iter().any(|c| !c.2.adjust && !c.2.caption && c.2.rate.speed != 0.0 && !self.media[c.2.media].info.still);
        let name = self.clip_board.first().map_or("", |c| if c.2.name.is_empty() { &self.media[c.2.media].name } else { &c.2.name });
        ui.weak(format!("From “{name}” to the selected clips"));
        ui.add_space(6.0);
        let p = &mut self.prefs.paste;
        ui.columns(2, |cols| {
            let picture = [(&mut p.effects, "Effects and composition"), (&mut p.inspector, "Position, crop, opacity"), (&mut p.grade, "Colour grade"), (&mut p.blend, "Composite mode"), (&mut p.zoom, "Dynamic Zoom")];
            let sound = [(&mut p.volume, "Volume and keyframes"), (&mut p.pan, "Pan"), (&mut p.eq, "Equalizer"), (&mut p.clean, "Noise removal"), (&mut p.sound_fx, "Sound effects")];
            for (ui, (title, on, list)) in cols.iter_mut().zip([("Picture", video, picture), ("Sound", audio, sound)]) {
                ui.strong(title);
                ui.add_enabled_ui(on, |ui| {
                    for (v, name) in list {
                        ui.checkbox(v, name);
                    }
                });
            }
        });
        ui.separator();
        ui.checkbox(&mut p.fades, "Fades");
        ui.add_enabled(timed, egui::Checkbox::new(&mut p.speed, "Speed")).on_hover_text("Clips get longer or shorter; those after them move along if that's on in the inspector's Speed");
    }

    /// Hold the frame at the playhead (or a clip's first one, if the playhead is elsewhere).
    pub fn freeze_clips(&mut self, refs: &[ClipRef]) {
        let (before, now) = (self.timeline.clone(), self.fps().snap(self.timeline_mon.playhead));
        for &r in refs {
            if r.kind != Kind::Video || !self.has_speed(r) {
                continue;
            }
            let end = before.get(r).map_or(r.start, |c| c.end());
            self.timeline.freeze(r, if (r.start..end).contains(&now) { now } else { r.start });
        }
        self.commit(before);
    }

    fn file_info(&self, ui: &mut egui::Ui, media: usize, clip: Option<&(ClipRef, crate::timeline::Clip)>) {
        let fps = self.fps();
        let m = &self.media[media];
        let made = is_generator(&m.path);
        egui::Grid::new("inspector").num_columns(2).striped(true).spacing([12.0, 6.0]).show(ui, |ui| {
            let mut row = |k: &str, v: String| {
                ui.weak(k);
                ui.label(v);
                ui.end_row();
            };
            row("Name", clip.map(|c| &c.1.name).filter(|n| !n.is_empty()).unwrap_or(&m.name).clone());
            if !made {
                row("Resolution", format!("{} × {}", m.info.width, m.info.height));
                row("Frame rate", Fps::of(&m.info).label());
                row("Media length", fps.timecode(m.info.duration));
                row("Audio", if m.info.has_audio { "Yes" } else { "No" }.into());
            }
            if let Some((r, c)) = clip {
                let kind = if r.kind == Kind::Video { "V" } else { "A" };
                row("Track", format!("{kind}{}", r.track + 1));
                row("Start", fps.timecode(c.start));
                row("End", fps.timecode(c.end()));
                row("Source in", fps.timecode(c.file_marks().0.unwrap_or(0)));
                row("Source out", fps.timecode(c.file_marks().1.unwrap_or(0)));
                row("Clip length", fps.timecode(c.len()));
                row("Linked", if c.link != 0 { "Yes" } else { "No" }.into());
            }
        });
        if crate::decode::is_made(&m.path) {
            return;
        }
        ui.add_space(8.0);
        ui.add(egui::Label::new(RichText::new(m.path.display().to_string()).weak().small()).wrap());
    }

    fn selection_note(&self, ui: &mut egui::Ui, tab: usize) {
        let (kind, what) = if tab == 0 { (Kind::Video, "changes go to all but shake, stabilization and the speed points' values") } else { (Kind::Audio, "volume, pan and speed go to all") };
        let first = self.selection.first().map_or_else(Vec::new, |&r| self.timeline.with_links(r)).into_iter().find(|r| r.kind == kind);
        let others = first.filter(|&r| tab < 2 && self.timeline.get(r).is_some_and(|c| !c.caption)).map_or(0, |r| self.selected_with(r).len());
        if others > 0 {
            ui.weak(format!("{} clips selected: {what}", others + 1));
            ui.add_space(4.0);
        } else if self.selection.len() > 1 {
            ui.weak(format!("{} clips selected: these settings are the first one's", self.selection.len()));
            ui.add_space(4.0);
        }
    }

    /// One of the two viewers. A press anywhere in it gives it the keyboard.
    fn viewer_ui(&mut self, ui: &mut egui::Ui, source: bool) {
        if ui.ui_contains_pointer() && ui.input(|i| i.pointer.primary_pressed()) {
            self.source_focus = source;
        }
        let two = self.panels.two.unwrap_or(!self.vertical());
        let name = match (&self.source, source) {
            (Some(p), true) => p.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned()),
            (None, true) => "Source".into(),
            (_, false) => self.timelines[self.current_tl].name.clone(),
        };
        self.viewer_strip(ui, source, &name, |_, _| {});
        // The length on the left; what the viewer shows on the right.
        let dur = if source { self.source_info().map_or(0, |i| i.duration) } else { self.timeline.duration() };
        let fps = if source { self.source_fps() } else { self.fps() };
        strip(ui, |ui| {
            ui.label(RichText::new(fps.timecode(dur)).size(12.0)).on_hover_text("Length");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if source && !two && tool_button(ui, "timeline", false, "Back to the timeline").clicked() {
                    self.source_focus = false;
                }
                if !source && tool_button(ui, if two { "dual" } else { "single" }, false, "One viewer, or source and timeline side by side").clicked() {
                    self.panels.two = Some(!two);
                }
                if !source {
                    let tip = format!("Move, size and turn the selected clip in the viewer ({}). Drag inside it to move it, a corner to size it, the knob to turn it; Shift keeps straight", self.keymap.label("transform_box"));
                    if mode_button(ui, "Transform", self.panels.transform, &tip).clicked() {
                        self.panels.transform = !self.panels.transform;
                    }
                }
                let mon = if source { &self.source_mon } else { &self.timeline_mon };
                if mon.on_gpu {
                    ui.weak("GPU").on_hover_text("The graphics card decodes this clip");
                }
            });
        });
        let focused = two && self.source_focus == source;
        let mon = if source { &mut self.source_mon } else { &mut self.timeline_mon };
        let (rect, resp) = ui.allocate_exact_size((ui.available_size() - vec2(0.0, 52.0)).max(vec2(10.0, 10.0)), Sense::click_and_drag());
        let moving = mon.navigate(ui, &resp);
        let empty = if source { "Double-click a clip in the media pool" } else { "Add media to the timeline to view it" };
        mon.paint(ui, rect, empty);
        if focused {
            ui.painter().rect_stroke(rect, 0.0, Stroke::new(1.0, Color32::from_gray(80)), StrokeKind::Inside);
        }
        resp.context_menu(|ui| {
            if ui.button("Export Frame as Still…").on_hover_text("Save this picture as a PNG, JPEG or TIFF").clicked() {
                self.source_focus = source;
                self.export_still(ui.ctx());
            }
        });
        if let Some(r) = self.zoom_clip().filter(|_| !source) {
            self.zoom_overlay(ui, &resp, rect, r);
        } else if !source && self.panels.transform {
            self.clip_box(ui, &resp, rect);
        }
        // Drag the marked range of the source clip onto the timeline.
        if source && !moving && let Some(media) = self.source.as_ref().and_then(|p| self.media.iter().position(|m| &m.path == p)) {
            let (dur, len) = (self.media[media].info.duration, self.media[media].info.clip_len());
            let (a, b) = (self.source_marks.0.unwrap_or(0), self.source_marks.1.unwrap_or(len).min(dur));
            resp.on_hover_text(format!("Drag onto the timeline (Alt: only the sound, Shift: only the picture, Ctrl+Shift: insert), or press {} to insert, {} to overwrite", self.keymap.label("insert"), self.keymap.label("overwrite"))).dnd_set_drag_payload(DragRange { media, src_in: a, src_out: b.max(a) }); // a photo's In may lie past its usual length
        }
        self.transport_ui(ui, source);
    }

    /// Editing tools in the middle, zoom after them, the viewers' volume at the right.
    fn timeline_toolbar(&mut self, ui: &mut egui::Ui) {
        let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 38.0), Sense::hover());
        ui.painter().rect_filled(row, 0.0, STRIP);
        ui.painter().hline(row.x_range(), row.bottom(), Stroke::new(1.0, LINE));
        let part = |ui: &mut egui::Ui, r: Rect, l: Layout| ui.new_child(egui::UiBuilder::new().max_rect(r).layout(l));
        let row = row.shrink2(vec2(10.0, 0.0));
        let mut right = part(ui, row, Layout::right_to_left(Align::Center));
        if self.page == Page::Deliver {
            right.add_space((row.width() / 2.0 - 180.0).min(row.width() - 520.0).max(0.0));
            self.zoom_ui(&mut right);
            split_line(&mut right);
            let marks = matches!((self.timeline.mark_in, self.timeline.mark_out), (Some(_), Some(_)));
            let now = if self.render_range && marks { "In/Out Range" } else { "Entire Timeline" };
            egui::ComboBox::from_id_salt("render-range").selected_text(now).show_ui(&mut right, |ui| {
                ui.selectable_value(&mut self.render_range, false, "Entire Timeline");
                ui.add_enabled_ui(marks, |ui| ui.selectable_value(&mut self.render_range, true, "In/Out Range")).response.on_disabled_hover_text(format!("Set In and Out on the timeline first ({} and {})", self.keymap.label("mark_in"), self.keymap.label("mark_out")));
            });
            right.weak("Render");
            return;
        }
        let keys = |app: &Self, id: &str| app.keymap.label(id);
        let mut left = part(ui, row, Layout::left_to_right(Align::Center));
        let auto = self.prefs.cache.mode != crate::cache::Mode::Off;
        let view = tool_button(&mut left, "timeline", false, "What the timeline shows: track heights, pictures, waveforms");
        egui::Popup::menu(&view).id(view.id.with("view")).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
            ui.set_width(370.0);
            super::settings::timeline_view(ui, &mut self.prefs);
        });
        if tool_button(&mut left, "keys", auto, "Render cache on or off (its settings: Settings ▸ Playback)").clicked() {
            self.prefs.cache.mode = if auto { crate::cache::Mode::Off } else { crate::cache::Mode::Smart };
        }
        right.scope(|ui| {
            // Right to left: laid out as one piece so mute stays left of its slider.
            ui.allocate_ui_with_layout(vec2(178.0, row.height()), Layout::left_to_right(Align::Center), |ui| self.volume_ui(ui));
        });

        // Centred: the group's own width is known once it has been drawn.
        let id = ui.scope_id().with("tools-width");
        let w = ui.data(|d| d.get_temp::<f32>(id)).unwrap_or(620.0);
        let x = (row.center().x - w / 2.0).min(row.right() - 186.0 - w).max(row.left() + 70.0);
        let mut mid = part(ui, Rect::from_min_max(pos2(x, row.top()), pos2(row.right() - 186.0, row.bottom())), Layout::left_to_right(Align::Center));
        let m = &mut mid;
        for (tool, icon, tip) in [
            (Tool::Select, "↖", format!("Selection mode ({}): move and trim clips", keys(self, "select_tool"))),
            (Tool::Trim, "trim", format!("Trim edit mode ({}): drag beside a cut to ripple, on the cut to roll, a clip's picture to slip, its name to slide", keys(self, "trim_tool"))),
            (Tool::Blade, "✂", format!("Blade edit mode ({}): click a clip to cut it", keys(self, "blade_tool"))),
        ] {
            if mode_button(m, icon, self.tool == tool, &tip).clicked() {
                self.tool = tool;
            }
        }
        split_line(m);
        let source = self.source.is_some();
        for (icon, id, how, tip) in [
            ("insert", "insert", SourceEdit::Insert, "Insert the source clip at the playhead, pushing clips along"),
            ("overwrite", "overwrite", SourceEdit::Overwrite, "Overwrite the timeline with the source clip"),
            ("replace", "replace", SourceEdit::Replace, "Replace what's at the playhead, with the frames under both playheads lined up"),
            ("on_top", "on_top", SourceEdit::OnTop, "Place the source clip on a track above everything there"),
            ("append", "append", SourceEdit::Append, "Add the source clip at the end of the timeline"),
        ] {
            let tip = format!("{tip} ({})", keys(self, id));
            if m.add_enabled_ui(source, |ui| tool_button(ui, icon, false, &tip)).inner.clicked() {
                self.source_edit(how);
            }
        }
        split_line(m);
        if tool_button(m, "🧲", self.prefs.snapping, &format!("Snapping ({})", keys(self, "snapping"))).clicked() {
            self.prefs.snapping = !self.prefs.snapping;
        }
        if tool_button(m, "link", self.prefs.linked, "Linked selection: clicking a clip also picks its other half (Alt+click does the opposite; Alt+drag copies)").clicked() {
            self.prefs.linked = !self.prefs.linked;
        }
        split_line(m);
        let (r, resp) = m.allocate_exact_size(vec2(26.0, 22.0), Sense::click());
        super::widgets::paint_icon(m.painter(), "marker", r.center(), 6.0, palette(0));
        if resp.on_hover_text(format!("Add a marker at the playhead, or edit the one there ({})", keys(self, "marker"))).clicked() {
            self.add_marker(false);
        }
        split_line(m);
        self.zoom_ui(m);
        let used = mid.min_rect().width();
        if (used - w).abs() > 0.5 {
            ui.data_mut(|d| d.insert_temp(id, used));
            ui.ctx().request_repaint();
        }
    }

    /// Fit, minus, slider, plus (they mirror in a right-to-left row).
    fn zoom_ui(&mut self, ui: &mut egui::Ui) {
        let step = |ui: &mut egui::Ui, icon: &str, k: f64, app: &mut Self| {
            let tip = if k > 1.0 { format!("Zoom in ({}, Alt+wheel)", app.keymap.label("zoom_in")) } else { format!("Zoom out ({}, Alt+wheel)", app.keymap.label("zoom_out")) };
            if tool_button(ui, icon, false, &tip).clicked() {
                app.zoom_timeline(k);
            }
        };
        ui.allocate_ui_with_layout(vec2(300.0, 24.0), Layout::left_to_right(Align::Center), |ui| {
            if tool_button(ui, "fit", false, &format!("Zoom to fit the whole timeline, and back ({})", self.keymap.label("zoom_fit"))).clicked() {
                self.zoom_to_fit();
            }
            step(ui, "-", 1.0 / 1.4, self);
            let mut z = (self.pps as f32).ln();
            let was = z;
            if super::widgets::thin_slider(ui, 200.0, &mut z, 2f32.ln()..=600f32.ln(), 40f32.ln(), Color32::from_gray(190)).changed() {
                self.tl_glide = None;
                self.zoom_timeline((z - was).exp() as f64);
                (self.pps, self.scroll) = self.tl_glide.take().unwrap_or((self.pps, self.scroll)); // at once, under the hand
            }
            step(ui, "+", 1.4, self);
        });
    }

    pub(super) fn timeline_ui(&mut self, ui: &mut egui::Ui) {
        let audio = self.audio.clone();
        let fps = self.fps();
        ui.spacing_mut().item_spacing.y = 0.0;
        self.timeline_toolbar(ui);
        let sound = self.page == Page::Sound; // only the audio tracks there

        let (rect, resp) = ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
        let x0 = rect.left() + header_w(rect.width());
        let hover = resp.hover_pos();
        // Files dragged in from Windows bring their own pointer position.
        let files_over = self.file_drag.filter(|_| matches!(self.page, Page::Edit | Page::Sound));
        let pointer = files_over.or(ui.input(|i| i.pointer.interact_pos().or(i.pointer.hover_pos())));

        // Where the tracks go: video stacks up from a line near the middle, audio down from it. When they don't all fit,
        // each kind scrolls in its own band, and the line between them can be dragged.
        let ruler = Rect::from_min_max(rect.min, pos2(rect.right(), rect.top() + RULER));
        let (nv, na) = (if sound { 0 } else { self.timeline.video.len() }, self.timeline.audio.len());
        let sized = |h: f32| h.clamp(*super::settings::TRACK_RANGE.start(), *super::settings::TRACK_RANGE.end());
        let height = |app: &Self, kind: Kind, track: usize, size: [f32; 2]| sized(size[(kind == Kind::Audio) as usize] * app.timeline.tracks(kind)[track].height.unwrap_or(1.0));
        let total = |size| ((0..nv).map(|i| height(self, Kind::Video, i, size)).sum::<f32>(), (0..na).map(|i| height(self, Kind::Audio, i, size)).sum::<f32>());
        let split_h = if sound { 0.0 } else { SPLIT };
        let both = rect.height() - RULER - split_h;
        // Until someone sizes them, tracks give up some height before they scroll.
        let size = self.prefs.track_h.unwrap_or_else(|| {
            let (hv, ha) = total(super::settings::TRACK_H);
            super::settings::TRACK_H.map(|h| h * ((both - NEW_TRACK) / (hv + ha)).clamp(0.6, 1.0))
        });
        let (hv, ha) = total(size);
        let spare = both - NEW_TRACK - hv - ha + 0.01;
        let line = ruler.bottom()
            + match self.tl_split {
                _ if sound => 0.0,
                _ if spare >= 0.0 => hv + (rect.height() * 0.5 - RULER - hv).clamp(0.0, spare),
                Some(share) => (both * share).clamp(40.0, (both - 40.0).max(40.0)),
                None => (hv + NEW_TRACK).min((both / 2.0).max(both - ha - NEW_TRACK)),
            };
        let bands = [Rect::from_min_max(pos2(rect.left(), ruler.bottom()), pos2(rect.right(), line)), Rect::from_min_max(pos2(rect.left(), line + split_h), rect.max)];
        let hidden = [(hv, bands[0]), (ha, bands[1])].map(|(h, band)| if spare >= 0.0 || h == 0.0 { 0.0 } else { (h + NEW_TRACK - band.height()).max(0.0) });

        self.glide_timeline(ui.ctx());
        // Alt+wheel (or Ctrl+wheel) zooms around the pointer, Shift+wheel sizes the tracks. The wheel alone goes up and down
        // where there's more to see that way, else sideways.
        let panning = resp.dragged_by(egui::PointerButton::Middle);
        let mut down = if panning { resp.drag_delta().y } else { 0.0 };
        let over = hover.or(pointer.filter(|_| ui.rect_contains_pointer(rect)));
        let audio_half = over.is_some_and(|p| p.y >= bands[1].top()) as usize;
        if let Some(p) = over {
            let (zoom, wheel) = ui.input(|i| {
                let alt = i.modifiers.alt.then(|| (i.smooth_scroll_delta.y as f64 / 200.0).exp());
                (alt.unwrap_or(i.zoom_delta() as f64), i.smooth_scroll_delta)
            });
            if zoom != 1.0 || wheel != vec2(0.0, 0.0) || ui.input(|i| i.pointer.any_pressed()) {
                self.tl_glide = None; // the hand on the timeline wins
            }
            let on_tracks = p.y > ruler.bottom();
            if zoom != 1.0 {
                let x = (p.x - x0).max(0.0) as f64;
                let at = x / self.pps + self.scroll;
                self.pps = (self.pps * zoom).clamp(2.0, 600.0);
                self.scroll = at - x / self.pps;
            } else if on_tracks && ui.input(|i| i.modifiers.shift) {
                if wheel != vec2(0.0, 0.0) {
                    let mut size = size;
                    size[audio_half] = sized(size[audio_half] * ((wheel.x + wheel.y) / 300.0).exp());
                    self.prefs.track_h = Some(size);
                }
            } else if on_tracks && hidden[audio_half] > 0.0 {
                self.scroll -= wheel.x as f64 / self.pps;
                down += wheel.y;
            } else {
                self.scroll -= (wheel.x + wheel.y) as f64 / self.pps;
            }
        }
        self.tl_vscroll[audio_half] += if audio_half == 0 { down } else { -down };
        for (s, most) in self.tl_vscroll.iter_mut().zip(hidden) {
            *s = s.clamp(0.0, most);
        }
        // Dragging with the middle button pans too, anywhere on the timeline.
        if panning {
            self.scroll -= resp.drag_delta().x as f64 / self.pps;
            ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
        }
        self.scroll = self.scroll.max(0.0);
        let (pps, scroll) = (self.pps, self.scroll);
        let to_x = move |t: i64| x0 + ((t as f64 / SEC as f64 - scroll) * pps) as f32;
        let to_t = move |x: f32| (((x - x0) as f64 / pps + scroll) * SEC as f64).max(0.0) as i64;
        let tol = (SNAP as f64 / pps * SEC as f64) as i64;

        // Rows: video tracks top-down from the highest, then audio.
        let mut rows = Vec::new();
        let tracks_top = bands[0].bottom() + self.tl_vscroll[0] - hv;
        let mut y = tracks_top;
        for (kind, track) in (0..nv).rev().map(|i| (Kind::Video, i)).chain((0..na).map(|i| (Kind::Audio, i))) {
            if (kind, track) == (Kind::Audio, 0) {
                y = bands[1].top() - self.tl_vscroll[1];
            }
            let h = height(self, kind, track, size);
            rows.push(Row { kind, track, rect: Rect::from_min_size(pos2(rect.left(), y), vec2(rect.width(), h)), band: bands[(kind == Kind::Audio) as usize] });
            y += h;
        }
        let tracks_end = y;
        let row_at = |y: f32| rows.iter().find(|r| r.rect.y_range().contains(y) && r.band.y_range().contains(y));
        let locked = |tl: &Timeline, r: &Row| tl.tracks(r.kind).get(r.track).is_none_or(|t| t.locked);

        // Right on a cut an edge rolls; a little beside it only that clip changes, or with the trim tool, which grabs from
        // further away, it ripples.
        let trimming = self.tool == Tool::Trim;
        let grab = if trimming { 12.0 } else { EDGE };
        let trim_how = move |tl: &Timeline, r: ClipRef, left: bool, x: f32| {
            let Some(cut) = tl.get(r).map(|c| if left { c.start } else { c.end() }) else { return How::Plain };
            let touching = tl.tracks(r.kind)[r.track].clips.windows(2).any(|w| w[0].end() == cut && w[1].start == cut);
            match touching && (x - to_x(cut)).abs() <= ROLL {
                true => How::Roll,
                false if trimming => How::Ripple,
                false => How::Plain,
            }
        };
        // The strip with a clip's name: the trim tool slides it there.
        let on_name = |row: &Row, y: f32| y > row.rect.bottom() - foot(row.rect.height() - 2.0).min(row.rect.height() / 2.0);
        // Transitions sit in the lower half of their track, over the cut. With it: whether `p` is on one of its ends.
        let transition_at = |tl: &Timeline, p: egui::Pos2| {
            let row = row_at(p.y).filter(|r| !trimming && !locked(tl, r) && p.y > r.rect.center().y)?;
            let c = tl.tracks(row.kind)[row.track].cuts(|t| fps.snap(t)).into_iter().find(|c| (to_x(c.start) - 3.0..=to_x(c.end) + 3.0).contains(&p.x))?;
            let (start, end) = c.owner();
            let r = ClipRef { kind: row.kind, track: row.track, start };
            // The end on the edge it belongs to stays there: only the other one can be dragged.
            let on = tl.get(r).map_or(0, |k| if end { k.end() } else { k.start });
            let edge = [c.start, c.end].iter().any(|&t| t != fps.snap(on) && t != on && (p.x - to_x(t)).abs() < 6.0);
            Some(((r, end), edge))
        };

        // Where a key of a clip's volume is drawn, if it's inside the clip.
        let key_at = |row: Rect, c: &Clip, k: &crate::anim::Key| {
            let y = volume_line(row, k.v)?.0;
            (c.src_in..=c.src_out).contains(&k.t).then(|| pos2(to_x(c.start + k.t - c.src_in), y))
        };
        // The volume line, or a key on it, under `p`.
        let on_volume = |tl: &Timeline, p: egui::Pos2| {
            let row = row_at(p.y).filter(|r| r.kind == Kind::Audio && !locked(tl, r))?;
            let near = |c: &Clip| {
                let d = c.volume_keys.keys.iter().enumerate().filter_map(|(i, k)| Some((key_at(row.rect, c, k)?.distance(p), i)));
                d.filter(|d| d.0 <= 6.0).min_by(|a, b| a.0.total_cmp(&b.0)).map(|d| OnVolume { r: ClipRef { kind: row.kind, track: row.track, start: c.start }, keys: vec![d.1], point: true })
            };
            if let Some(key) = tl.audio[row.track].clips.iter().find_map(near) {
                return Some(key);
            }
            let Hit::Body(r) = hit(tl, row.kind, row.track, p.x, grab, to_x) else { return None };
            let c = tl.get(r)?;
            let src = |x: f32| c.src_in + to_t(x) - c.start;
            // A few pixels to each side too, so a steep line can be grabbed.
            let (mut top, mut bottom) = (f32::MAX, f32::MIN);
            for x in [p.x - 4.0, p.x, p.x + 4.0] {
                let y = volume_line(row.rect, c.volume_at(src(x)))?.0;
                (top, bottom) = (top.min(y), bottom.max(y));
            }
            let i = c.volume_keys.keys.partition_point(|k| k.t <= src(p.x));
            let keys = (i.saturating_sub(1)..(i + 1).min(c.volume_keys.keys.len())).collect();
            (top - 4.0..=bottom + 4.0).contains(&p.y).then_some(OnVolume { r, keys, point: false })
        };
        let selecting = self.tool == Tool::Select;
        // The playhead's head, and the nearest marker (true: its end). The head lies over the markers.
        let on_head = move |playhead: i64, p: egui::Pos2| p.y < ruler.top() + 13.0 && (to_x(playhead) - p.x).abs() <= HEAD;
        let marker_at = |tl: &Timeline, p: egui::Pos2| {
            let far = |t: i64| (to_x(t) - p.x).abs();
            let starts = tl.markers.iter().enumerate().map(|(i, m)| (far(m.t), i, false)).filter(|d| d.0 <= MARKER);
            let ends = tl.markers.iter().enumerate().filter(|(_, m)| m.len > 0).map(|(i, m)| (far(m.t + m.len), i, true)).filter(|d| d.0 <= 5.0);
            starts.chain(ends).filter(|_| p.y < ruler.top() + 13.0).min_by(|a, b| a.0.total_cmp(&b.0)).map(|d| (d.1, d.2))
        };
        // The fade handles sit in a clip's top corners, at the end of each fade.
        let fade_at = |tl: &Timeline, p: egui::Pos2| {
            let row = row_at(p.y).filter(|r| !trimming && !locked(tl, r))?;
            let c = tl.tracks(row.kind)[row.track].clips.iter().find(|c| to_x(c.start) - EDGE <= p.x && p.x <= to_x(c.end()) + EDGE)?;
            let near_top = p.y < row.rect.top() + 12.0 && to_x(c.end()) - to_x(c.start) > 30.0;
            let r = ClipRef { kind: row.kind, track: row.track, start: c.start };
            let (fi, fo) = (to_x(c.start + c.fade_in.min(c.len())), to_x(c.end() - c.fade_out.min(c.len())));
            if !near_top {
                None
            } else if (p.x - fi).abs() <= 6.0 {
                Some((r, false))
            } else if (p.x - fo).abs() <= 6.0 {
                Some((r, true))
            } else {
                None
            }
        };

        // ---- press: scrub on the ruler; select, move, trim or blade on the tracks ----
        let ctrl = ui.input(|i| i.modifiers.command);
        if let Some(p) = hover.filter(|p| p.x >= x0 && ui.input(|i| i.pointer.primary_pressed())) {
            self.source_focus = false;
            self.vol_key = None;
            let gap = self.gap_sel.take();
            if p.y >= ruler.bottom() {
                self.edit_point = None; // the playhead can move with it picked
            }
            let row = row_at(p.y).filter(|r| !locked(&self.timeline, r));
            let h = row.map_or(Hit::Empty, |r| hit(&self.timeline, r.kind, r.track, p.x, grab, to_x));
            let alt = ui.input(|i| i.modifiers.alt);
            if on_head(self.timeline_mon.playhead, p) && !alt {
                self.drag = Some(Drag::Scrub { off: p.x - to_x(self.timeline_mon.playhead) });
            } else if let Some((index, end)) = marker_at(&self.timeline, p) {
                self.timeline_mon.seek(&audio, self.timeline.markers[index].t);
                self.drag = Some(Drag::Marker { index, x: p.x, stretch: end || alt, before: self.timeline.clone() });
            } else if p.y < ruler.bottom() {
                self.drag = Some(Drag::Scrub { off: 0.0 });
            } else if self.tool == Tool::Blade {
                self.timeline.solo.0 = ui.input(|i| i.modifiers.alt) == self.prefs.linked; // Alt cuts one half of a linked pair
                if let Hit::Body(r) | Hit::Edge(r, _) = h {
                    let mut t = to_t(p.x);
                    if self.prefs.snapping {
                        t = snap_to(&[self.timeline_mon.playhead], t, tol).unwrap_or(t);
                    }
                    let before = self.timeline.clone();
                    self.timeline.split(r, fps.snap(t));
                    self.commit(before);
                }
            } else {
                // Alt picks one half of a linked pair, which then moves, trims and deletes alone, until
                // something else is picked without it.
                let (alt, was) = (ui.input(|i| i.modifiers.alt) == self.prefs.linked, self.timeline.solo.0);
                let under = match h {
                    Hit::Body(r) | Hit::Edge(r, _) => Some(r),
                    _ => None,
                };
                let whole = self.selection.clone();
                if alt && !was {
                    // What was selected with its links stays so, each half on its own; without Ctrl it's just this one.
                    let all: HashSet<ClipRef> = self.selection.iter().flat_map(|&s| self.timeline.linked(s)).collect();
                    self.selection = if ctrl { all.into_iter().collect() } else { under.into_iter().collect() };
                }
                self.timeline.solo.0 = alt || was && (ctrl || under.is_some_and(|r| self.selection.contains(&r)));
                // A volume key comes first: it's small and may lie on anything else.
                let volume = on_volume(&self.timeline, p).filter(|_| selecting && !ctrl);
                let key = volume.as_ref().is_some_and(|v| v.point);
                let fade_handle = fade_at(&self.timeline, p).filter(|_| !key);
                let cut = transition_at(&self.timeline, p).filter(|_| !key);
                self.cut_sel = cut.map(|c| c.0);
                if let Some((cut, edge)) = cut {
                    self.selection.clear();
                    if edge {
                        self.drag = Some(Drag::Cut { cut, before: self.timeline.clone() });
                    }
                } else if let Some((r, out)) = fade_handle {
                    self.selection = vec![r];
                    self.drag = Some(Drag::Fade { r, out, before: self.timeline.clone() });
                } else if let Some(mut on) = volume {
                    // Alt adds a key here instead of picking one half of a linked pair.
                    self.timeline.solo.0 = was && self.selection.contains(&on.r);
                    self.selection = vec![on.r];
                    let before = self.timeline.clone();
                    if let Some(c) = self.timeline.get_mut(on.r) {
                        if !on.point && ui.input(|i| i.modifiers.alt) {
                            let t = c.src_in + fps.snap(to_t(p.x)).clamp(c.start, c.end()) - c.start;
                            on = OnVolume { keys: vec![c.add_volume_key(t)], point: true, ..on };
                        }
                        self.vol_key = on.point.then(|| (on.r, c.volume_keys.keys[on.keys[0]].t));
                        self.drag = Some(Drag::Volume { on, base: c.clone(), by: vec2(0.0, 0.0), before });
                    }
                } else {
                match h {
                    Hit::Edge(r, left) if !ctrl => {
                        self.selection = vec![r];
                        let off = to_t(p.x) - self.timeline.get(r).map_or(0, |c| if left { c.start } else { c.end() });
                        self.drag = Some(Drag::Trim { r, left, off, how: trim_how(&self.timeline, r, left, p.x), before: self.timeline.clone() });
                    }
                    Hit::Body(r) if trimming && !ctrl => {
                        self.selection = vec![r];
                        let slide = row.is_some_and(|row| on_name(row, p.y));
                        self.drag = Some(Drag::Slip { r, grab: to_t(p.x), slide, before: self.timeline.clone() });
                    }
                    Hit::Body(r) | Hit::Edge(r, _) if ctrl => match self.timeline.with_links(r).iter().position(|s| self.selection.contains(s)) {
                        // Its linked half goes too, or it would bring this one back.
                        Some(_) => {
                            let gone = self.timeline.with_links(r);
                            self.selection.retain(|s| !gone.contains(s));
                        }
                        None if alt => self.selection.push(r),
                        None => self.selection.extend(self.timeline.linked(r)),
                    },
                    Hit::Body(r) => {
                        // Alt on a clip that's selected with its other half may be the start of copying both.
                        let half = (alt && !was && ui.input(|i| i.modifiers.alt) && whole.iter().any(|&s| self.timeline.linked(s).contains(&r))).then_some(r);
                        if half.is_some() {
                            self.timeline.solo.0 = false;
                            self.selection = whole;
                        }
                        if !self.selection.contains(&r) && half.is_none() {
                            self.selection = vec![r];
                        }
                        let mut refs = vec![r];
                        refs.extend(self.selection.iter().copied().filter(|&s| s != r));
                        let i = (r.kind == Kind::Audio) as usize;
                        let lanes = Lanes { rows: rows.iter().filter(|w| w.kind == r.kind).map(|w| (w.track, w.rect.y_range())).collect(), band: bands[i].y_range(), scroll: self.tl_vscroll[i] };
                        self.drag = Some(Drag::Move { grab: to_t(p.x), from: r, refs, half, lanes, before: self.timeline.clone() });
                    }
                    // Empty space: drag a box to select clips (Ctrl adds to what's selected).
                    _ => {
                        let base = if ctrl { self.selection.clone() } else { Vec::new() };
                        self.selection = base.clone();
                        self.gap_sel = gap;
                        self.drag = Some(Drag::Select { from: (to_t(p.x), p.y), base });
                    }
                }
                }
            }
        }

        // ---- drag in progress ----
        let down = ui.input(|i| i.pointer.primary_down());
        // A click changes nothing: snapping, or the handle's middle, would pull things over without the pointer moving.
        if ui.input(|i| i.pointer.primary_pressed()) {
            self.drag_moved = false;
        }
        self.drag_moved |= ui.input(|i| i.pointer.press_origin()).zip(pointer).is_some_and(|(a, b)| a.distance(b) >= 3.0);
        let still = !self.drag_moved;
        let mut band = None;
        match (self.drag.take(), pointer) {
            (Some(Drag::Scrub { off }), Some(p)) if down => {
                self.timeline_mon.seek(&audio, fps.snap(to_t(p.x - off)).min(self.timeline.duration()));
                ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
                self.drag = Some(Drag::Scrub { off });
            }
            (Some(Drag::Move { grab, from, refs, half, lanes, before }), Some(p)) if down => {
                if let Some(c) = before.get(from) {
                    let mut start = (c.start + to_t(p.x) - grab).max(0);
                    if self.prefs.snapping && !still {
                        let moving: HashSet<ClipRef> = refs.iter().flat_map(|&r| before.with_links(r)).collect();
                        let points = self.snap_points(&before, &moving);
                        let pull = [snap_to(&points, start, tol).map(|s| s - start), snap_to(&points, start + c.len(), tol).map(|e| e - start - c.len())];
                        start += pull.into_iter().flatten().min_by_key(|d| d.abs()).unwrap_or(0);
                    }
                    let (copy, straight) = ui.input(|i| (i.modifiers.alt, i.modifiers.shift));
                    let dt = if straight || still { 0 } else { fps.snap(start.max(0)) - c.start };
                    let (had, video) = (before.tracks(from.kind), from.kind == Kind::Video);
                    let scrolled = if video { self.tl_vscroll[0] - lanes.scroll } else { lanes.scroll - self.tl_vscroll[1] };
                    let y = p.y - scrolled;
                    let mut target = lanes.rows.iter().find(|r| r.1.contains(y) && lanes.band.contains(p.y)).map(|r| r.0).filter(|&t| !had[t].locked).unwrap_or(from.track);
                    let mut tl = before.clone();
                    // Copies dragged past the outermost track go on a new one, or on that one while it's empty.
                    let past = if video { p.y < lanes.band.min || lanes.rows.iter().all(|r| y < r.1.min) } else { lanes.rows.iter().all(|r| y > r.1.max) };
                    let all: Vec<ClipRef> = refs.iter().flat_map(|&r| before.with_links(r)).filter(|r| r.kind == from.kind).collect();
                    if copy && past && !still && all.iter().all(|&r| before.get(r).is_some_and(|c| !c.caption)) {
                        let under = before.under_subtitles(from.kind);
                        let top = all.iter().map(|r| r.track).max().unwrap_or(from.track);
                        let spare = had[under - 1].clips.is_empty() && !had[under - 1].locked;
                        target = (under - spare as usize).min(from.track + 15 - top);
                        tl.make_tracks(from.kind, top + target - from.track);
                    }
                    let d = target as isize - from.track as isize;
                    let (dv, da) = if video { (d, 0) } else { (0, d) };
                    self.selection = if copy { tl.duplicate(&refs, dt, dv, da) } else { tl.move_clips(&refs, dt, dv, da) };
                    if self.selection.is_empty() {
                        self.selection = refs.clone(); // not dragged anywhere yet
                    }
                    self.timeline = tl;
                    ui.ctx().set_cursor_icon(if copy { CursorIcon::Copy } else { CursorIcon::Grabbing });
                }
                self.drag = Some(Drag::Move { grab, from, refs, half, lanes, before });
            }
            (Some(Drag::Move { half: Some(r), before, .. }), _) if self.timeline == before => {
                self.timeline.solo.0 = true;
                self.selection = vec![r];
            }
            (Some(d @ (Drag::Trim { .. } | Drag::Fade { .. } | Drag::Cut { .. })), Some(_)) if down && still => self.drag = Some(d),
            (Some(Drag::Trim { r, left, off, how, before }), Some(p)) if down => {
                if let Some(i) = before.tracks(r.kind)[r.track].clips.iter().position(|c| c.start == r.start) {
                    let mut t = to_t(p.x) - off; // below 0 gives back what a ripple took off the first clip
                    if self.prefs.snapping {
                        let moving: HashSet<ClipRef> = before.with_links(r).into_iter().collect();
                        t = snap_to(&self.snap_points(&before, &moving), t, tol).unwrap_or(t);
                    }
                    let (t, frame) = (fps.snap(t), fps.time_of(1));
                    let mut tl = before.clone();
                    let media_len = |m: usize| self.media[m].info.duration;
                    match how {
                        How::Plain => {
                            tl.trim(r, left, t, media_len, frame);
                        }
                        How::Ripple => tl.ripple_trim(&[r], left, t, media_len, frame),
                        How::Roll => {
                            tl.roll(r, left, t, media_len, frame);
                        }
                    }
                    self.selection = vec![ClipRef { start: tl.tracks(r.kind)[r.track].clips[i].start, ..r }];
                    self.timeline = tl;
                    ui.ctx().set_cursor_icon(if how == How::Roll { CursorIcon::ResizeColumn } else { CursorIcon::ResizeHorizontal });
                }
                self.drag = Some(Drag::Trim { r, left, off, how, before });
            }
            (Some(Drag::Slip { r, grab, slide, before }), Some(p)) if down => {
                let frames = fps.frame_of(to_t(p.x)) - fps.frame_of(grab);
                let mut tl = before.clone();
                if slide {
                    let to = fps.time_of((fps.frame_of(r.start) + frames).max(0));
                    let now = tl.slide(r, to - r.start, |m| self.media[m].info.duration, fps.time_of(1));
                    let d = now.start - r.start;
                    self.selection = vec![now];
                    self.status = format!("Slide: {}{}", if d < 0 { "-" } else { "+" }, fps.timecode(d.abs()));
                } else {
                    // Dragging right pulls earlier source into view, like sliding the film under the frame.
                    let d = -fps.time_of(frames.abs()) * frames.signum();
                    tl.slip(r, d, |m| self.media[m].info.duration);
                    if let Some(c) = tl.get(r) {
                        self.status = format!("Slip: source in {}", fps.timecode(c.file_marks().0.unwrap_or(0)));
                    }
                }
                self.timeline = tl;
                ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
                self.drag = Some(Drag::Slip { r, grab, slide, before });
            }
            (Some(Drag::Select { from, base }), Some(p)) if down => {
                let (ta, tb) = (from.0.min(to_t(p.x)), from.0.max(to_t(p.x)));
                let (ya, yb) = (from.1.min(p.y), from.1.max(p.y));
                let mut sel = base.clone();
                let seen = |r: &Row| Some(r.rect.intersect(r.band)).filter(Rect::is_positive);
                for row in rows.iter().filter(|r| seen(r).is_some_and(|s| s.bottom() > ya && s.top() < yb) && !locked(&self.timeline, r)) {
                    for c in self.timeline.tracks(row.kind)[row.track].clips.iter().filter(|c| c.start < tb && c.end() > ta) {
                        let r = ClipRef { kind: row.kind, track: row.track, start: c.start };
                        if !sel.contains(&r) {
                            sel.push(r);
                        }
                    }
                }
                self.selection = sel;
                band = Some(Rect::from_two_pos(pos2(to_x(from.0).max(x0), from.1), pos2(p.x.max(x0), p.y)));
                self.drag = Some(Drag::Select { from, base });
            }
            (Some(Drag::Fade { r, out, before }), Some(p)) if down => {
                let mut tl = before.clone();
                if let Some(c) = tl.get_mut(r) {
                    let len = c.len();
                    let at = fps.snap(to_t(p.x));
                    if out {
                        c.fade_out = (c.end() - at).clamp(0, len);
                    } else {
                        c.fade_in = (at - c.start).clamp(0, len);
                    }
                }
                self.timeline = tl;
                ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
                self.drag = Some(Drag::Fade { r, out, before });
            }
            (Some(Drag::Volume { on, base, mut by, before }), Some(_)) if down => {
                let fine = ui.input(|i| i.modifiers.shift);
                let room = rows.iter().find(|w| w.kind == on.r.kind && w.track == on.r.track).and_then(|w| volume_line(w.rect, 0.0)).map_or(1.0, |l| l.1);
                let step = if ui.input(|i| i.pointer.primary_pressed()) { vec2(0.0, 0.0) } else { ui.input(|i| i.pointer.delta()) };
                by += step * if fine { 0.1 } else { 1.0 };
                if step != vec2(0.0, 0.0)
                    && let Some(c) = self.timeline.get_mut(on.r)
                {
                    let moved = |db: f32| match super::sound::fader_move(db, by.y / room) {
                        _ if by.y == 0.0 => db,
                        v if v.abs() < 0.3 && !fine => 0.0,
                        v => (v * 10.0).round() / 10.0,
                    };
                    (c.volume, c.volume_keys) = (if on.keys.is_empty() { moved(base.volume) } else { base.volume }, base.volume_keys.clone());
                    for &i in &on.keys {
                        c.volume_keys.keys[i].v = moved(base.volume_keys.keys[i].v);
                    }
                    if on.point {
                        // Sideways too, between its neighbours and inside the clip. A few pixels don't count.
                        let (i, frame, keys) = (on.keys[0], fps.time_of(1), &mut c.volume_keys.keys);
                        let lo = i.checked_sub(1).map_or(base.src_in, |p| (keys[p].t + frame).max(base.src_in));
                        let hi = keys.get(i + 1).map_or(base.src_out, |n| (n.t - frame).min(base.src_out));
                        if by.x.abs() >= 3.0 && lo <= hi {
                            let at = base.start + keys[i].t - base.src_in + (by.x as f64 / pps * SEC as f64) as i64;
                            keys[i].t = (base.src_in + fps.snap(at.max(0)) - base.start).clamp(lo, hi);
                        }
                        self.vol_key = Some((on.r, keys[i].t));
                    }
                }
                self.drag = Some(Drag::Volume { on, base, by, before });
            }
            (Some(Drag::Cut { cut, before }), Some(p)) if down => {
                let (r, end) = cut;
                let mut tl = before.clone();
                let clips = &before.tracks(r.kind)[r.track].clips;
                let both = !end && clips.iter().any(|c| c.end() == r.start);
                if let Some(c) = tl.get_mut(r) {
                    let far = (fps.snap(to_t(p.x)) - if end { c.end() } else { c.start }).abs().max(fps.time_of(1));
                    if let Some(t) = if end { &mut c.trans_out } else { &mut c.trans_in } {
                        t.len = if both && t.align == 0 { 2 * far } else { far };
                        self.status = format!("Transition: {}", fps.timecode(t.len));
                    }
                }
                self.timeline = tl;
                ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
                self.drag = Some(Drag::Cut { cut, before });
            }
            (Some(Drag::Marker { index, x, stretch, before }), Some(p)) if down => {
                let mut tl = before.clone();
                // A click only goes there.
                if (p.x - x).abs() >= 3.0 {
                    let mut m = tl.markers.remove(index);
                    let was = if stretch { m.t + m.len } else { m.t };
                    let mut t = (was + to_t(p.x) - to_t(x)).max(0);
                    if self.prefs.snapping {
                        t = snap_to(&self.snap_points(&tl, &HashSet::new()), t, tol).unwrap_or(t);
                    }
                    let t = fps.snap(t);
                    if stretch { m.len = (t - m.t).max(0) } else { m.t = t }
                    self.status = format!("{}: {}", m.name, fps.timecode(if stretch { m.len } else { m.t }));
                    tl.put_marker(m);
                    ui.ctx().set_cursor_icon(if stretch { CursorIcon::ResizeHorizontal } else { CursorIcon::Grabbing });
                }
                self.timeline = tl;
                self.drag = Some(Drag::Marker { index, x, stretch, before });
            }
            (Some(Drag::Height { kind, track, from, y, before }), Some(p)) if down => {
                let h = sized(from + if kind == Kind::Video { y - p.y } else { p.y - y });
                if h != from && let Some(t) = self.timeline.tracks_mut(kind).get_mut(track) {
                    self.prefs.track_h = Some(size); // the others keep the height they have now
                    t.height = Some(h / size[(kind == Kind::Audio) as usize]);
                }
                ui.ctx().set_cursor_icon(CursorIcon::ResizeVertical);
                self.drag = Some(Drag::Height { kind, track, from, y, before });
            }
            // Let go where it was pressed, between two clips: that gap is selected, or no longer.
            (Some(Drag::Select { from, .. }), Some(p)) => {
                let still = (p - pos2(to_x(from.0), from.1)).length() < 3.0;
                let row = row_at(p.y).filter(|r| still && self.selection.is_empty() && !locked(&self.timeline, r));
                let gap = row.and_then(|r| self.timeline.gap_at(r.kind, r.track, from.0).map(|(a, b)| (r.kind, r.track, a, b)));
                self.gap_sel = gap.filter(|_| gap != self.gap_sel);
            }
            (Some(Drag::Move { before, .. } | Drag::Trim { before, .. } | Drag::Slip { before, .. } | Drag::Fade { before, .. } | Drag::Volume { before, .. } | Drag::Cut { before, .. } | Drag::Height { before, .. } | Drag::Marker { before, .. }), _) => self.commit(before),
            _ => {}
        }
        // Double-click the line or a key: back to 0 dB.
        if resp.double_clicked()
            && selecting
            && !ui.input(|i| i.modifiers.alt)
            && let Some(on) = hover.and_then(|p| on_volume(&self.timeline, p))
        {
            let before = self.timeline.clone();
            if let Some(c) = self.timeline.get_mut(on.r) {
                if on.keys.is_empty() {
                    c.volume = 0.0;
                }
                on.keys.iter().for_each(|&i| c.volume_keys.keys[i].v = 0.0);
            }
            self.commit(before);
        }

        // ---- drops from the media pool or the source viewer ----
        let dropping = resp
            .dnd_hover_payload::<DragMedia>()
            .map(|m| (m.0[0], 0, m.0.iter().map(|&i| self.media[i].info.clip_len()).sum()))
            .or_else(|| resp.dnd_hover_payload::<DragRange>().map(|r| (r.media, r.src_in, r.src_out)));
        // Alt drops only the sound, Shift only the picture, Ctrl+Shift inserts. A clip that has just one half always lands.
        let (alt, shift, insert) = ui.input(|i| (i.modifiers.alt, i.modifiers.shift, i.modifiers.command && i.modifiers.shift));
        let halves = |app: &Self, m: usize| {
            let info = &app.media[m].info;
            let (v, a) = (info.has_video(), info.has_audio);
            if insert || !(v && a) { (v, a) } else { (!alt, alt || !shift) }
        };
        let drop_at = pointer.filter(|p| rect.contains(*p) && p.x >= x0).map(|p| {
            let mut t = to_t(p.x);
            if self.prefs.snapping {
                t = snap_to(&self.snap_points(&self.timeline, &HashSet::new()), t, tol).unwrap_or(t);
            }
            let row = row_at(p.y);
            let v = row.filter(|r| r.kind == Kind::Video).map_or(0, |r| r.track);
            let a = row.filter(|r| r.kind == Kind::Audio).map_or(0, |r| r.track);
            // A locked track can't take the drop: it goes to the lowest unlocked one.
            let open = |kind: Kind, want: usize| {
                let tracks = self.timeline.tracks(kind);
                // Below every track: on a new one (or the last, while it's empty).
                if p.y > tracks_end {
                    let spare = tracks.last().is_some_and(|t| t.clips.is_empty() && !t.locked);
                    return (tracks.len() - spare as usize).min(15);
                }
                // Above every track: a picture goes on a new one.
                if kind == Kind::Video && !sound && tracks_top - ruler.bottom() > 20.0 && p.y > ruler.bottom() && p.y < tracks_top {
                    let under = self.timeline.under_subtitles(kind);
                    let spare = under.checked_sub(1).filter(|&i| tracks[i].clips.is_empty() && !tracks[i].locked);
                    return spare.unwrap_or(tracks.len()).min(15);
                }
                if tracks.get(want).is_some_and(|t| t.locked) { tracks.iter().position(|t| !t.locked).unwrap_or(want) } else { want }
            };
            (fps.snap(t), open(Kind::Video, v), open(Kind::Audio, a))
        });
        let released = dropped::<DragMedia>(&resp)
            .map(|m| m.0.iter().map(|&i| (i, 0, self.media[i].info.clip_len())).collect::<Vec<_>>())
            .or_else(|| dropped::<DragRange>(&resp).map(|r| vec![(r.media, r.src_in, r.src_out)]));
        if let (Some(clips), Some((mut at, mut v, tr))) = (released, drop_at) {
            // One after the other.
            self.one_step(|app| {
                for (m, a, b) in clips {
                    let (picture, sound) = halves(app, m);
                    if app.place_media(m, a, b, at, insert, picture.then_some(v), sound.then_some(tr)) {
                        at += b - a;
                        // It may have been a new track, which goes under the subtitles.
                        v = app.selection.first().filter(|r| r.kind == Kind::Video).map_or(v, |r| r.track);
                    }
                }
            });
            self.source_focus = false;
        }

        if let Some((at, v, a)) = drop_at
            && files_over.is_some()
            && !self.file_drop.is_empty()
        {
            let (files, first) = (std::mem::take(&mut self.file_drop), std::time::Instant::now());
            self.import(files, Then::Place { at, v, a, first });
            self.source_focus = false;
        }

        // An effect: onto the clip under the pointer, a cut, or (titles, generators) a track.
        let target = pointer.filter(|p| rect.contains(*p) && p.x >= x0).map(|p| {
            let row = row_at(p.y).filter(|r| !locked(&self.timeline, r));
            let clip = row.and_then(|r| self.timeline.at(r.kind, r.track, to_t(p.x)));
            (clip, row.map(|r| (r.kind, r.track)), to_t(p.x))
        });
        let fx_over = resp.dnd_hover_payload::<DragFx>().map(|f| f.0);
        if let (Some(f), Some((clip, track, t))) = (dropped::<DragFx>(&resp), target) {
            let at = drop_at.map_or(t, |d| d.0);
            self.drop_effect(f.0, clip, track, if library()[f.0].is_clip() { at } else { t });
            self.source_focus = false;
        }

        // ---- context menu ----
        if resp.secondary_clicked()
            && let Some(p) = hover
        {
            let key = on_volume(&self.timeline, p).filter(|v| v.point);
            self.vol_key = key.and_then(|v| Some((v.r, self.timeline.get(v.r)?.volume_keys.keys[v.keys[0]].t)));
            let cut = transition_at(&self.timeline, p).filter(|_| self.vol_key.is_none());
            match row_at(p.y).map_or(Hit::Empty, |r| hit(&self.timeline, r.kind, r.track, p.x, grab, to_x)) {
                _ if self.vol_key.is_some() => self.selection = self.vol_key.iter().map(|k| k.0).collect(),
                _ if cut.is_some() => {
                    self.selection.clear();
                    self.cut_sel = cut.map(|c| c.0);
                }
                Hit::Body(r) | Hit::Edge(r, _) if !self.selection.contains(&r) => {
                    self.timeline.solo.0 = false;
                    self.selection = vec![r];
                }
                Hit::Empty => {
                    self.selection.clear();
                    (self.cut_sel, self.edit_point) = (None, None);
                    let row = row_at(p.y).filter(|r| !locked(&self.timeline, r));
                    self.gap_sel = row.and_then(|r| self.timeline.gap_at(r.kind, r.track, to_t(p.x)).map(|(a, b)| (r.kind, r.track, a, b)));
                }
                _ => {}
            }
        }
        // The menu is for the marker at the playhead: go to the one that was clicked.
        if resp.secondary_clicked()
            && let Some(p) = hover.filter(|p| p.y < ruler.bottom() && p.x >= x0)
            && let Some((i, _)) = marker_at(&self.timeline, pos2(p.x, ruler.top()))
        {
            self.timeline_mon.seek(&self.audio, self.timeline.markers[i].t);
        }
        resp.context_menu(|ui| self.timeline_menu(ui));

        // ---- paint ----
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 0.0, PANEL);
        painter.rect_filled(ruler, 0.0, Color32::from_rgb(37, 35, 43));
        painter.hline(rect.x_range(), ruler.bottom(), Stroke::new(1.0, LINE));
        let dur = self.timeline.duration();

        // Ruler: pick a label step at least ~90 px wide.
        let step = [1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0, 120.0, 300.0, 600.0, 1800.0, 3600.0].into_iter().find(|s| s * pps >= 150.0).unwrap_or(3600.0);
        let mut s = (scroll / step).floor() * step;
        while to_x((s * SEC as f64) as i64) < rect.right() {
            // Ticks hang from the top, the label under them.
            for minor in 1..20 {
                let x = to_x(((s + step * minor as f64 / 20.0) * SEC as f64) as i64);
                painter.vline(x, ruler.top()..=ruler.top() + if minor == 10 { 9.0 } else { 5.0 }, Stroke::new(1.0, Color32::from_gray(78)));
            }
            let t = (s * SEC as f64) as i64;
            let x = to_x(t);
            painter.vline(x, ruler.y_range(), Stroke::new(1.0, Color32::from_gray(88)));
            painter.vline(x, ruler.bottom()..=rect.bottom(), Stroke::new(1.0, Color32::from_gray(51)));
            painter.text(pos2(x + 6.0, ruler.center().y - 1.0), Align2::LEFT_CENTER, fps.timecode(t), FontId::proportional(11.0), Color32::from_gray(165));
            s += step;
        }
        // Render cache bar under the ruler: red needs caching, blue is cached.
        let mut at = 0;
        for seg in self.output_program().video {
            let len = seg.src_out - seg.src_in;
            if let Some(key) = seg.cache.then(|| crate::cache::key(&seg, self.prefs.playback)).flatten() {
                let bar = |a: i64, b: i64, c: Color32| {
                    let (xa, xb) = (to_x(at + a - seg.src_in).max(x0), to_x(at + b - seg.src_in).max(x0));
                    painter.rect_filled(Rect::from_x_y_ranges(xa..=xb, ruler.bottom() - 3.0..=ruler.bottom()), 0.0, c);
                };
                bar(seg.src_in, seg.src_out, Color32::from_rgb(190, 50, 50));
                for (a, b) in crate::cache::CACHE.ranges(key, seg.src_in, seg.src_out) {
                    bar(a.max(seg.src_in), b.min(seg.src_out), Color32::from_rgb(70, 130, 230));
                }
            }
            at += len;
        }
        // In/out range.
        if self.timeline.mark_in.is_some() || self.timeline.mark_out.is_some() {
            let (a, b) = (to_x(self.timeline.mark_in.unwrap_or(0)), to_x(self.timeline.mark_out.unwrap_or(dur)));
            painter.rect_filled(Rect::from_x_y_ranges(a.max(x0)..=b.max(x0), ruler.y_range()), 0.0, Color32::from_rgba_unmultiplied(140, 140, 170, 60));
            painter.rect_filled(Rect::from_x_y_ranges(a.max(x0)..=b.max(x0), ruler.bottom()..=rect.bottom()), 0.0, Color32::from_rgba_unmultiplied(140, 140, 170, 14));
        }

        let selected: HashSet<ClipRef> = self.selection.iter().flat_map(|&r| self.timeline.with_links(r)).collect();
        let mut volume_tip = None;
        let volume_hot = match &self.drag {
            Some(Drag::Volume { on, .. }) => Some(on.clone()),
            None if selecting => hover.and_then(|p| on_volume(&self.timeline, p)),
            _ => None,
        };
        // Tracks scrolled out of their band aren't drawn over the other one.
        let within = |row: &Row| painter.with_clip_rect(rect.intersect(row.band));
        let repeats = if self.prefs.repeats {
            self.timeline.repeats(fps.time_of(1), |m| self.media.get(m).is_some_and(|m| !m.info.still && !is_generator(&m.path)))
        } else {
            Vec::new()
        };
        // The picked edit: where, which side, whether it's a cut (else that clip's end or start), on which tracks.
        let point = self.edit_point().and_then(|(cut, side)| {
            let c = self.timeline.get(cut.0)?;
            let at = if cut.1 { c.end() } else { c.start };
            let before = self.before_cut(cut);
            let touches = |r: &ClipRef| self.timeline.get(*r).is_some_and(|c| c.start == at || c.end() == at);
            let tracks: Vec<(Kind, usize)> = std::iter::once(cut.0).chain(before).flat_map(|r| self.timeline.linked(r)).filter(touches).map(|r| (r.kind, r.track)).collect();
            Some((at, side, before.is_some(), cut.1, tracks))
        });
        for row in rows.iter().filter(|r| r.rect.intersects(r.band)) {
            if row.track >= self.timeline.tracks(row.kind).len() {
                continue; // gone since the rows were laid out
            }
            let painter = within(row);
            let track = &self.timeline.tracks(row.kind)[row.track];
            painter.hline(row.rect.x_range(), row.rect.top(), Stroke::new(1.0, Color32::from_gray(33)));
            painter.hline(row.rect.x_range(), row.rect.bottom(), Stroke::new(1.0, Color32::from_gray(33)));
            if let Some((.., a, b)) = self.gap().filter(|g| (g.0, g.1) == (row.kind, row.track)) {
                let g = Rect::from_x_y_ranges(to_x(a)..=to_x(b), row.rect.top() + 1.0..=row.rect.bottom() - 1.0);
                round_fill(&painter, g, 3.0, Color32::from_rgba_unmultiplied(255, 255, 255, 34));
                round_stroke(&painter, g, 3.0, Stroke::new(1.5, ACCENT), StrokeKind::Inside);
            }
            for c in &track.clips {
                let (cx0, cx1) = (to_x(c.start), to_x(c.end()));
                if cx1 < x0 || cx0 > rect.right() {
                    continue;
                }
                let m = &self.media[c.media];
                let r = ClipRef { kind: row.kind, track: row.track, start: c.start };
                let is_sel = selected.contains(&r);
                let base = match c.color {
                    _ if m.offline => OFFLINE_CLIP,
                    Some(i) => palette(i).gamma_multiply(0.62),
                    None if track.color.is_some() => palette(track.color.unwrap_or(0)).gamma_multiply(0.62),
                    None if c.adjust => ADJUST_CLIP,
                    None if is_generator(&m.path) => TITLE_CLIP,
                    None if row.kind == Kind::Video => VIDEO_CLIP,
                    None => AUDIO_CLIP,
                };
                let fill = match (track.off || c.disabled, is_sel) {
                    (true, _) => base.gamma_multiply(0.4),
                    (false, true) => base.gamma_multiply(1.15),
                    _ => base,
                };
                let cr = Rect::from_x_y_ranges(cx0..=cx1, row.rect.top() + 1.0..=row.rect.bottom() - 1.0);
                round_fill(&painter, cr, 3.0, fill);
                let cp = painter.with_clip_rect(cr.shrink(1.0).intersect(painter.clip_rect()));
                // The name along the bottom; pictures or the waveform above it.
                let foot = foot(cr.height());
                let body = Rect::from_min_max(cr.min + vec2(1.0, 1.0), pos2(cr.right() - 1.0, cr.bottom() - foot));
                if row.kind == Kind::Video
                    && self.prefs.clip_pictures
                    && body.height() > 14.0
                    && let Some(t) = &m.thumb
                {
                    // The clip's picture, side by side over its length.
                    // shortcut: one picture per file; decode a strip per clip if people need to see its content move.
                    let size = t.size_vec2();
                    let w = (body.height() * size.x / size.y).max(8.0);
                    let film = painter.with_clip_rect(body.intersect(Rect::from_min_max(pos2(x0, row.band.top()), row.band.max)));
                    film.rect_filled(body, 0.0, Color32::BLACK);
                    let first = ((x0 - body.left()) / w).floor().max(0.0);
                    let mut x = body.left() + first * w;
                    while x < body.right().min(rect.right()) {
                        paint_fit(&film, t, Rect::from_min_size(pos2(x, body.top()), vec2(w, body.height())));
                        x += w;
                    }
                    if c.disabled || track.off {
                        film.rect_filled(body, 0.0, Color32::from_black_alpha(150));
                    }
                }
                let name = if c.name.is_empty() { &m.name } else { &c.name };
                let name = match c.rate.speed {
                    1.0 if c.rate.points.is_empty() => name.clone(),
                    0.0 => format!("Frozen  {name}"),
                    _ if !c.rate.points.is_empty() => {
                        let v = || c.rate.points.iter().map(|p| p.1 * c.rate.speed.signum() * 100.0);
                        format!("{:.0} to {:.0}%  {name}", v().fold(f64::MAX, f64::min), v().fold(f64::MIN, f64::max))
                    }
                    s => format!("{:.0}%  {name}", s * 100.0),
                };
                let name = if c.caption { name.replace('\n', " ") } else { name };
                for p in c.rate.points.iter().filter(|p| (c.src_in..=c.src_out).contains(&p.0)) {
                    let at = to_x(c.start + p.0 - c.src_in);
                    cp.vline(at, cr.y_range(), Stroke::new(1.0, Color32::from_white_alpha(110)));
                    cp.text(pos2(at + 3.0, cr.top() + 1.0), Align2::LEFT_TOP, format!("{:.0}%", p.1 * 100.0), FontId::proportional(9.0), Color32::from_white_alpha(200));
                }
                let ink = if c.disabled { Color32::from_gray(140) } else { Color32::from_gray(240) };
                let y = cr.bottom() - foot / 2.0;
                // Names stay in view when a clip starts left of it.
                let left = cr.left().max(x0) + 7.0;
                if c.link != 0 && cr.right() - left > 24.0 {
                    super::widgets::paint_icon(&cp, "link", pos2(left + 5.0, y), 5.0, ink);
                }
                let length = cp.layout_no_wrap(fps.timecode(c.len()).trim_start_matches("00:").into(), FontId::proportional(11.0), ink);
                let long = cr.right() - left > length.size().x + 60.0;
                let end = if long { cr.right() - length.size().x - 12.0 } else { cr.right() };
                if long {
                    cp.galley(pos2(cr.right() - length.size().x - 7.0, y - length.size().y / 2.0), length, ink);
                }
                cp.with_clip_rect(cp.clip_rect().intersect(Rect::from_x_y_ranges(left..=end.max(left), cr.y_range()))).text(pos2(left + if c.link != 0 { 15.0 } else { 0.0 }, y), Align2::LEFT_CENTER, name, FontId::proportional(11.0), ink);
                let outline = if is_sel { Stroke::new(1.5, ACCENT) } else { Stroke::new(1.0, Color32::from_gray(20)) };
                round_stroke(&painter, cr, 3.0, outline, StrokeKind::Inside);
                // Fades: a shaded corner per fade, and a handle at its end (drag it).
                let (fi, fo) = (to_x(c.start + c.fade_in.min(c.len())), to_x(c.end() - c.fade_out.min(c.len())));
                let shade = Color32::from_rgba_unmultiplied(0, 0, 0, 110);
                if c.fade_in > 0 {
                    cp.add(egui::Shape::convex_polygon(vec![cr.left_top(), pos2(fi, cr.top()), cr.left_bottom()], shade, Stroke::NONE));
                    cp.line_segment([cr.left_bottom(), pos2(fi, cr.top())], Stroke::new(1.0, Color32::from_gray(220)));
                }
                if c.fade_out > 0 {
                    cp.add(egui::Shape::convex_polygon(vec![pos2(fo, cr.top()), cr.right_top(), cr.right_bottom()], shade, Stroke::NONE));
                    cp.line_segment([pos2(fo, cr.top()), cr.right_bottom()], Stroke::new(1.0, Color32::from_gray(220)));
                }
                if cx1 - cx0 > 30.0 && hover.is_some_and(|h| cr.expand(4.0).contains(h)) {
                    for x in [fi.max(cx0 + 4.0), fo.min(cx1 - 4.0)] {
                        round_fill(&painter, Rect::from_center_size(pos2(x, cr.top() + 4.0), vec2(7.0, 7.0)), 2.0, Color32::from_gray(235));
                    }
                }
                // Waveform: read once per file in the background, then drawn from its peaks.
                if row.kind == Kind::Audio && self.prefs.waveforms && body.height() > 8.0 {
                    match self.waves.get(&m.path) {
                        None => super::read_wave(&mut self.waves, &self.tx, &m.path, ui.ctx()),
                        Some(w) if !w.is_empty() => {
                            let (top, bottom) = (body.top() + 2.0, body.bottom());
                            let (mid, half) = ((top + bottom) / 2.0, (bottom - top) / 2.0);
                            let wave = Color32::from_rgb(222, 243, 231).gamma_multiply(if c.disabled || track.off { 0.4 } else { 1.0 });
                            let gain = |t: i64| 10f32.powf(c.volume_at(t) / 20.0);
                            let steady = c.volume_keys.is_empty().then(|| gain(0));
                            let mut x = cx0.max(x0);
                            while x < cx1.min(rect.right()) {
                                let src = c.src_in + to_t(x) - c.start;
                                let (a, b) = (c.rate.file(src), c.rate.file(src + to_t(x + 1.0) - to_t(x)));
                                let i = (a.min(b).max(0) * super::WAVE_RATE / SEC) as usize;
                                let j = (a.max(b) * super::WAVE_RATE / SEC).max(i as i64 + 1) as usize;
                                let p = w.get(i..j.min(w.len())).and_then(|s| s.iter().max()).copied().unwrap_or(0) as f32 / 255.0;
                                let p = (p * steady.unwrap_or_else(|| gain(src))).min(1.0);
                                cp.line_segment([pos2(x, mid - p * half), pos2(x, mid + p * half)], Stroke::new(1.0, wave));
                                x += 1.0;
                            }
                        }
                        _ => {}
                    }
                    // The clip's volume: drag the line or its keys.
                    let live = volume_hot.as_ref().filter(|v| v.r == r);
                    let at = |x: f32| volume_line(row.rect, c.volume_at(c.src_in + to_t(x) - c.start)).map(|l| pos2(x, l.0));
                    let (a, b) = (cx0.max(x0), cx1.min(rect.right()));
                    // Levels sit on the fader's scale, so even a straight ramp in dB bends a little.
                    let steps = if c.volume_keys.is_empty() { 1 } else { ((b - a) / 2.0).ceil().max(1.0) as usize };
                    let mut xs: Vec<f32> = (0..=steps).map(|i| a + (b - a) * i as f32 / steps as f32).collect();
                    xs.extend(c.volume_keys.keys.iter().map(|k| to_x(c.start + k.t - c.src_in)).filter(|x| (a..=b).contains(x)));
                    xs.sort_by(f32::total_cmp);
                    let line: Vec<egui::Pos2> = xs.into_iter().filter_map(at).collect();
                    cp.add(egui::Shape::line(line.clone(), Stroke::new(3.0, Color32::from_black_alpha(130))));
                    cp.add(egui::Shape::line(line, Stroke::new(if live.is_some() { 2.0 } else { 1.0 }, Color32::WHITE)));
                    for (i, k) in c.volume_keys.keys.iter().enumerate() {
                        if let Some(p) = key_at(row.rect, c, k) {
                            let hot = live.is_some_and(|v| v.point && v.keys[0] == i);
                            let color = if self.vol_key == Some((r, k.t)) { ACCENT } else { Color32::WHITE };
                            cp.circle(p, if hot { 5.5 } else { 4.0 }, color, Stroke::new(1.5, Color32::from_gray(25)));
                        }
                    }
                    if let (Some(v), Some(p)) = (live, pointer) {
                        let key = v.keys.first().filter(|_| v.point).and_then(|&i| c.volume_keys.keys.get(i));
                        let tip = key.and_then(|k| Some((key_at(row.rect, c, k)?, k.v)));
                        volume_tip = tip.or_else(|| Some((at(p.x.clamp(cx0, cx1))?, c.volume_at(c.src_in + to_t(p.x.clamp(cx0, cx1)) - c.start)))).map(|(p, db)| (p + vec2(14.0, 0.0), db));
                    }
                }
            }
            // Frames that are on the timeline elsewhere too.
            for (_, a, b) in repeats.iter().filter(|x| (x.0.kind, x.0.track) == (row.kind, row.track)) {
                let bar = Rect::from_x_y_ranges(to_x(*a).max(x0)..=to_x(*b).min(rect.right()), row.rect.top() + 2.0..=row.rect.top() + 5.0);
                if bar.is_positive() {
                    painter.rect_filled(bar, 0.0, Color32::from_rgb(214, 92, 190));
                }
            }
            // Cuts that change nothing (Join Clips takes them back): dashed.
            for (i, c) in track.clips.iter().enumerate().filter(|(_, c)| (x0..rect.right()).contains(&to_x(c.start))) {
                if Timeline::through(&track.clips, i) {
                    let x = to_x(c.start);
                    painter.add(egui::Shape::dashed_line(&[pos2(x, row.rect.top() + 2.0), pos2(x, row.rect.bottom() - 2.0)], Stroke::new(1.5, Color32::from_gray(235)), 4.0, 4.0));
                }
            }
            // Transitions: a band over the cut, split by the line the picture (or sound) changes along.
            for c in track.cuts(|t| fps.snap(t)) {
                let b = Rect::from_x_y_ranges(to_x(c.start)..=to_x(c.end), row.rect.center().y..=row.rect.bottom() - 3.0);
                if b.right() < x0 || b.left() > rect.right() {
                    continue;
                }
                let (start, end) = c.owner();
                let sel = self.selection.is_empty() && self.cut_sel == Some((ClipRef { kind: row.kind, track: row.track, start }, end));
                let bp = painter.with_clip_rect(Rect::from_min_max(pos2(x0, row.rect.top()), rect.max).intersect(row.band));
                round_fill(&bp, b, 3.0, Color32::from_rgba_unmultiplied(225, 225, 235, if sel { 120 } else { 70 }));
                let line = Stroke::new(1.0, Color32::from_gray(240));
                if c.to.is_some() {
                    bp.line_segment([b.left_bottom(), b.right_top()], line);
                }
                if c.from.is_some() {
                    bp.line_segment([b.left_top(), b.right_bottom()], line);
                }
                round_stroke(&bp, b, 3.0, if sel { Stroke::new(2.0, ACCENT) } else { Stroke::new(1.0, Color32::from_gray(230)) }, StrokeKind::Inside);
                if b.width() > 90.0 && b.height() > 12.0 {
                    let g = bp.layout_no_wrap(c.trans.fx.name.clone(), FontId::proportional(10.0), Color32::WHITE);
                    let at = b.center() - g.size() / 2.0;
                    bp.rect_filled(Rect::from_min_size(at, g.size()).expand2(vec2(3.0, 0.0)), 0.0, Color32::from_black_alpha(150));
                    bp.galley(at, g, Color32::WHITE);
                }
            }
            if let Some((at, side, both, end, _)) = point.as_ref().filter(|p| p.4.contains(&(row.kind, row.track)) && to_x(p.0) >= x0) {
                // The picked edit: a line, with a bracket round each side that's trimmed.
                let (p, x, y) = (within(row), to_x(*at), row.rect.y_range());
                let line = Stroke::new(2.0, ACCENT);
                p.vline(x, y, line);
                for (k, on) in [(-6.0, if *both { *side != cutting::Side::Right } else { *end }), (6.0, if *both { *side != cutting::Side::Left } else { !*end })] {
                    if on {
                        [y.min + 1.0, y.max - 1.0].into_iter().for_each(|y| _ = p.line_segment([pos2(x, y), pos2(x + k, y)], line));
                    }
                }
            }
            if track.locked {
                painter.rect_filled(Rect::from_x_y_ranges(x0..=rect.right(), row.rect.y_range()), 0.0, Color32::from_rgba_unmultiplied(0, 0, 0, 90));
            }
        }

        if let Some((at, db)) = volume_tip {
            let g = painter.layout_no_wrap(format!("{db:+.1} dB"), FontId::proportional(12.0), Color32::WHITE);
            let b = Rect::from_center_size(at + vec2(g.size().x / 2.0 + 6.0, 0.0), g.size() + vec2(12.0, 6.0));
            round_fill(&painter, b, 4.0, Color32::from_black_alpha(215));
            painter.galley(b.center() - g.size() / 2.0, g, Color32::WHITE);
            let point = volume_hot.as_ref().is_some_and(|v| v.point);
            let adding = !point && ui.input(|i| i.modifiers.alt) && self.drag.is_none();
            ui.ctx().set_cursor_icon(if adding { CursorIcon::Crosshair } else if point { CursorIcon::Move } else { CursorIcon::ResizeVertical });
        }

        // Where a drop would land.
        if let (Some((m, a, b)), Some((at, v, tr))) = (dropping, drop_at) {
            let ghost = |kind: Kind, track: usize| {
                if let Some(row) = rows.iter().find(|r| r.kind == kind && r.track == track) {
                    let painter = within(row);
                    let g = Rect::from_x_y_ranges(to_x(at)..=to_x(at + b - a), row.rect.top() + 2.0..=row.rect.bottom() - 2.0);
                    round_fill(&painter, g, 4.8, Color32::from_rgba_unmultiplied(255, 255, 255, 40));
                    round_stroke(&painter, g, 4.8, Stroke::new(1.5, ACCENT), StrokeKind::Inside);
                }
            };
            let (picture, sound) = halves(self, m);
            if picture {
                ghost(Kind::Video, v);
            }
            if sound {
                ghost(Kind::Audio, tr);
            }
        }

        // Files from Windows (their length isn't known yet): a line where they'll start.
        if let (Some(p), Some((at, ..))) = (files_over, drop_at) {
            let y = row_at(p.y).map_or(ruler.bottom()..=rect.bottom(), |r| r.rect.y_range().into());
            painter.vline(to_x(at), y, Stroke::new(2.0, ACCENT));
        }
        if let Some((_, v, a)) = drop_at.filter(|_| dropping.is_some() || files_over.is_some())
            && let Some(p) = pointer.filter(|p| p.y > tracks_end || p.y < tracks_top)
        {
            let has = |kind| dropping.is_none_or(|(m, ..)| if kind == Kind::Video { halves(self, m).0 } else { halves(self, m).1 });
            let new: Vec<String> = [(Kind::Video, v, nv, 'V'), (Kind::Audio, a, na, 'A')].into_iter().filter(|&(kind, i, n, _)| i >= n && has(kind)).map(|(_, i, _, c)| format!("{c}{}", i + 1)).collect();
            if !new.is_empty() {
                let top = if p.y > tracks_end { tracks_end + 2.0 } else { (tracks_top - 42.0).max(ruler.bottom()) };
                let band = Rect::from_min_max(pos2(x0, top), pos2(rect.right(), rect.bottom().min(top + 40.0)));
                round_fill(&painter, band, 4.8, Color32::from_rgba_unmultiplied(255, 255, 255, 18));
                round_stroke(&painter, band, 4.8, Stroke::new(1.5, ACCENT), StrokeKind::Inside);
                painter.text(pos2(x0 + 10.0, band.center().y), Align2::LEFT_CENTER, format!("New track {}", new.join(" + ")), FontId::proportional(11.0), Color32::WHITE);
            }
        }

        if let (Some(i), Some((clip, track, t))) = (fx_over, target) {
            let item = &library()[i];
            let mark = |kind: Kind, track: usize, a: i64, b: i64| {
                if let Some(row) = rows.iter().find(|r| r.kind == kind && r.track == track) {
                    let painter = within(row);
                    let g = Rect::from_x_y_ranges(to_x(a)..=to_x(b), row.rect.top() + 2.0..=row.rect.bottom() - 2.0);
                    round_fill(&painter, g, 4.8, Color32::from_rgba_unmultiplied(255, 255, 255, 40));
                    round_stroke(&painter, g, 4.8, Stroke::new(1.5, ACCENT), StrokeKind::Inside);
                }
            };
            let on = clip.and_then(|c| self.timeline.linked(c).into_iter().find(|r| r.kind == item.kind()));
            if item.is_clip() {
                if let (Some((Kind::Video, v)), Some((at, ..))) = (track, drop_at) {
                    mark(Kind::Video, v, at, at + self.generated_len());
                }
            } else if let Some((r, c)) = on.and_then(|r| Some((r, self.timeline.get(r)?))) {
                let half = (self.prefs.trans_secs as f64 * SEC as f64 / 2.0) as i64;
                match item.is_transition() {
                    true if t - c.start > c.end() - t => mark(r.kind, r.track, c.end() - half, c.end() + half),
                    true => mark(r.kind, r.track, c.start - half, c.start + half),
                    false => mark(r.kind, r.track, c.start, c.end()),
                }
            }
        }

        if let Some(b) = band {
            painter.rect(b, 0.0, Color32::from_rgba_unmultiplied(232, 128, 56, 30), Stroke::new(1.0, ACCENT), StrokeKind::Inside);
        }

        // Pointer feedback: what a press would take (in the order it looks), the blade's line. Also until a drag has begun to move.
        let waiting = !self.drag_moved && matches!(self.drag, Some(Drag::Trim { .. } | Drag::Fade { .. } | Drag::Cut { .. } | Drag::Marker { .. }));
        if let Some(p) = hover.filter(|p| p.x >= x0 && (self.drag.is_none() || waiting)) {
            let alt = ui.input(|i| i.modifiers.alt);
            let icon = if p.y < ruler.bottom() {
                match marker_at(&self.timeline, p) {
                    _ if on_head(self.timeline_mon.playhead, p) && !alt && !waiting => Some(CursorIcon::ResizeHorizontal),
                    Some((_, end)) => Some(if end || alt { CursorIcon::ResizeHorizontal } else { CursorIcon::Grab }),
                    None => None,
                }
            } else if let Some(row) = row_at(p.y).filter(|r| !locked(&self.timeline, r)) {
                let key = selecting && !ctrl && on_volume(&self.timeline, p).is_some_and(|v| v.point);
                match (self.tool, hit(&self.timeline, row.kind, row.track, p.x, grab, to_x)) {
                    (Tool::Blade, Hit::Body(_) | Hit::Edge(..)) => {
                        let x = to_x(fps.snap(to_t(p.x)));
                        within(row).line_segment([pos2(x, row.rect.top()), pos2(x, row.rect.bottom())], Stroke::new(1.0, Color32::WHITE));
                        Some(CursorIcon::Crosshair)
                    }
                    (Tool::Blade, _) => None,
                    _ if key => None, // has its own already
                    (_, h) => match (transition_at(&self.timeline, p), h) {
                        (Some((_, edge)), _) => Some(if edge { CursorIcon::ResizeHorizontal } else { CursorIcon::Default }),
                        _ if fade_at(&self.timeline, p).is_some() => Some(CursorIcon::ResizeHorizontal),
                        (_, Hit::Edge(r, left)) => Some(match trim_how(&self.timeline, r, left, p.x) {
                            How::Roll => CursorIcon::ResizeColumn,
                            How::Plain => CursorIcon::ResizeHorizontal,
                            How::Ripple if left => CursorIcon::ResizeEast,
                            How::Ripple => CursorIcon::ResizeWest,
                        }),
                        (_, Hit::Body(_)) if trimming => Some(if on_name(row, p.y) { CursorIcon::Move } else { CursorIcon::Grab }),
                        _ => None,
                    },
                }
            } else {
                None
            };
            if let Some(icon) = icon {
                ui.ctx().set_cursor_icon(icon);
            }
        }

        // Track headers over anything scrolled under them.
        painter.rect_filled(Rect::from_min_max(rect.min, pos2(x0, rect.bottom())), 0.0, STRIP);
        painter.hline(rect.left()..=x0, ruler.bottom(), Stroke::new(1.0, LINE));
        let corner = Rect::from_min_max(rect.min, pos2(x0, ruler.bottom()));
        painter.text(corner.center(), Align2::CENTER_CENTER, fps.timecode(self.timeline_mon.playhead), FontId::proportional(19.0), Color32::from_gray(232));
        for row in rows.iter().filter(|r| r.rect.intersects(r.band)) {
            if row.track >= self.timeline.tracks(row.kind).len() {
                continue; // gone since the rows were laid out
            }
            let painter = within(row);
            let h = Rect::from_min_max(row.rect.min, pos2(x0, row.rect.bottom()));
            let video = row.kind == Kind::Video;
            painter.hline(h.x_range(), h.top(), Stroke::new(1.0, LINE));
            painter.hline(h.x_range(), h.bottom(), Stroke::new(1.0, LINE));
            painter.rect_filled(Rect::from_min_size(h.min, vec2(3.0, h.height())), 0.0, self.timeline.tracks(row.kind)[row.track].color.map_or(if video { VIDEO_CLIP } else { AUDIO_CLIP }, palette));
            let name = self.timeline.track_name(row.kind, row.track);
            let t = &self.timeline.tracks(row.kind)[row.track];
            let (mut off, mut lock, mut solo, count, gain) = (t.off, t.locked, t.solo, t.clips.len(), t.volume);
            // Buttons on the top line: the track's number, lock, and show/hide or solo/mute.
            let line = Rect::from_min_size(h.min + vec2(12.0, 1.0), vec2(h.width() - 16.0, 25.0f32.min(h.height() - 1.0)));
            let header = ui.interact(h.intersect(row.band), ui.make_persistent_id(("track", row.kind, row.track)), Sense::click());
            let mut bar = ui.new_child(egui::UiBuilder::new().max_rect(line).layout(Layout::left_to_right(Align::Center)));
            bar.set_clip_rect(painter.clip_rect());
            bar.spacing_mut().item_spacing.x = 5.0;
            // The track's number: lit where edits from the source viewer go.
            let (badge, dest) = bar.allocate_exact_size(vec2(32.0, 17.0), Sense::click());
            let half = !video as usize;
            let on = self.destinations()[half] == Some(row.track);
            round_fill(&painter, badge, 4.0, if on { Color32::from_rgb(58, 36, 36) } else { Color32::from_gray(if dest.hovered() { 52 } else { 40 }) });
            round_stroke(&painter, badge, 4.0, Stroke::new(1.0, if on { Color32::from_rgb(170, 72, 64) } else { Color32::from_gray(64) }), StrokeKind::Inside);
            painter.text(badge.center(), Align2::CENTER_CENTER, if t.subtitle.is_some() { "ST".into() } else { format!("{}{}", if video { "V" } else { "A" }, row.track + 1) }, FontId::proportional(11.5), Color32::from_gray(if on { 235 } else { 150 }));
            let tip = match (on, video) {
                _ if t.subtitle.is_some() => "Subtitles",
                (true, true) => "The source clip's picture goes here. Click to edit in only its sound",
                (true, false) => "The source clip's sound goes here. Click to edit in only its picture",
                (false, true) => "Click to send the source clip's picture here",
                (false, false) => "Click to send the source clip's sound here",
            };
            if dest.on_hover_text(format!("{name}\n{tip}")).clicked() && t.subtitle.is_none() {
                self.dest[half] = (!on).then_some(row.track);
            }
            if tool_button(&mut bar, if lock { "lock" } else { "unlock" }, lock, "Lock or unlock this track").clicked() {
                lock = !lock;
            }
            let auto = tool_button(&mut bar, "auto", !t.no_auto, "Auto Select: with it on, this track stays in step when clips are deleted, trimmed or inserted on others, and commands without a selection work on it\nAlt+click: only this track · Shift+click: every track of this kind");
            if auto.clicked() {
                let (alt, shift) = ui.input(|i| (i.modifiers.alt, i.modifiers.shift));
                self.toggle_auto(row.kind, row.track, alt, shift);
            }
            if video {
                if tool_button(&mut bar, if off { "eyeoff" } else { "eye" }, !off, "Hide or show this track").clicked() {
                    off = !off;
                }
            } else {
                super::sound::small_letter(&mut bar, "S", &mut solo, Color32::from_rgb(205, 165, 40)).on_hover_text("Solo: hear only soloed tracks");
                super::sound::small_letter(&mut bar, "M", &mut off, ACCENT).on_hover_text("Mute or unmute this track");
                if gain != 0.0 && h.width() > 215.0 {
                    bar.weak(format!("{gain:+.1}")).on_hover_text("The mixer's fader, in dB");
                }
            }
            let named = h.height() > 44.0;
            // Low rows have no line for the name: a new one is typed over the buttons.
            let name_line = Rect::from_center_size(pos2(h.center().x + 4.0, h.top() + if named { 36.0 } else { 13.0 }), vec2(h.width() - 20.0, 19.0));
            if named {
                painter.hline(h.left() + 3.0..=h.right(), h.top() + 26.0, Stroke::new(1.0, Color32::from_gray(26)));
                painter.with_clip_rect(name_line).text(h.min + vec2(14.0, 36.0), Align2::LEFT_CENTER, &name, FontId::proportional(11.5), Color32::from_gray(228));
            }
            if header.double_clicked() && header.interact_pointer_pos().is_some_and(|p| !named || name_line.contains(p)) {
                self.renaming = Some((row.kind, row.track, name.clone()));
            }
            if self.renaming.as_ref().is_some_and(|r| (r.0, r.1) == (row.kind, row.track)) && let Some((_, _, mut text)) = self.renaming.take() {
                let id = ui.make_persistent_id("track-name");
                let field = ui.put(name_line, egui::TextEdit::singleline(&mut text).id(id).font(FontId::proportional(11.5)).margin(egui::Margin::symmetric(3, 2)));
                if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    // Left as it was.
                } else if field.lost_focus() {
                    let before = self.timeline.clone();
                    let plain = format!("{} {}", if video { "Video" } else { "Audio" }, row.track + 1);
                    let text = text.trim();
                    self.timeline.tracks_mut(row.kind)[row.track].name = if text == plain { String::new() } else { text.into() };
                    self.commit(before);
                } else {
                    if !field.has_focus() {
                        field.request_focus();
                        let mut state = egui::text_edit::TextEditState::load(ui.ctx(), id).unwrap_or_default();
                        state.cursor.set_char_range(Some(egui::text::CCursorRange::two(egui::text::CCursor::new(0), egui::text::CCursor::new(text.chars().count()))));
                        state.store(ui.ctx(), id);
                    }
                    self.renaming = Some((row.kind, row.track, text));
                }
            }
            if h.height() > 58.0 {
                painter.text(h.min + vec2(14.0, 51.0), Align2::LEFT_CENTER, if count == 1 { "1 Clip".into() } else { format!("{count} Clips") }, FontId::proportional(11.0), Color32::from_gray(150));
            }
            let t = &self.timeline.tracks(row.kind)[row.track];
            if (off, lock, solo) != (t.off, t.locked, t.solo) {
                let before = self.timeline.clone();
                let t = &mut self.timeline.tracks_mut(row.kind)[row.track];
                (t.off, t.locked, t.solo) = (off, lock, solo);
                self.commit(before);
            }
            // The border away from the line between video and audio sizes the track.
            let y = if video { h.top() } else { h.bottom() };
            let border = Rect::from_x_y_ranges(h.x_range(), y - 3.0..=y + 3.0).intersect(row.band);
            if border.height() > 0.0 {
                let border = ui.interact(border, ui.make_persistent_id(("track-height", row.kind, row.track)), Sense::drag());
                if border.hovered() {
                    ui.ctx().set_cursor_icon(CursorIcon::ResizeVertical);
                }
                if let Some(p) = pointer.filter(|_| border.drag_started_by(egui::PointerButton::Primary)) {
                    self.drag = Some(Drag::Height { kind: row.kind, track: row.track, from: h.height(), y: p.y, before: self.timeline.clone() });
                }
            }
            header.context_menu(|ui| {
                if ui.add_enabled(self.timeline.tracks(row.kind)[row.track].height.is_some(), egui::Button::new("Standard Track Height")).clicked() {
                    let before = self.timeline.clone();
                    self.timeline.tracks_mut(row.kind)[row.track].height = None;
                    self.commit(before);
                }
                if ui.button("Rename Track").on_hover_text("Or double-click its name").clicked() {
                    self.renaming = Some((row.kind, row.track, name.clone()));
                }
                ui.menu_button("Change Track Color", |ui| {
                    let mut color = self.timeline.tracks(row.kind)[row.track].color;
                    let mut pick = color.unwrap_or(u8::MAX);
                    if ui.button("Default").clicked() {
                        color = None;
                    }
                    if ui.horizontal(|ui| color_picker(ui, &mut pick)).inner {
                        color = Some(pick);
                        ui.close();
                    }
                    if color != self.timeline.tracks(row.kind)[row.track].color {
                        let before = self.timeline.clone();
                        self.timeline.tracks_mut(row.kind)[row.track].color = color;
                        self.commit(before);
                    }
                });
                ui.separator();
                if ui.button("Add Video Track").clicked() {
                    self.add_track(Kind::Video);
                }
                if ui.button("Add Audio Track").clicked() {
                    self.add_track(Kind::Audio);
                }
                if ui.button("Add Subtitle Track").on_hover_text("Or bring an .srt file in: File ▸ Import Subtitles").clicked() {
                    self.add_subtitle_track();
                }
                if self.timeline.tracks(row.kind)[row.track].subtitle.is_some() && ui.button("Add Subtitle at Playhead").clicked() {
                    self.add_caption(row.track);
                }
                let tracks = self.timeline.tracks(row.kind);
                let others = tracks.iter().enumerate().any(|(i, t)| i != row.track && t.subtitle.is_none());
                let can_delete = others && tracks[row.track].clips.is_empty();
                if ui.add_enabled(can_delete, egui::Button::new("Delete Track")).on_disabled_hover_text("Only an empty track can be deleted, and one of each kind stays").clicked() {
                    let before = self.timeline.clone();
                    self.timeline.tracks_mut(row.kind).remove(row.track);
                    self.commit(before);
                    // They name tracks by number, and the ones after this have a new one.
                    self.selection.clear();
                    self.let_go();
                    let dest = &mut self.dest[(row.kind == Kind::Audio) as usize];
                    *dest = dest.map(|d| d - (d > row.track) as usize);
                }
            });
        }
        painter.vline(x0, rect.y_range(), Stroke::new(1.0, LINE));

        // The line between the two halves, and a bar for each that has more than it shows.
        if spare < 0.0 && !sound {
            let bar = Rect::from_min_max(bands[0].left_bottom(), bands[1].right_top());
            painter.rect_filled(bar, 0.0, LINE);
            let bar = ui.interact(bar.expand2(vec2(0.0, 1.0)), ui.make_persistent_id("tl-split"), Sense::drag());
            if bar.hovered() || bar.dragged() {
                ui.ctx().set_cursor_icon(CursorIcon::ResizeVertical);
            }
            if bar.dragged() {
                self.tl_split = Some(((line - ruler.bottom() + bar.drag_delta().y) / both).clamp(0.05, 0.95));
            }
        }
        for (i, band) in bands.into_iter().enumerate().filter(|b| hidden[b.0] > 0.0) {
            let rail = Rect::from_min_max(pos2(band.right() - 9.0, band.top()), band.max);
            let (h, whole) = (band.height(), band.height() + hidden[i]);
            let from_top = if i == 0 { hidden[0] - self.tl_vscroll[0] } else { self.tl_vscroll[1] };
            let bar = ui.interact(rail, ui.make_persistent_id(("tl-scroll", i)), Sense::drag());
            let grip = Rect::from_min_size(pos2(rail.left() + 2.0, rail.top() + from_top / whole * h), vec2(5.0, h * h / whole));
            round_fill(&painter, grip, 2.5, Color32::from_gray(if bar.hovered() || bar.dragged() { 150 } else { 95 }));
            if bar.dragged() {
                self.tl_vscroll[i] += bar.drag_delta().y * whole / h * if i == 0 { -1.0 } else { 1.0 };
            }
        }

        for (i, m) in self.timeline.markers.iter().enumerate() {
            let (x, end) = (to_x(m.t), to_x(m.t + m.len));
            if m.len > 0 && end > x0 {
                let bar = Rect::from_x_y_ranges(x.max(x0)..=end, ruler.top() + 2.0..=ruler.top() + 7.0);
                painter.rect_filled(bar, 0.0, palette(m.color).gamma_multiply(0.55));
                painter.vline(end, ruler.top() + 2.0..=ruler.top() + 11.0, Stroke::new(1.5, palette(m.color)));
            }
            if x >= x0 {
                paint_marker(&painter, x, ruler.top(), m.color);
                let spot = ui.interact(Rect::from_center_size(pos2(x, ruler.top() + 6.0), vec2(2.0 * MARKER, 12.0)), ui.make_persistent_id(("marker", i)), Sense::hover());
                let text = if m.note.is_empty() { m.name.clone() } else { format!("{}\n{}", m.name, m.note) };
                spot.on_hover_text(format!("{text}\n(drag to move, Alt+drag for a length, double-click to edit)"));
            }
        }
        // Double-click a marker to name it, note it and colour it.
        if resp.double_clicked()
            && let Some(p) = hover.filter(|p| p.y < ruler.bottom())
            && let Some((i, _)) = marker_at(&self.timeline, pos2(p.x, ruler.top()))
        {
            self.edit_marker(i);
        }
        // Double-click a compound clip to open it. The first click has picked what's under the pointer.
        if resp.double_clicked() && selecting && !ui.input(|i| i.modifiers.any()) && hover.is_some_and(|p| p.y > ruler.bottom() && on_volume(&self.timeline, p).is_none()) && self.selection.first().is_some_and(|&r| self.nest_of(r).is_some()) {
            self.open_compound();
        }
        self.tl_width = rect.right() - x0;
        let x = to_x(self.timeline_mon.playhead);
        if x >= x0 {
            paint_playhead(&painter, x, ruler.top(), rect.bottom());
        }
        // Keep the playhead in view while playing.
        if self.timeline_mon.is_playing() && !panning && (x > rect.right() - 20.0 || x < x0) {
            let pps = self.tl_glide.map_or(self.pps, |g| g.0);
            self.show_timeline_at(pps, (self.timeline_mon.playhead as f64 / SEC as f64 - 1.0).max(0.0));
        }
        if self.timeline.is_empty() {
            empty_state(ui, Rect::from_min_max(pos2(x0, ruler.bottom()), rect.max), "", "Drag clips here from the media pool or the source viewer");
        }
    }

    /// A track header's Auto Select button. `only`: this track alone, or all of them again if it already is.
    fn toggle_auto(&mut self, kind: Kind, track: usize, only: bool, same_kind: bool) {
        let before = self.timeline.clone();
        let on = self.timeline.tracks(kind)[track].no_auto;
        let alone = [Kind::Video, Kind::Audio].iter().all(|&k| self.timeline.tracks(k).iter().enumerate().all(|(i, t)| t.no_auto != ((k, i) == (kind, track))));
        for k in [Kind::Video, Kind::Audio] {
            for (i, t) in self.timeline.tracks_mut(k).iter_mut().enumerate() {
                if only {
                    t.no_auto = !alone && (k, i) != (kind, track);
                } else if (k, i) == (kind, track) || same_kind && k == kind {
                    t.no_auto = !on;
                }
            }
        }
        self.commit(before);
    }

    /// Clip edges (except `moving` ones), markers, marks and the playhead.
    fn snap_points(&self, tl: &Timeline, moving: &HashSet<ClipRef>) -> Vec<i64> {
        let mut v = vec![0, self.timeline_mon.playhead];
        for kind in [Kind::Video, Kind::Audio] {
            for (ti, t) in tl.tracks(kind).iter().enumerate() {
                for c in t.clips.iter().filter(|c| !moving.contains(&ClipRef { kind, track: ti, start: c.start })) {
                    v.extend([c.start, c.end()]);
                }
            }
        }
        v.extend(tl.markers.iter().map(|m| m.t));
        v.extend(tl.mark_in.into_iter().chain(tl.mark_out));
        v
    }

    /// The selected volume key's clip, while that clip is the only thing selected.
    fn volume_key(&self) -> Option<(ClipRef, i64)> {
        self.vol_key.filter(|&(r, t)| self.selection == [r] && self.timeline.get(r).is_some_and(|c| c.volume_keys.find(t).is_some()))
    }

    /// Delete the selected volume key. False if there is none.
    pub(super) fn delete_volume_key(&mut self) -> bool {
        let Some((r, t)) = self.volume_key() else { return false };
        self.vol_key = None;
        let before = self.timeline.clone();
        if let Some(c) = self.timeline.get_mut(r) {
            c.remove_volume_key(t);
        }
        self.commit(before);
        true
    }

    fn timeline_menu(&mut self, ui: &mut egui::Ui) {
        if let Some((r, t)) = self.volume_key() {
            if ui.add(egui::Button::new("Delete Keyframe").shortcut_text(self.keymap.label("ripple_delete"))).clicked() {
                self.delete_volume_key();
            }
            let mut new = self.timeline.clone();
            if let Some(c) = new.get_mut(r) {
                if ui.button("Delete All Volume Keyframes").clicked() {
                    let ts: Vec<i64> = c.volume_keys.keys.iter().map(|k| k.t).filter(|&k| k != t).chain([t]).collect();
                    ts.into_iter().for_each(|t| c.remove_volume_key(t));
                }
                ui.separator();
                if let Some(i) = c.volume_keys.find(t) {
                    for way in crate::anim::Interp::ALL {
                        ui.selectable_value(&mut c.volume_keys.keys[i].interp, way, way.label()).on_hover_text("How the volume goes from here to the next key");
                    }
                }
            }
            if new != self.timeline && self.volume_key().is_some() {
                let before = std::mem::replace(&mut self.timeline, new);
                self.commit(before);
            }
            return;
        }
        if self.selection.is_empty() && self.cut_sel.is_some() {
            if ui.add(egui::Button::new("Delete Transition").shortcut_text(self.keymap.label("ripple_delete"))).clicked() {
                self.delete_cut();
            }
            return;
        }
        if self.selection.is_empty() {
            if self.gap().is_some() {
                if ui.add(egui::Button::new("Ripple Delete Gap").shortcut_text(self.keymap.label("ripple_delete"))).clicked() {
                    self.delete_selected(true);
                }
                ui.separator();
            }
            if ui.button(if self.marker_here().is_some() { "Edit Marker…" } else { "Add Marker at Playhead" }).clicked() {
                self.add_marker(false);
            }
            if ui.add_enabled(!self.clip_board.is_empty(), egui::Button::new("Paste").shortcut_text(self.keymap.label("paste"))).clicked() {
                self.paste_clips(false);
            }
            if ui.button("Add Video Track").clicked() {
                self.add_track(Kind::Video);
            }
            if ui.button("Add Audio Track").clicked() {
                self.add_track(Kind::Audio);
            }
            return;
        }
        if ui.add(egui::Button::new("Delete").shortcut_text(self.keymap.label("delete"))).clicked() {
            self.delete_selected(false);
        }
        if ui.add(egui::Button::new("Ripple Delete").shortcut_text(self.keymap.label("ripple_delete"))).clicked() {
            self.delete_selected(true);
        }
        if ui.add(egui::Button::new("Split at Playhead").shortcut_text(self.keymap.label("split"))).clicked() {
            self.split_at(self.timeline_mon.playhead);
        }
        if ui.add(egui::Button::new("Join Clips").shortcut_text(self.keymap.label("join"))).on_hover_text("Take back cuts that change nothing (shown dashed)").clicked() {
            self.run_action("join", &ui.ctx().clone());
        }
        if ui.add(egui::Button::new("Change Clip Duration…").shortcut_text(self.keymap.label("clip_duration"))).clicked() {
            self.run_action("clip_duration", &ui.ctx().clone());
            ui.close();
        }
        self.compound_menu(ui);
        let any = !self.selection.is_empty();
        let off = any && self.selection.iter().all(|&r| self.timeline.get(r).is_some_and(|c| c.disabled));
        if ui.add_enabled(any, egui::Button::new(if off { "Enable Clip" } else { "Disable Clip" }).shortcut_text(self.keymap.label("toggle_clip"))).clicked() {
            self.toggle_clips();
        }
        for (id, text, tip) in [
            ("select_forward_track", "Select Clips Forward on This Track", "Every clip on it from the playhead on"),
            ("select_forward", "Select Clips Forward on All Tracks", "Every clip from the playhead on"),
            ("select_backward", "Select Clips Backward on All Tracks", "Every clip up to the playhead"),
        ] {
            if ui.add(egui::Button::new(text).shortcut_text(self.keymap.label(id))).on_hover_text(tip).clicked() {
                self.run_action(id, &ui.ctx().clone());
            }
        }
        ui.separator();
        let videos: Vec<ClipRef> = self.selection.iter().copied().filter(|r| r.kind == Kind::Video).collect();
        let flagged = videos.iter().any(|&r| self.timeline.get(r).is_some_and(|c| c.cache));
        if !videos.is_empty() && ui.add(egui::Button::new("Render Cache Clip").selected(flagged)).on_hover_text("Keep this clip's finished frames in memory (Playback ▸ Render Cache)").clicked() {
            let before = self.timeline.clone();
            for r in videos {
                if let Some(c) = self.timeline.get_mut(r) {
                    c.cache = !flagged;
                }
            }
            self.commit(before);
            ui.close();
        }
        let timed: Vec<ClipRef> = self.selection.iter().copied().filter(|&r| self.has_speed(r)).collect();
        if !timed.is_empty() {
            ui.menu_button("Clip Speed", |ui| {
                let rate = self.timeline.get(timed[0]).map(|c| c.rate.clone()).unwrap_or_default();
                let (now, ramp) = (rate.speed, !rate.points.is_empty());
                let mut pick = None;
                for percent in [25, 50, 75, 100, 150, 200, 400, 800] {
                    let speed = percent as f64 / 100.0 * if now < 0.0 { -1.0 } else { 1.0 };
                    if ui.selectable_label(now == speed && !ramp, format!("{percent}%")).clicked() {
                        pick = Some(speed);
                    }
                }
                ui.separator();
                if ui.selectable_label(now < 0.0, "Backwards").clicked() {
                    if ramp {
                        self.retime_clips(&timed, |app, tl, r, ripple| {
                            let c = tl.get(r).unwrap().rate.clone();
                            if c.points.is_empty() {
                                app.speed_one(tl, r, ripple, if now < 0.0 { c.speed.abs() } else { -c.speed.abs() });
                            } else {
                                app.with_points(tl, r, ripple, now >= 0.0, &c.file_points(), c.ease);
                            }
                        });
                        ui.close();
                    } else {
                        pick = Some(if now == 0.0 { -1.0 } else { -now });
                    }
                }
                let moving = timed.iter().any(|&r| self.timeline.get(r).is_some_and(|c| c.rate.speed != 0.0));
                for (name, speeds) in [("Ramp: Slow to Fast", &[0.5, 2.0][..]), ("Ramp: Fast to Slow", &[2.0, 0.5]), ("Ramp: Slow in the Middle", &[2.0, 0.4, 2.0])] {
                    if ui.add_enabled(moving, egui::Button::new(name)).on_hover_text("The speed points are in the inspector, under Speed").clicked() {
                        self.speed_ramp(&timed, speeds);
                        ui.close();
                    }
                }
                if ui.add_enabled(moving, egui::Button::new("Add Speed Point")).on_hover_text("At the playhead").clicked() {
                    self.add_speed_point(&timed);
                    ui.close();
                }
                if ui.add(egui::Button::new("Freeze Frame").selected(now == 0.0).shortcut_text(self.keymap.label("freeze"))).clicked() {
                    self.freeze_clips(&timed);
                    ui.close();
                }
                if let Some(speed) = pick {
                    self.change_speed(&timed, speed);
                    ui.close();
                }
            });
        }
        let heard = self.heard();
        if let Some(first) = heard.first() {
            let mut on = self.timeline.get(*first).is_some_and(|c| c.clean.is_some());
            if ui.checkbox(&mut on, "Remove Background Noise").on_hover_text("The strength is in the inspector's Audio tab").clicked() {
                let before = self.timeline.clone();
                for r in heard.iter().filter(|r| !self.timeline.audio[r.track].locked).copied().collect::<Vec<_>>() {
                    if let Some(c) = self.timeline.get_mut(r) {
                        c.clean = on.then(|| c.clean.unwrap_or_default());
                    }
                }
                self.commit(before);
                ui.close();
            }
        }
        if !heard.is_empty() && ui.button("Normalize Audio Levels…").on_hover_text("Turn clips up or down to a peak or a loudness").clicked() {
            self.dialog = Some(super::Dialog::Normalize(heard.clone()));
            ui.close();
        }
        if !heard.is_empty() && ui.button("Remove Silence…").on_hover_text("Cut out the pauses, picture included").clicked() {
            self.dialog = Some(super::Dialog::Silence(heard.clone()));
            ui.close();
        }
        if !heard.is_empty() && ui.button("Duck Under Other Sound…").on_hover_text("Turn these clips (music, say) down while other tracks are heard").clicked() {
            self.dialog = Some(super::Dialog::Duck(heard.clone(), None, None));
            ui.close();
        }
        if !heard.is_empty() && ui.button("Mark Beats").on_hover_text("Put a timeline marker on every beat of the music").clicked() {
            self.mark_beats(&heard, &ui.ctx().clone());
            ui.close();
        }
        if heard.len() > 1 && ui.button("Line Up by Sound").on_hover_text("Move the clips so that what's heard in all of them is heard at once. The one with a picture stays where it is").clicked() {
            self.line_up(&heard, &ui.ctx().clone());
            ui.close();
        }
        if (!heard.is_empty() || self.listening.is_some()) && ui.button(format!("{}…", self.transcribe_label()).replace("ing…", "ing")).on_hover_text("Captions made from what's said, in English").clicked() {
            self.open_transcribe();
            ui.close();
        }
        let scenes: Vec<ClipRef> = self.selection.iter().flat_map(|&r| self.timeline.with_links(r)).filter(|&r| r.kind == Kind::Video && self.timeline.get(r).is_some_and(|c| self.has_scenes(c))).collect();
        let looking = self.scenes.is_some();
        if (looking || !scenes.is_empty()) && ui.button(if looking { "Stop Looking for Scene Cuts" } else { "Split at Scene Cuts" }).on_hover_text("Cut where the picture changes to another scene").clicked() {
            self.split_at_scenes(&scenes, &ui.ctx().clone());
            ui.close();
        }
        ui.menu_button("Clip Color", |ui| {
            let mut pick: Option<Option<u8>> = None;
            if ui.button("None").clicked() {
                pick = Some(None);
            }
            for (i, (name, c)) in COLORS.iter().enumerate() {
                if ui.button(RichText::new(format!("■  {name}")).color(*c)).clicked() {
                    pick = Some(Some(i as u8));
                }
            }
            if let Some(color) = pick {
                let before = self.timeline.clone();
                let refs: Vec<ClipRef> = self.selection.iter().flat_map(|&r| self.timeline.with_links(r)).collect();
                for r in refs {
                    if let Some(c) = self.timeline.get_mut(r) {
                        c.color = color;
                    }
                }
                self.commit(before);
                ui.close();
            }
        });
        if ui.add(egui::Button::new("Copy").shortcut_text(self.keymap.label("copy"))).clicked() {
            self.copy_clips(ui.ctx());
        }
        if ui.add_enabled(!self.clip_board.is_empty(), egui::Button::new("Paste Attributes…").shortcut_text(self.keymap.label("paste_attributes"))).on_hover_text("Pick which settings of the copied clip these get").clicked() {
            self.ask_attributes();
        }
        let refs = self.comp_clips();
        if !refs.is_empty() {
            self.comp_menu(ui, &refs);
        }
        ui.separator();
        if ui.add_enabled(self.selection.len() > 1, egui::Button::new("Link Clips")).clicked() {
            self.link_selected(true);
        }
        if ui.button("Unlink Clips").clicked() {
            self.link_selected(false);
        }
        ui.separator();
        if ui.button("Open in Source Viewer").on_hover_text("Load the clip's media with its in and out marked").clicked()
            && let Some(c) = self.selection.first().and_then(|&r| self.timeline.get(r)).cloned()
        {
            self.load_source(self.media[c.media].path.clone());
            self.source_marks = c.file_marks();
            let audio = self.audio.clone();
            self.source_mon.seek(&audio, c.file_marks().0.unwrap_or(0));
            self.source_focus = true;
        }
    }
}
