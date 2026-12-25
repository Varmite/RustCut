//! The Edit page's index: every clip and marker of the open timeline in one list, to search and to jump from.

use eframe::egui::{self, Align2, Color32, FontId, Sense, Stroke, StrokeKind, pos2, vec2};

use super::{ACCENT, App};
use super::edit::palette;
use super::widgets::{LINE, empty_state, round_fill, round_stroke, title};
use crate::decode::is_generator;
use crate::timeline::{ClipRef, Kind, SEC};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Item {
    Clip(ClipRef),
    Marker(usize),
}

/// V1, A2.
fn short(r: ClipRef) -> String {
    format!("{}{}", if r.kind == Kind::Video { "V" } else { "A" }, r.track + 1)
}

impl App {
    /// Everything on the timeline in order of time, with its number (which searching doesn't change), as far as it fits
    /// the search.
    pub(super) fn index_items(&self) -> Vec<(usize, Item)> {
        let tl = &self.timeline;
        let mut all: Vec<(i64, u8, usize, Item)> = tl.markers.iter().enumerate().map(|(i, m)| (m.t, 0, i, Item::Marker(i))).collect();
        for (kind, k) in [(Kind::Video, 1), (Kind::Audio, 2)] {
            for (track, t) in tl.tracks(kind).iter().enumerate() {
                all.extend(t.clips.iter().map(|c| (c.start, k, track, Item::Clip(ClipRef { kind, track, start: c.start }))));
            }
        }
        all.sort_by_key(|a| (a.0, a.1, a.2));
        let q = self.index_search.trim().to_lowercase();
        let has = |s: &str| s.to_lowercase().contains(&q);
        let fits = |x: Item| match x {
            Item::Marker(i) => has(&tl.markers[i].name) || has(&tl.markers[i].note) || has("marker"),
            Item::Clip(r) => tl.get(r).is_some_and(|c| has(&c.name) || has(&self.media[c.media].name) || has(&short(r)) || has(&tl.track_name(r.kind, r.track))),
        };
        all.into_iter().enumerate().map(|(n, a)| (n + 1, a.3)).filter(|a| q.is_empty() || fits(a.1)).collect()
    }

    /// Go to a row's place on the timeline and pick what's there.
    pub(super) fn index_go(&mut self, x: Item) {
        let t = match x {
            Item::Clip(r) => r.start,
            Item::Marker(i) => self.timeline.markers[i].t,
        };
        (self.source_focus, self.pool_focus) = (false, None);
        self.let_go();
        self.timeline.solo.0 = false;
        self.selection = if let Item::Clip(r) = x { self.timeline.linked(r) } else { Vec::new() };
        let audio = self.audio.clone();
        self.timeline_mon.seek(&audio, t);
        self.followed = self.timeline_mon.playhead; // or Selection Follows Playhead would pick the top clip there
        let (pps, scroll) = self.tl_glide.unwrap_or((self.pps, self.scroll));
        let (at, wide) = (t as f64 / SEC as f64, self.tl_width as f64 / pps);
        if at < scroll || at > scroll + wide * 0.95 {
            self.show_timeline_at(pps, (at - wide * 0.1).max(0.0));
        }
    }

