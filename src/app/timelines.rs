//! Several timelines per project: they live in bins next to the media, and one is open at a time.
//! `App::timeline` is the open one; switching swaps it (and its undo history) with its pool slot.

use eframe::egui;

use std::cmp::Reverse;
use std::collections::HashMap;

use super::{App, Dialog, Media, Then};
use crate::decode::is_made;
use crate::mf::Info;
use crate::nest::{self, Nest};
use crate::project::{NamedTimeline, View};
use crate::timeline::{Clip, ClipRef, Format, Kind, Timeline, Track};

impl App {
    /// Open timeline `i`, putting the current one (and its undo history) back in its slot.
    pub(super) fn switch_timeline(&mut self, i: usize) {
        if i == self.current_tl || i >= self.timelines.len() {
            return;
        }
        // A tracker or a look edit in progress belongs to the timeline being left.
        self.end_track();
        if let Some(before) = self.look_before.take() {
            self.commit(before);
        }
        let audio = self.audio.clone();
        self.timeline_mon.pause(&audio);
        let cur = self.current_tl;
        self.timelines[cur].view = self.view();
        self.timelines[cur].timeline = std::mem::take(&mut self.timeline);
        self.tl_undo[cur] = (std::mem::take(&mut self.undo), std::mem::take(&mut self.redo));
        self.timeline = std::mem::take(&mut self.timelines[i].timeline);
        (self.undo, self.redo) = std::mem::take(&mut self.tl_undo[i]);
        self.current_tl = i;
        self.selection.clear();
        self.dest = [Some(0); 2];
        self.desk.picked.clear();
        self.drag = None;
        // Files dropped on the one being left only join the pool.
        self.imports.iter_mut().for_each(|i| i.2 = Then::Pool);
        self.restore_view();
        self.refresh_nests();
        self.status = format!("Opened {}", self.timelines[i].name);
    }

    /// Where the open timeline is being looked at.
    pub(super) fn view(&self) -> View {
        View { playhead: self.timeline_mon.playhead, pps: self.pps, scroll: self.scroll }
    }

    /// Go back to where the open timeline was left.
    pub(super) fn restore_view(&mut self) {
        let v = self.timelines[self.current_tl].view;
        self.timeline_mon.reset(&self.audio);
        self.timeline_mon.jump(v.playhead);
        self.tl_glide = None;
        // What was picked or being named by its place could be something else here.
        self.key_sel.clear();
        self.edit_point = None;
        (self.comp_right, self.renaming, self.node_rename, self.time_entry) = (None, None, None, None);
        if v.pps > 0.0 {
            (self.pps, self.scroll) = (v.pps, v.scroll.max(0.0));
        }
    }

    /// A name no timeline has yet.
    pub(super) fn unique_timeline_name(&self, base: &str) -> String {
        let taken = |n: &str| self.timelines.iter().any(|t| t.name.eq_ignore_ascii_case(n));
        if !taken(base) {
            return base.into();
        }
        (2..).map(|n| format!("{base} {n}")).find(|n| !taken(n)).unwrap()
    }

    /// Add an empty timeline (in the current bin) and open it. Its format follows the open one's.
    pub(super) fn new_timeline(&mut self, name: &str) {
        let name = self.unique_timeline_name(name.trim());
        let mut t = NamedTimeline::new(&name, self.bin.min(self.bins.len() - 1));
        t.timeline = Timeline { format: self.timeline.format, fill: self.timeline.fill, ..Timeline::default() };
        self.timelines.push(t);
        self.tl_undo.push(Default::default());
        self.switch_timeline(self.timelines.len() - 1);
    }

    /// Ask for a new timeline's name and settings; it starts with the pool items `media`.
    pub(super) fn ask_new_timeline(&mut self, media: Vec<usize>) {
        self.custom_format = [false; 2];
        self.dialog = Some(Dialog::NameTimeline { index: None, name: self.unique_timeline_name("Timeline"), media, format: Some((self.timeline.format, self.timeline.fill)) });
    }

