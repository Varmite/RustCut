//! Subtitle tracks: a video track whose clips are captions. A caption's words are its clip's name; how they look is
//! the track's (`Track::subtitle`), so one change styles them all.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use eframe::egui;

use super::widgets::{dial, section_head};
use super::App;
use crate::comp::{Comp, Op};
use crate::srt::{self, Caption};
use crate::text::Text;
use crate::timeline::{Clip, ClipRef, Kind, Track};

/// How captions look at first.
pub fn style() -> Text {
    Text { text: String::new(), size: 0.05, center: [0.5, 0.88], outline: 0.0035, wrap: 0.9, ..Text::default() }
}

/// Styles and the compositions made with them, by the caption's words.
pub type Made = std::collections::HashMap<String, (Option<Arc<Text>>, Arc<Comp>)>;

impl App {
    /// What draws caption `c` (a clip of the open timeline). Remembered, so the render cache knows it again.
    pub(super) fn caption_comp(&self, c: &Clip) -> Arc<Comp> {
        let track = self.timeline.video.iter().find(|t| t.clips.as_ptr_range().contains(&(c as *const Clip)));
        let look = track.and_then(|t| t.subtitle.clone());
        let mut made = self.captions.borrow_mut();
        if let Some((_, comp)) = made.get(&c.name).filter(|m| match (&m.0, &look) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (a, b) => a.is_none() && b.is_none(),
        }) {
            return comp.clone();
        }
        if made.len() > 5000 {
            made.clear();
        }
        let text = Text { text: c.name.clone(), ..look.as_deref().cloned().unwrap_or_else(style) };
        let mut comp = Comp::new();
        comp.add_effect(Op::Text(text));
        let comp = Arc::new(comp);
        made.insert(c.name.clone(), (look, comp.clone()));
        comp
    }

    /// Copied captions go on subtitle tracks, in the order of those they came from; missing ones are added.
    pub(super) fn settle_captions(&mut self, clips: &mut crate::timeline::Clipboard) {
        let mut from: Vec<usize> = clips.iter().filter(|c| c.2.caption).map(|c| c.1).collect();
        from.dedup();
        if from.iter().all(|&t| self.timeline.is_subtitles(Kind::Video, t)) {
            return;
        }
        let tracks = &mut self.timeline.video;
        let mut to: Vec<usize> = (0..tracks.len()).filter(|&i| tracks[i].subtitle.is_some()).collect();
        while to.len() < from.len() {
            to.push(tracks.len());
            tracks.push(Track { subtitle: Some(Arc::new(style())), name: "Subtitles".into(), ..Track::default() });
        }
        for c in clips.iter_mut().filter(|c| c.2.caption) {
            c.1 = from.iter().position(|&t| t == c.1).map_or(c.1, |i| to[i]);
        }
    }

    pub(super) fn has_captions(&self) -> bool {
        self.timeline.video.iter().any(|t| t.subtitle.is_some() && !t.off && !t.clips.is_empty())
    }

    pub(super) fn add_subtitle_track(&mut self) {
        let before = self.timeline.clone();
        self.timeline.video.push(Track { subtitle: Some(Arc::new(style())), name: "Subtitles".into(), ..Track::default() });
        self.commit(before);
    }

    /// Lay an .srt file's captions on a track of their own, from the start of the timeline.
    pub(super) fn import_subtitles(&mut self, path: &Path) {
        let (all, bad) = match std::fs::read(path) {
            Ok(b) => srt::parse(&b),
            Err(e) => return self.status = format!("Couldn't read {}: {e}", path.display()),
        };
        if all.is_empty() {
            return self.status = format!("There are no captions in {}", path.display());
        }
        self.lay_captions(all, bad);
    }

    /// Lay captions, sorted by start, on a track of their own. `bad`: how many couldn't be read.
    pub(super) fn lay_captions(&mut self, all: Vec<Caption>, bad: usize) {
        let before = self.timeline.clone();
        let (fps, media) = (self.fps(), self.generator_media());
        let mut clips: Vec<Clip> = Vec::new();
        for c in all {
            let start = fps.snap(c.start);
            // Two within one frame: the words of both.
            if let Some(last) = clips.last_mut().filter(|l| l.start == start) {
                last.name = format!("{}\n{}", last.name, c.text);
                continue;
            }
            clips.push(Clip { media, start, src_out: (fps.snap(c.end) - start).max(fps.time_of(1)), name: c.text, caption: true, ..Clip::default() });
        }
        for i in 1..clips.len() {
            clips[i - 1].src_out = clips[i - 1].src_out.min(clips[i].start - clips[i - 1].start);
        }
        let n = clips.len();
        let tracks = &mut self.timeline.video;
        let track = tracks.iter().position(|t| t.subtitle.is_some() && t.clips.is_empty() && !t.locked).unwrap_or_else(|| {
            tracks.push(Track { subtitle: Some(Arc::new(style())), name: "Subtitles".into(), ..Track::default() });
            tracks.len() - 1
        });
        tracks[track].clips = clips;
        self.commit(before);
        self.status = format!("{n} captions imported{}", if bad > 0 { format!("; {bad} couldn't be read") } else { String::new() });
    }

    pub(super) fn pick_subtitles(&mut self) {
        if let Some(p) = rfd::FileDialog::new().add_filter("Subtitles", &["srt"]).pick_file() {
            self.import_subtitles(&p);
        }
    }

    pub(super) fn export_subtitles(&mut self) {
        let name = format!("{}.srt", super::deliver::clean_name(&self.timelines[self.current_tl].name));
        if let Some(p) = rfd::FileDialog::new().set_file_name(name).add_filter("Subtitles", &["srt"]).save_file() {
            let file = srt::write(&self.captions_in(0, self.timeline.duration()));
            self.status = std::fs::write(&p, file).map_or_else(|e| format!("Couldn't write the subtitles: {e}"), |_| format!("Saved {}", p.display()));
        }
    }

    /// The captions shown in `a..b`, counted from `a`.
    pub(super) fn captions_in(&self, a: i64, b: i64) -> Vec<Caption> {
        let clips = self.timeline.video.iter().filter(|t| t.subtitle.is_some() && !t.off).flat_map(|t| &t.clips);
        let shown = clips.filter(|c| c.caption && !c.disabled && c.start < b && c.end() > a && !c.name.trim().is_empty());
        let mut all: Vec<Caption> = shown.map(|c| Caption { start: c.start.max(a) - a, end: c.end().min(b) - a, text: c.name.clone() }).collect();
        all.sort_by_key(|c| c.start);
        all
    }

    /// An empty caption at the playhead, up to three seconds long, ready to be typed.
    pub(super) fn add_caption(&mut self, track: usize) {
        let (fps, media) = (self.fps(), self.generator_media());
        let at = fps.snap(self.timeline_mon.playhead);
        let t = &self.timeline.video[track];
        if t.locked || t.clips.iter().any(|c| c.start <= at && at < c.end()) {
            return self.status = if t.locked { "That track is locked" } else { "There's a caption at the playhead already" }.into();
        }
        let next = t.clips.iter().map(|c| c.start).filter(|&s| s > at).min().unwrap_or(i64::MAX);
        let len = fps.snap(3 * crate::timeline::SEC).min(next - at);
        let before = self.timeline.clone();
        self.timeline.solo.0 = false;
        self.selection = vec![self.timeline.place(Kind::Video, track, Clip { media, start: at, src_out: len, name: "Subtitle".into(), caption: true, ..Clip::default() })];
        (self.cut_sel, self.panels.inspector_tab) = (None, 0);
        self.commit(before);
    }

    /// The inspector for a caption: its words, and the look of its whole track.
    pub(super) fn caption_ui(&mut self, ui: &mut egui::Ui, r: ClipRef) {
        let locked = self.timeline.video[r.track].locked;
        let Some(c) = self.timeline.get(r) else { return };
        let (old, look) = (c.name.clone(), self.timeline.video[r.track].subtitle.clone());
        let mut text = old.clone();
        ui.add_space(4.0);
        ui.add_enabled(!locked, egui::TextEdit::multiline(&mut text).desired_rows(3).desired_width(f32::INFINITY));
        ui.horizontal(|ui| {
            let clips = &self.timeline.video[r.track].clips;
            let i = clips.iter().position(|c| c.start == r.start).unwrap_or(0);
            let mut go = None;
            for (label, to) in [("Previous", i.checked_sub(1)), ("Next", Some(i + 1).filter(|&n| n < clips.len()))] {
                if ui.add_enabled(to.is_some(), egui::Button::new(label)).clicked() {
                    go = to.map(|n| clips[n].start);
                }
            }
            ui.weak(format!("{} of {}", i + 1, clips.len()));
            if let Some(start) = go {
                self.selection = vec![ClipRef { start, ..r }];
                let audio = self.audio.clone();
                self.timeline_mon.seek(&audio, start);
            }
        });
        let mut new = look.as_deref().cloned();
        if let Some(t) = new.as_mut() {
            if section_head(ui, "Track Style", "The usual look again") {
                *t = style();
            }
            ui.weak("For every caption on this track");
            ui.add_enabled_ui(!locked, |ui| {
                super::compose::text_style_ui(ui, t);
                let (d, [x, y]) = (style(), &mut t.center);
                for (name, v, range, d) in [
                    ("Size", &mut t.size, 0.02..=0.2, d.size),
                    ("Position X", x, 0.0..=1.0, d.center[0]),
                    ("Position Y", y, 0.0..=1.0, d.center[1]),
                    ("Line width", &mut t.wrap, 0.2..=1.0, d.wrap),
                    ("Line spacing", &mut t.leading, 0.8..=2.0, d.leading),
                    ("Outline", &mut t.outline, 0.0..=0.02, d.outline),
                    ("Shadow", &mut t.shadow, 0.0..=0.05, d.shadow),
                    ("Box padding", &mut t.padding, 0.0..=0.1, d.padding),
                ] {
                    dial(ui, name, v, range, false, d);
                }
            });
        } else {
            ui.weak("Its look comes from a subtitle track: move it back onto one to change that.");
        }
        if text != old || new.as_ref() != look.as_deref() {
            self.look_before.get_or_insert_with(|| self.timeline.clone()); // one undo step per drag
            self.timeline.video[r.track].subtitle = new.map(Arc::new);
            if let Some(c) = self.timeline.get_mut(r) {
                c.name = text;
            }
        }
    }
}

/// Write a render's captions beside it, never over another file. Returns what to tell the user.
pub(super) fn write_beside(out: &Path, srt: &str) -> String {
    let same = |p: &PathBuf| !p.exists() || std::fs::read(p).is_ok_and(|b| b == srt.as_bytes());
    let name = out.file_stem().unwrap_or_default().to_string_lossy();
    let more = (2..).map(|n| out.with_file_name(format!("{name} ({n}).srt")));
    let path = std::iter::once(out.with_file_name(format!("{name}.srt"))).chain(more).find(same).unwrap();
    match std::fs::write(&path, srt) {
        Ok(()) => format!("Subtitles in {}", path.file_name().unwrap_or_default().to_string_lossy()),
        Err(e) => format!("Couldn't write the subtitles: {e}"),
    }
}