    pub(super) fn index_ui(&mut self, ui: &mut egui::Ui) {
        title(ui, "Index", |ui| ui.add(egui::TextEdit::singleline(&mut self.index_search).hint_text("Search").desired_width(130.0)));
        let items = self.index_items();
        if items.is_empty() {
            let (what, hint) = if self.index_search.trim().is_empty() { ("Nothing on the timeline", "Its clips and markers are listed here") } else { ("Nothing found", "Clips are found by name and by track (V1, A2)") };
            return empty_state(ui, ui.available_rect_before_wrap(), what, hint);
        }
        let fps = self.fps();
        let (mut go, mut edit) = (None, None);
        // The name takes what the times leave.
        const TIMES: [&str; 5] = ["Record In", "Record Out", "Length", "Source In", "Source Out"];
        egui::ScrollArea::horizontal().id_salt("index-wide").show(ui, |ui| {
            ui.set_min_width(ui.available_width().max(600.0));
            let left = |rect: egui::Rect, i: usize| rect.right() - 84.0 * (TIMES.len() - i) as f32;
            let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 20.0), Sense::hover());
            let head = |x: f32, s: &str| _ = ui.painter().text(pos2(x, row.center().y), Align2::LEFT_CENTER, s, FontId::proportional(11.0), Color32::from_gray(140));
            [(6.0, "#"), (40.0, "Track"), (80.0, "Name")].into_iter().for_each(|(x, s)| head(row.left() + x, s));
            TIMES.iter().enumerate().for_each(|(i, s)| head(left(row, i), s));
            ui.painter().hline(row.x_range(), row.bottom(), Stroke::new(1.0, LINE));
            ui.spacing_mut().item_spacing.y = 0.0;
            egui::ScrollArea::vertical().id_salt("index-rows").auto_shrink(false).show_rows(ui, 20.0, items.len(), |ui, range| {
                for &(n, x) in &items[range] {
                    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 20.0), Sense::click());
                    let p = ui.painter_at(rect);
                    let (track, name, note, times, on, picked) = match x {
                        Item::Marker(i) => {
                            let m = &self.timeline.markers[i];
                            let end = |t: i64| if m.len > 0 { fps.timecode(t) } else { String::new() };
                            (String::new(), m.name.clone(), m.note.clone(), [fps.timecode(m.t), end(m.t + m.len), end(m.len), String::new(), String::new()], true, false)
                        }
                        Item::Clip(r) => {
                            let Some(c) = self.timeline.get(r) else { continue };
                            let m = &self.media[c.media];
                            let own = self.clip_fps(r);
                            let source = if is_generator(&m.path) {
                                [String::new(), String::new()]
                            } else {
                                let (a, b) = if c.rate.speed == 0.0 { (c.rate.from, c.rate.from) } else { c.file_range() };
                                [own.timecode(a), own.timecode(b)]
                            };
                            let [a, b] = source;
                            let name = if c.name.is_empty() { m.name.clone() } else { c.name.replace('\n', " ") };
                            (short(r), name, String::new(), [fps.timecode(c.start), fps.timecode(c.end()), fps.timecode(self.frames_long(c)), a, b], !c.disabled && !self.timeline.tracks(r.kind)[r.track].off, self.selection.contains(&r))
                        }
                    };
                    if picked || resp.hovered() {
                        round_fill(&p, rect, 3.2, Color32::from_gray(if picked { 58 } else { 42 }));
                    }
                    if picked {
                        round_stroke(&p, rect, 3.2, Stroke::new(1.0, ACCENT), StrokeKind::Inside);
                    }
                    let grey = Color32::from_gray(if on { 220 } else { 110 });
                    let text = |p: &egui::Painter, x: f32, s: &str, font: FontId| _ = p.text(pos2(x, rect.center().y), Align2::LEFT_CENTER, s, font, grey);
                    text(&p, rect.left() + 6.0, &n.to_string(), FontId::monospace(11.0));
                    if let Item::Marker(i) = x {
                        p.circle_filled(pos2(rect.left() + 48.0, rect.center().y), 4.0, palette(self.timeline.markers[i].color));
                    }
                    text(&p, rect.left() + 40.0, &track, FontId::monospace(11.0));
                    let mut names = rect;
                    (names.min.x, names.max.x) = (rect.left() + 80.0, left(rect, 0) - 6.0);
                    text(&p.with_clip_rect(names.intersect(p.clip_rect())), names.left(), &name, FontId::proportional(12.0));
                    times.iter().enumerate().for_each(|(i, s)| text(&p, left(rect, i), s, FontId::monospace(11.0)));
                    if resp.clicked() {
                        go = Some(x);
                    }
                    if let Item::Marker(i) = x && resp.double_clicked() {
                        edit = Some(i);
                    }
                    resp.on_hover_text(if note.is_empty() { name } else { format!("{name}\n{note}") });
                }
            });
        });
        if let Some(x) = go {
            self.index_go(x);
        }
        if let Some(i) = edit {
            self.edit_marker(i);
        }
    }
}