    /// Show timeline `i`'s name, with its size and frame rate if `settings`.
    pub(super) fn ask_timeline(&mut self, i: usize, settings: bool) {
        self.custom_format = [false; 2];
        self.dialog = Some(Dialog::NameTimeline { index: Some(i), name: self.timelines[i].name.clone(), media: Vec::new(), format: settings.then(|| (self.content(i).format, self.content(i).fill)) });
    }

    /// Give timeline `i` another size, frame rate and Zoom to Fit: a step in its own undo history, also while it isn't open.
    pub(super) fn set_format(&mut self, i: usize, (format, fill): (Option<Format>, bool)) {
        let mut new = self.content(i).clone();
        (new.format, new.fill) = (format, fill);
        if i == self.current_tl {
            let before = std::mem::replace(&mut self.timeline, new);
            self.commit(before);
        } else if new != self.timelines[i].timeline {
            self.tl_undo[i].0.push(std::mem::replace(&mut self.timelines[i].timeline, new));
            self.tl_undo[i].1.clear();
        }
    }

    /// Save picture track `track` as a cut list for other programs.
    pub(super) fn export_edl(&mut self, track: usize) {
        let title = format!("{} {}", self.timelines[self.current_tl].name, self.timeline.track_name(Kind::Video, track));
        let file = format!("{}.edl", super::deliver::clean_name(&title));
        if let Some(p) = rfd::FileDialog::new().set_file_name(file).add_filter("Cut list", &["edl"]).save_file() {
            let list = crate::edl::write(&title, &self.timeline.video[track], self.fps(), |c| {
                let m = &self.media[c.media];
                // With its extension: that's how other programs find the file.
                if is_made(&m.path) { if c.name.is_empty() { m.name.clone() } else { c.name.clone() } } else { m.path.file_name().map_or_else(|| m.name.clone(), |n| n.to_string_lossy().into()) }
            }, |c| self.media[c.media].info.still);
            self.status = std::fs::write(&p, list).map_or_else(|e| format!("Couldn't write the cut list: {e}"), |_| format!("Saved {}", p.display()));
        }
    }

    pub(super) fn duplicate_timeline(&mut self, i: usize) {
        let content = if i == self.current_tl { self.timeline.clone() } else { self.timelines[i].timeline.clone() };
        let name = self.unique_timeline_name(&format!("{} Copy", self.timelines[i].name));
        self.timelines.push(NamedTimeline { name, bin: self.timelines[i].bin, timeline: content, view: View::default(), id: 0 });
        self.tl_undo.push(Default::default());
        self.switch_timeline(self.timelines.len() - 1);
    }

    /// Delete timeline `i`, after asking if there's something on it.
    pub(super) fn ask_delete_timeline(&mut self, i: usize) {
        if self.timelines.len() > 1 && self.content(i).duration() > 0 {
            self.dialog = Some(super::Dialog::DeleteTimeline(i));
        } else {
            self.delete_timeline(i);
        }
    }

    /// Delete timeline `i`; the last one stays. Deleting the open one opens its neighbour.
    pub(super) fn delete_timeline(&mut self, i: usize) {
        if self.timelines.len() < 2 || i >= self.timelines.len() {
            return;
        }
        let id = self.timelines[i].id;
        let item = self.media.iter().position(|m| id != 0 && nest::id(&m.path) == Some(id));
        if let Some(n) = item.map(|m| self.uses(m)).filter(|n| *n > 0) {
            return self.status = format!("{} is shown by {n} compound clip(s): delete or decompose those first", self.timelines[i].name);
        }
        self.stop_listening(); // it goes by the timeline's number
        if i == self.current_tl {
            self.switch_timeline(if i == 0 { 1 } else { i - 1 });
        }
        let name = self.timelines.remove(i).name;
        self.tl_undo.remove(i);
        if self.current_tl > i {
            self.current_tl -= 1;
        }
        if let Some(m) = item {
            self.remove_media(m); // with undo steps that could bring back a clip of it
        }
        self.status = format!("Deleted {name}");
    }

    /// Which timeline a compound clip shows.
    pub(super) fn nest_of(&self, r: ClipRef) -> Option<u64> {
        nest::id(&self.media[self.timeline.get(r)?.media].path)
    }

    pub(super) fn content(&self, i: usize) -> &Timeline {
        if i == self.current_tl { &self.timeline } else { &self.timelines[i].timeline }
    }

    /// The timelines that timeline `i`'s compound clips show.
    fn nests_in(&self, i: usize) -> Vec<u64> {
        let t = self.content(i);
        let mut ids: Vec<u64> = t.video.iter().chain(&t.audio).flat_map(|t| &t.clips).filter_map(|c| nest::id(&self.media[c.media].path)).collect();
        ids.sort();
        ids.dedup();
        ids
    }

    /// A step of undo or redo put a clip back that now shows the open timeline itself.
    pub(super) fn loops(&self) -> bool {
        let clips = self.timeline.video.iter().chain(&self.timeline.audio).flat_map(|t| &t.clips);
        clips.map(|c| c.media).filter(|&m| nest::id(&self.media[m].path).is_some()).collect::<std::collections::BTreeSet<_>>().into_iter().any(|m| self.holds_this(m))
    }

    /// Pool item `media` shows the open timeline, itself or somewhere inside.
    pub(super) fn holds_this(&self, media: usize) -> bool {
        let (own, mut seen) = (self.timelines[self.current_tl].id, Vec::new());
        let mut next: Vec<u64> = nest::id(&self.media[media].path).into_iter().collect();
        while let Some(id) = next.pop() {
            if id == own {
                return true;
            }
            if !seen.contains(&id) {
                seen.push(id);
                next.extend(self.timelines.iter().position(|t| t.id == id).map(|i| self.nests_in(i)).unwrap_or_default());
            }
        }
        false
    }

    /// Let every compound clip show its timeline as it is now.
    pub(super) fn refresh_nests(&mut self) {
        let mut done = Vec::new();
        for id in self.media.iter().filter_map(|m| nest::id(&m.path)).collect::<Vec<_>>() {
            self.refresh_nest(id, &mut done);
        }
    }

    fn refresh_nest(&mut self, id: u64, done: &mut Vec<u64>) {
        if done.contains(&id) {
            return;
        }
        done.push(id); // before going in: a damaged project's loop ends here
        let Some(i) = self.timelines.iter().position(|t| t.id == id) else { return };
        // Those inside first: their new versions make a new one of this.
        for x in self.nests_in(i) {
            self.refresh_nest(x, done);
        }
        let open = i == self.current_tl;
        if !open {
            std::mem::swap(&mut self.timeline, &mut self.timelines[i].timeline);
        }
        let (program, fps) = (self.clean_program(), self.fps());
        let picture = self.timeline.video.iter().any(|t| !t.clips.is_empty());
        let [width, height] = if picture { self.canvas().unwrap_or([1920, 1080]) } else { [0, 0] };
        if !open {
            std::mem::swap(&mut self.timeline, &mut self.timelines[i].timeline);
        }
        let info = Info { width, height, fps: (fps.0 as u32, fps.1 as u32), duration: program.duration().max(fps.time_of(1)), has_audio: !program.audio.is_empty(), still: false };
        let (path, name) = (nest::publish(id, Nest { program, fps, info: info.clone() }), self.timelines[i].name.clone());
        for m in self.media.iter_mut().filter(|m| nest::id(&m.path) == Some(id)) {
            m.name = name.clone();
            if m.path != path {
                self.waves.remove(&m.path);
                self.probes.remove(&m.path);
                self.probes.remove(&path); // its picture may be known from before, but this item doesn't have it
                (m.path, m.info, m.offline) = (path.clone(), info.clone(), false);
            }
        }
        self.request_probe(&path); // for its small picture
    }

    /// The selected clips, with those linked to them.
    fn picked(&self) -> Vec<ClipRef> {
        let mut refs: Vec<ClipRef> = self.selection.iter().flat_map(|&r| self.timeline.with_links(r)).collect();
        refs.sort_by_key(|r| (r.kind == Kind::Audio, r.track, r.start));
        refs.dedup();
        refs
    }

    /// Put the selected clips on a timeline of their own, and a clip showing that in their place.
    pub(super) fn new_compound(&mut self) {
        let refs = self.picked();
        let clips = self.timeline.copy(&self.selection);
        let (Some(a), Some(len)) = (refs.iter().map(|r| r.start).min(), clips.iter().map(|c| c.2.end()).max()) else {
            return self.status = "Select the clips to put in a compound clip".into();
        };
        let (mut tl, format) = (self.timeline.clone(), self.canvas());
        let fps = self.fps();
        tl.remove(&refs);
        let mut inner = Timeline { video: Vec::new(), audio: Vec::new(), next_link: tl.next_link, format: format.map(|[width, height]| Format { width, height, fps: (fps.0 as u32, fps.1 as u32) }), fill: tl.fill, ..Timeline::default() };
        let mut spots = Vec::new();
        for kind in [Kind::Video, Kind::Audio] {
            let mut used: Vec<usize> = clips.iter().filter(|c| c.0 == kind).map(|c| c.1).collect();
            used.dedup();
            if used.is_empty() {
                inner.tracks_mut(kind).push(Track::default());
                continue;
            }
            // Where they were, if nothing between them is in the way; but clips of several tracks don't all go through one's fader.
            let solo = used.iter().any(|&t| tl.tracks(kind)[t].solo);
            let plain = Track { solo, ..Track::default() };
            let free = |t: &usize| !tl.is_subtitles(kind, *t) && !tl.tracks(kind)[*t].clips.iter().any(|c| c.start < a + len && c.end() > a);
            let fits = |t: &usize| tl.tracks(kind)[*t].setup() == plain;
            let above = tl.free_track(kind, a, a + len);
            let mut spot = used.iter().copied().find(|t| free(t) && (used.len() == 1 || fits(t)));
            spot = spot.or_else(|| (above?..tl.under_subtitles(kind)).find(|t| !tl.tracks(kind)[*t].locked && fits(t)));
            if spot.is_none() && tl.tracks(kind).len() < 16 {
                let t = tl.add_track(kind);
                tl.tracks_mut(kind)[t].solo = solo;
                spot = Some(t);
            }
            let Some(spot) = spot else {
                return self.status = "There's no free track for a compound clip here".into();
            };
            for &t in &used {
                let (from, mine) = (&self.timeline.tracks(kind)[t], clips.iter().filter(|c| c.0 == kind && c.1 == t).map(|c| c.2.clone()).collect());
                inner.tracks_mut(kind).push(if t == spot && from.subtitle.is_none() {
                    // The new clip still goes through this one's fader and effects.
                    Track { clips: mine, name: from.name.clone(), color: from.color, height: from.height, ..Track::default() }
                } else {
                    Track { clips: mine, solo: false, locked: false, no_auto: false, ..from.clone() }
                });
            }
            spots.push((kind, spot));
        }
        let id = 1 + self.timelines.iter().map(|t| t.id).chain(self.media.iter().filter_map(|m| nest::id(&m.path))).max().unwrap_or(0);
        let name = self.unique_timeline_name("Compound Clip");
        let info = Info { width: 0, height: 0, fps: (fps.0 as u32, fps.1 as u32), duration: len, has_audio: false, still: false };
        self.media.push(Media { path: nest::path(id), name: name.clone(), bin: 0, info, meta: Default::default(), thumb: None, thumb_px: None, offline: false });
        self.timelines.push(NamedTimeline { timeline: inner, id, ..NamedTimeline::new(&name, self.bin.min(self.bins.len() - 1)) });
        self.tl_undo.push(Default::default());
        let link = if spots.len() > 1 { tl.new_link() } else { 0 };
        let new = Clip { media: self.media.len() - 1, start: a, src_in: 0, src_out: len, link, ..Clip::default() };
        let selection = spots.into_iter().map(|(kind, t)| tl.place(kind, t, new.clone())).collect();
        let before = std::mem::replace(&mut self.timeline, tl);
        self.refresh_nests();
        self.commit(before);
        self.selection = selection;
        self.timeline.solo.0 = false;
        self.status = format!("Made {name}; double-click it to open it");
    }

    /// Open the timeline of the selected compound clip, at what the playhead shows of it.
    pub(super) fn open_compound(&mut self) {
        let Some((r, id)) = self.selection.iter().find_map(|&r| Some((r, self.nest_of(r)?))) else {
            return self.status = "Select a compound clip first".into();
        };
        let (Some(c), t) = (self.timeline.get(r), self.timeline_mon.playhead) else { return };
        let at = (c.start <= t && t < c.end()).then(|| c.look_at(t).max(0));
        self.go_to = self.timelines.iter().position(|x| x.id == id).map(|i| (i, at));
    }

    /// Put what the selected compound clips show back in their place.
    pub(super) fn decompose(&mut self) {
        let mut refs = self.picked();
        refs.retain(|&r| self.nest_of(r).is_some());
        // From the top: tracks put in above one don't move those still to come.
        refs.sort_by_key(|r| Reverse(r.track));
        if refs.is_empty() {
            return self.status = "Select a compound clip first".into();
        }
        if refs.iter().any(|&r| self.timeline.get(r).is_some_and(|c| !c.rate.is_normal())) {
            return self.status = "Set its speed back to 100 % first".into();
        }
        let (before, fps, mut lost) = (self.timeline.clone(), self.fps(), false);
        let mut links: HashMap<(u64, usize, u64), u64> = HashMap::new();
        for (n, r) in refs.into_iter().enumerate() {
            let Some(i) = self.nest_of(r).and_then(|id| self.timelines.iter().position(|t| t.id == id)).filter(|&i| i != self.current_tl) else { continue };
            let Some(c) = self.timeline.take(r) else { continue };
            let outer = self.timeline.tracks(r.kind)[r.track].setup();
            let bare = Clip { media: c.media, start: c.start, src_in: c.src_in, src_out: c.src_out, link: c.link, color: c.color, cache: c.cache, disabled: c.disabled, ..Clip::default() };
            lost |= bare != c;
            let mut inner = self.timelines[i].timeline.clone();
            inner.all_tracks_mut().for_each(|t| (t.locked, t.no_auto) = (false, false)); // or they'd be left out
            let same_rate = inner.format.is_some_and(|f| (f.fps.0 as i64, f.fps.1 as i64) == (fps.0, fps.1));
            let clips = inner.copy_range(c.src_in, c.src_out);
            let mut at = r.track;
            for (track, from) in inner.tracks(r.kind).iter().enumerate() {
                let mut mine: Vec<Clip> = clips.iter().filter(|k| (k.0, k.1) == (r.kind, track)).map(|k| k.2.clone()).collect();
                if mine.is_empty() {
                    continue;
                }
                // They went through their own track, then through the one the compound clip is on.
                let mut like = from.setup();
                (like.solo, like.off) = (outer.solo, like.off || outer.off);
                if r.kind == Kind::Audio {
                    like.volume += inner.main_db + outer.volume;
                    like.pan = (like.pan + outer.pan).clamp(-1.0, 1.0);
                    like.off |= inner.main_off || !from.solo && inner.audio.iter().any(|t| t.solo);
                    like.fx.extend(outer.fx.iter().cloned());
                    lost |= like.eq.is_some() && outer.eq.is_some(); // a track has only one
                    like.eq = like.eq.or(outer.eq.clone());
                }
                let tl = &mut self.timeline;
                let free = |t: &Track| !t.locked && t.subtitle.is_none() && !t.clips.iter().any(|k| k.start < c.end() && k.end() > c.start);
                if !tl.tracks(r.kind).get(at).is_some_and(|t| free(t) && t.setup() == like) {
                    // Above it, or clips of its own track still to come would move.
                    at = if like.subtitle.is_some() || r.kind == Kind::Audio { tl.tracks(r.kind).len() } else { at.max(r.track + 1).min(tl.under_subtitles(r.kind)) };
                    tl.tracks_mut(r.kind).insert(at, Track { name: from.name.clone(), color: from.color, ..like });
                }
                for k in &mut mine {
                    k.start += c.start;
                    if !same_rate {
                        let end = fps.snap(k.end());
                        k.start = fps.snap(k.start);
                        k.src_out = k.src_in + end - k.start;
                    }
                    k.disabled |= c.disabled;
                    if k.link != 0 {
                        // Its picture and sound are one clip's halves again, however often it's shown.
                        k.link = *links.entry((c.link, if c.link == 0 { n } else { 0 }, k.link)).or_insert_with(|| tl.new_link());
                    }
                }
                mine.retain(|k| k.src_out > k.src_in);
                let clips = &mut tl.tracks_mut(r.kind)[at].clips;
                clips.extend(mine);
                clips.sort_by_key(|k| k.start);
                at += 1;
            }
        }
        // A half that came back without its other one isn't linked to anything.
        let all: Vec<u64> = self.timeline.video.iter().chain(&self.timeline.audio).flat_map(|t| &t.clips).map(|c| c.link).collect();
        let alone = |l: u64| links.values().any(|x| *x == l) && all.iter().filter(|x| **x == l).count() < 2;
        self.timeline.all_tracks_mut().flat_map(|t| &mut t.clips).filter(|c| c.link != 0 && alone(c.link)).for_each(|c| c.link = 0);
        self.commit(before);
        self.selection.clear();
        self.let_go();
        self.dest = [Some(0); 2];
        self.status = if lost { "Decomposed. The compound clip's own effects, colours and levels are gone; Undo brings them back" } else { "Decomposed" }.into();
    }

    /// New, Open and Decompose, for the Timeline menu and the clips' own.
    pub(super) fn compound_menu(&mut self, ui: &mut egui::Ui) {
        let made = self.selection.iter().any(|&r| self.nest_of(r).is_some());
        for (id, text, on, tip) in [
            ("new_compound", "New Compound Clip", !self.selection.is_empty(), "The selected clips become one clip, with a timeline of its own that can still be edited"),
            ("open_compound", "Open Compound Clip", made, "Edit what's in it. Every copy of it changes along"),
            ("decompose", "Decompose in Place", made, "The clips in it come back here"),
        ] {
            if (on || id == "new_compound") && ui.add_enabled(on, egui::Button::new(text).shortcut_text(self.keymap.label(id))).on_hover_text(tip).clicked() {
                self.run_action(id, &ui.ctx().clone());
                ui.close();
            }
        }
    }

    /// The timeline list with New/Duplicate/Rename/Delete, for the Timeline menu and the timeline header.
    pub(super) fn timelines_menu(&mut self, ui: &mut egui::Ui) {
        for i in 0..self.timelines.len() {
            if ui.add(egui::Button::new(&self.timelines[i].name).selected(i == self.current_tl)).clicked() {
                self.switch_timeline(i);
                ui.close();
            }
        }
        ui.separator();
        if ui.button("New Timeline…").clicked() {
            self.ask_new_timeline(Vec::new());
            ui.close();
        }
        let cur = self.current_tl;
        if ui.button("Duplicate Timeline").clicked() {
            self.duplicate_timeline(cur);
            ui.close();
        }
        if ui.button("Rename Timeline…").clicked() {
            self.ask_timeline(cur, false);
            ui.close();
        }
        if ui.button("Timeline Settings…").clicked() {
            self.ask_timeline(cur, true);
            ui.close();
        }
        if ui.add_enabled(self.timelines.len() > 1, egui::Button::new("Delete Timeline")).clicked() {
            self.ask_delete_timeline(cur);
            ui.close();
        }
    }
}
