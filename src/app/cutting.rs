//! Cuts the app makes by itself (at scene changes, around silence), Extend Edit, and typing a time to go to.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use eframe::egui::{self, RichText};
use serde::{Deserialize, Serialize};

use super::effects::CutRef;
use super::{App, Msg, Tool, WAVE_RATE};
use crate::decode::{Decoder, VIDEO, VideoOut, is_generator};
use crate::monitor::Fps;
use crate::timeline::{Clip, ClipRef, Kind, SEC, Timeline};

// ---- scene cuts ----------------------------------------------------------------------------------

/// Looking for scene cuts: the flag that stops it, and how far it is (percent).
pub struct Scenes {
    stop: Arc<AtomicBool>,
    percent: Arc<AtomicU32>,
}

/// Which of these pictures begin a new scene, going by how much each differs from the one before (0..255; the first is
/// never one). A cut stands out from what happens around it: fast movement and flashes change several frames in a row.
fn scene_starts(change: &[f32]) -> Vec<usize> {
    (1..change.len())
        .filter(|&i| {
            let near = (i.saturating_sub(2).max(1)..(i + 3).min(change.len())).filter(|&j| j != i);
            change[i] > 12.0 && near.map(|j| change[j]).fold(0.0, f32::max) * 2.5 < change[i]
        })
        .collect()
}

/// When new scenes begin in `a..b` of a file.
fn find_scenes(path: &std::path::Path, gpu: Option<&crate::mf::Gpu>, (a, b): (i64, i64), stop: &AtomicBool, report: impl Fn(f32)) -> Result<Vec<i64>, String> {
    let fail = |e: windows::core::Error| e.message();
    let mut d = Decoder::open(path, gpu, VideoOut::Rgb { max_width: 160 }, false).map_err(fail)?;
    d.seek(a).map_err(fail)?;
    let (w, h) = (d.width as usize, d.height as usize);
    let (mut times, mut change, mut last) = (Vec::new(), Vec::new(), Vec::<f32>::new());
    while let Some(s) = d.read(VIDEO).map_err(fail)? {
        if s.time >= b || stop.load(Ordering::Relaxed) {
            break;
        }
        if s.time + s.duration <= a {
            continue; // a seek may land a little early
        }
        // Means of 8x8 pixels, so noise and fine detail that moves count for little.
        let px = d.to_rgba(&s).map_err(fail)?;
        let mut now = vec![0f32; (w / 8).max(1) * (h / 8).max(1) * 3];
        for y in 0..h / 8 * 8 {
            for x in 0..w / 8 * 8 {
                for c in 0..3 {
                    now[(y / 8 * (w / 8) + x / 8) * 3 + c] += px[(y * w + x) * 4 + c] as f32 / 64.0;
                }
            }
        }
        change.push(if last.is_empty() { 0.0 } else { now.iter().zip(&last).map(|(a, b)| (a - b).abs()).sum::<f32>() / now.len() as f32 });
        times.push(s.time);
        last = now;
        report((s.time - a) as f32 / (b - a).max(1) as f32);
    }
    Ok(scene_starts(&change).into_iter().map(|i| times[i]).collect())
}

/// Clips and when (in their file) new scenes begin in them.
pub type Found = Vec<(ClipRef, Clip, Vec<i64>)>;

// ---- silence -------------------------------------------------------------------------------------

/// The choices in Remove Silence.
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Silence {
    /// Quieter than this (dB) is silence.
    pub db: f32,
    /// Shorter pauses stay (seconds).
    pub min: f32,
    /// How much to leave beside what's heard (seconds).
    pub pad: f32,
    /// Close the gaps.
    pub close: bool,
}

impl Default for Silence {
    fn default() -> Self {
        Self { db: -35.0, min: 0.5, pad: 0.1, close: true }
    }
}

impl Silence {
    /// The timeline stretches in which none of `clips` (each with its waveform) is heard, on whole frames.
    pub(super) fn find(&self, clips: &[(&Clip, &[u8])], fps: Fps) -> Vec<(i64, i64)> {
        const STEP: i64 = SEC / WAVE_RATE;
        let (Some(start), Some(end)) = (clips.iter().map(|c| c.0.start).min(), clips.iter().map(|c| c.0.end()).max()) else { return Vec::new() };
        let heard = |t: i64| {
            clips.iter().filter(|(c, _)| c.start <= t && t < c.end()).any(|(c, wave)| {
                let own = c.src_in + t - c.start;
                let peak = wave.get((c.rate.file(own).max(0) / STEP) as usize).copied().unwrap_or(0) as f32 / 255.0;
                peak * 10f32.powf(c.volume_at(own) / 20.0) >= 10f32.powf(self.db / 20.0)
            })
        };
        let (min, pad) = ((self.min as f64 * SEC as f64) as i64, (self.pad as f64 * SEC as f64) as i64);
        let (mut out, mut from) = (Vec::new(), None);
        let mut t = start;
        while t <= end {
            if t < end && !heard(t) {
                from.get_or_insert(t);
            } else if let Some(a) = from.take()
                && t - a >= min
            {
                // The clip's own ends need no room beside them.
                let a = if a == start { a } else { fps.snap(a + pad + fps.time_of(1) - 1) };
                let b = if t == end { end } else { fps.snap(t - pad) };
                if b > a {
                    out.push((a, b));
                }
            }
            t = if t < end { (t + STEP).min(end) } else { end + 1 };
        }
        out
    }

    pub(super) fn ui(&mut self, ui: &mut egui::Ui) {
        use super::settings::row;
        let secs = |v| egui::DragValue::new(v).speed(0.01).fixed_decimals(2).suffix(" s");
        row(ui, "Quieter than", "Everything below this level counts as silence", |ui| ui.add(egui::Slider::new(&mut self.db, -45.0..=-10.0).step_by(1.0).suffix(" dB")));
        row(ui, "For at least", "Shorter pauses stay", |ui| ui.add(secs(&mut self.min).range(0.1..=10.0)));
        row(ui, "Leave beside speech", "A little silence before and after what's heard, so words aren't cut off", |ui| ui.add(secs(&mut self.pad).range(0.0..=2.0)));
        row(ui, "Close the gaps", "Everything after moves up. Off: the silence is cut out and leaves gaps", |ui| ui.checkbox(&mut self.close, ""));
    }
}

/// Take `a..b` out of the clip at `r` and those linked to it.
fn cut_out(tl: &mut Timeline, r: ClipRef, (a, b): (i64, i64), close: bool) {
    let all = tl.linked(r);
    let spans: Vec<(ClipRef, i64, i64)> = all.iter().filter_map(|&r| tl.get(r).map(|c| (r, c.start.max(a), c.end().min(b)))).filter(|s| s.1 < s.2).collect();
    tl.split_clips(all, b);
    tl.split_clips(spans.iter().map(|s| s.0).collect(), a);
    let pieces: Vec<ClipRef> = spans.iter().map(|&(r, a, _)| ClipRef { start: a, ..r }).collect();
    if close { tl.ripple_delete(&pieces) } else { tl.remove(&pieces); }
}

impl Fps {
    /// What someone typed as a time: `1:02:03:04`, `10204` or `1 2 4` from hours down to frames, or `+12`, `-1:00`
    /// from `now`. None if it isn't one.
    pub fn parse(self, text: &str, now: i64) -> Option<i64> {
        let text = text.trim();
        let (sign, digits) = match text.chars().next()? {
            '+' => (1, &text[1..]),
            '-' => (-1, &text[1..]),
            _ => (0, text),
        };
        let parts: Vec<i64> = if digits.chars().all(|c| c.is_ascii_digit()) {
            // Without signs between them, two digits each, counted from the right.
            digits.as_bytes().rchunks(2).rev().map(|p| std::str::from_utf8(p).ok()?.parse().ok()).collect::<Option<_>>()?
        } else {
            digits.split([':', ';', '.', ',', ' ']).map(|p| if p.is_empty() { Some(0) } else { p.parse().ok().filter(|n| (0..1_000_000).contains(n)) }).collect::<Option<_>>()?
        };
        if parts.is_empty() || parts.len() > 4 {
            return None;
        }
        let frames: i64 = parts.iter().rev().zip([1, self.whole(), self.whole() * 60, self.whole() * 3600]).map(|(n, k)| n * k).sum();
        Some(self.time_of(if sign == 0 { frames } else { self.frame_of(now) + sign * frames }.max(0)))
    }
}

/// Which side of an edit is trimmed: both (the cut rolls), the clip before it, or the one after it.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Side {
    Both,
    Left,
    Right,
}

impl App {
    /// Cut these clips where their picture changes to another scene (or stop looking for that).
    pub(super) fn split_at_scenes(&mut self, refs: &[ClipRef], ctx: &egui::Context) {
        if let Some(s) = self.scenes.take() {
            s.stop.store(true, Ordering::Relaxed);
            return self.status = "Stopped: nothing was cut".into();
        }
        let jobs: Vec<_> = (refs.iter().filter(|r| r.kind == Kind::Video && !self.timeline.video[r.track].locked))
            .filter_map(|&r| self.timeline.get(r).filter(|c| self.has_scenes(c)).map(|c| (r, c.clone(), self.media[c.media].path.clone())))
            .collect();
        if jobs.is_empty() {
            return;
        }
        let job = Scenes { stop: Default::default(), percent: Default::default() };
        let (stop, percent, tx, tl, ctx) = (job.stop.clone(), job.percent.clone(), self.tx.clone(), self.current_tl, ctx.clone());
        self.scenes = Some(job);
        std::thread::spawn(move || {
            let gpu = crate::mf::init_thread().ok().and_then(|_| crate::mf::Gpu::new().ok());
            let n = jobs.len() as f32;
            let one = |(i, (r, c, path)): (usize, (ClipRef, Clip, std::path::PathBuf))| {
                let times = find_scenes(&path, gpu.as_ref(), c.file_range(), &stop, |p| percent.store(((i as f32 + p) / n * 100.0) as u32, Ordering::Relaxed))?;
                Ok((r, c, times))
            };
            let found = jobs.into_iter().enumerate().map(one).collect::<Result<Found, String>>();
            if !stop.load(Ordering::Relaxed) {
                let _ = tx.send(Msg::Scenes(tl, found));
            }
            ctx.request_repaint();
        });
    }

    /// Whether a clip's picture can have scene cuts: photos, titles and held frames can't.
    pub(super) fn has_scenes(&self, c: &Clip) -> bool {
        let m = &self.media[c.media];
        !c.adjust && c.rate.speed != 0.0 && !m.info.still && m.info.has_video() && !is_generator(&m.path)
    }

    /// How far looking for scene cuts is, in the status line.
    pub(super) fn show_scenes(&mut self, ctx: &egui::Context) {
        if let Some(s) = &self.scenes {
            self.status = format!("Looking for scene cuts… {}%", s.percent.load(Ordering::Relaxed));
            ctx.request_repaint_after(std::time::Duration::from_millis(200));
        }
    }

    pub(super) fn on_scenes(&mut self, tl: usize, found: Result<Found, String>) {
        self.scenes = None;
        let found = match found {
            Ok(f) if tl == self.current_tl => f,
            Ok(_) => return self.status = "Another timeline is open now: nothing was cut".into(),
            Err(e) => return self.status = format!("Couldn't look for scene cuts: {e}"),
        };
        let (before, fps, mut n) = (self.timeline.clone(), self.fps(), 0);
        self.timeline.solo.0 = false;
        for (r, c, times) in found {
            if self.timeline.get(r) != Some(&c) {
                continue; // changed in the meantime
            }
            // A clip playing backwards shows the old scene from there on, so the cut is at the same moment.
            let mut cuts: Vec<i64> = times.into_iter().map(|t| fps.snap(c.when(t) + fps.time_of(1) / 2)).collect();
            cuts.sort_unstable();
            cuts.dedup();
            // From the last one back, so what's left of the clip keeps its place.
            n += cuts.into_iter().rev().filter(|&t| self.timeline.split(r, t)).count();
        }
        self.commit(before);
        self.status = match n {
            0 => "No scene cuts found".into(),
            1 => "Cut at 1 new scene".into(),
            _ => format!("Cut at {n} new scenes"),
        };
    }

    /// A clip and those linked to it. None if one of them is on a locked track: changing the rest would put them out of step.
    pub(super) fn whole_link(&self, r: ClipRef) -> Option<Vec<ClipRef>> {
        let (c, group) = (self.timeline.get(r)?, self.timeline.linked(r));
        let partners = self.timeline.video.iter().chain(&self.timeline.audio).flat_map(|t| &t.clips).filter(|o| o.link == c.link).count();
        (!group.is_empty() && (c.link == 0 || partners == group.len())).then_some(group)
    }

    /// The silent stretches of the audio clips in `refs`, each with one of the clips to cut (the rest are linked to it).
    /// None: the sound is still being read.
    pub(super) fn silent(&self, refs: &[ClipRef]) -> Option<Vec<(ClipRef, Vec<(i64, i64)>)>> {
        let (mut out, mut done) = (Vec::new(), Vec::new());
        for &r in refs {
            let Some(group) = self.whole_link(r).filter(|_| !done.contains(&r)) else { continue };
            let sounds: Vec<&Clip> = group.iter().filter(|r| r.kind == Kind::Audio).filter_map(|&r| self.timeline.get(r)).filter(|c| c.rate.speed != 0.0 && !c.disabled).collect();
            // A missing file isn't silence.
            if group.iter().filter_map(|&r| self.timeline.get(r)).any(|c| self.media[c.media].offline) {
                done.extend(group);
                continue;
            }
            done.extend(group);
            let clips = sounds.iter().map(|c| Some((*c, self.waves.get(&self.media[c.media].path).filter(|w| !w.is_empty())?.as_slice()))).collect::<Option<Vec<_>>>()?;
            out.push((r, self.prefs.silence.find(&clips, self.fps())));
        }
        Some(out)
    }

    /// Remove Silence's settings and what they find.
    pub(super) fn silence_ui(&mut self, ui: &mut egui::Ui, refs: &[ClipRef]) {
        self.prefs.silence.ui(ui);
        ui.add_space(6.0);
        let text = match self.silent(refs) {
            None => {
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(300));
                "Still reading the sound…".into()
            }
            Some(found) => {
                let all: Vec<&(i64, i64)> = found.iter().flat_map(|f| &f.1).collect();
                let secs = all.iter().map(|s| s.1 - s.0).sum::<i64>() as f64 / SEC as f64;
                if all.is_empty() { "No silence found with these settings".into() } else { format!("Silent parts: {}, together {secs:.1} s", all.len()) }
            }
        };
        ui.label(RichText::new(text).strong());
    }

    /// Cut the silence out of these audio clips and what's linked to them, as one undo step.
    pub(super) fn remove_silence(&mut self, refs: &[ClipRef]) {
        let Some(mut found) = self.silent(refs) else { return self.status = "Still reading the sound; try again in a moment".into() };
        let (before, close) = (self.timeline.clone(), self.prefs.silence.close);
        self.timeline.solo.0 = false;
        // From the last one back: closing a gap moves what comes after it.
        found.sort_by_key(|f| std::cmp::Reverse(f.0.start));
        let mut n = 0;
        for (r, parts) in &found {
            for &part in parts.iter().rev() {
                cut_out(&mut self.timeline, *r, part, close);
                n += 1;
            }
        }
        self.selection.clear();
        self.commit(before);
        self.status = match n {
            0 => "No silence found".into(),
            1 => "1 silent part removed".into(),
            _ => format!("{n} silent parts removed"),
        };
    }

    /// The edit nearest `t`, of the selected clips if any.
    fn nearest_edit(&self, t: i64) -> Option<CutRef> {
        let away = |&(r, end): &CutRef| self.timeline.get(r).map_or(i64::MAX, |c| (if end { c.end() } else { c.start } - t).abs());
        // The Sound page shows no picture tracks.
        [Kind::Video, Kind::Audio].into_iter().filter(|&k| k == Kind::Audio || self.page != super::Page::Sound).filter_map(|k| self.nearest_edge(k, t)).min_by_key(away)
    }

    /// The picked edit, while it's still there on an unlocked track and nothing else is selected.
    pub fn edit_point(&self) -> Option<(CutRef, Side)> {
        let seen = |r: ClipRef| self.page != super::Page::Sound || self.timeline.with_links(r).iter().any(|x| x.kind == Kind::Audio);
        self.edit_point.filter(|&((r, end), _)| self.selection.is_empty() && self.cut_sel.is_none() && self.timeline.get(r).is_some() && !self.timeline.tracks(r.kind)[r.track].locked && self.edge(r, end) == (r, end) && seen(r))
    }

    /// Pick the edit nearest the playhead or, with `turn`, the next side of the one picked.
    pub(super) fn pick_edit(&mut self, turn: bool) {
        let next = match self.edit_point().filter(|_| turn) {
            Some((cut, Side::Both)) => Some((cut, Side::Left)),
            Some((cut, Side::Left)) => Some((cut, Side::Right)),
            Some((cut, Side::Right)) => Some((cut, Side::Both)),
            None => self.nearest_edit(self.fps().snap(self.timeline_mon.playhead)).map(|c| (c, Side::Both)),
        };
        let Some((cut, side)) = next else { return self.status = "Put a clip on the timeline first".into() };
        self.selection.clear();
        self.timeline.solo.0 = false;
        self.let_go();
        (self.pool_focus, self.source_focus) = (None, false);
        self.edit_point = Some((cut, side));
        self.status = match side {
            _ if self.before_cut(cut).is_none() => "Clip end picked",
            Side::Both => "Edit picked: both sides",
            Side::Left => "Edit picked: the clip before it",
            Side::Right => "Edit picked: the clip after it",
        }
        .into();
    }

    /// The clip that ends at a cut.
    pub(super) fn before_cut(&self, (r, end): CutRef) -> Option<ClipRef> {
        self.timeline.tracks(r.kind)[r.track].clips.iter().find(|c| !end && c.end() == r.start).map(|c| ClipRef { start: c.start, ..r })
    }

    /// Move an edit to `to`. One side alone ripples with the trim tool, as dragging it does.
    fn trim_edit(&mut self, (cut, side): (CutRef, Side), to: i64, ripple: bool) {
        let (before, frame, picked) = (self.timeline.clone(), self.fps().time_of(1), self.edit_point().is_some());
        let lens: Vec<i64> = self.media.iter().map(|m| m.info.duration).collect();
        let prev = self.before_cut(cut);
        let (who, left) = prev.filter(|_| side == Side::Left).map_or((cut.0, !cut.1), |p| (p, false));
        if side == Side::Both && prev.is_some() {
            self.timeline.roll(who, true, to, |m| lens[m], frame);
        } else if ripple {
            self.timeline.ripple_trim(&[who], left, to, |m| lens[m], frame);
        } else {
            self.timeline.trim(who, left, to, |m| lens[m], frame);
        }
        self.reselect(&before);
        if picked && let Some(now) = super::edit::moved_to(&before, &self.timeline, who) {
            self.edit_point = Some((self.edge(now, !left), side)); // where it is now, whether or not there's a gap beside it
        }
        if self.timeline == before {
            self.status = "Nothing to trim: the media ends there, or another clip is in the way".into();
        }
        self.commit(before);
    }

    /// Extend Edit: the picked edit, else the one nearest the playhead (of the selected clips, if any), moves to it.
    pub(super) fn extend_edit(&mut self) {
        let t = self.fps().snap(self.timeline_mon.playhead);
        let picked = self.edit_point();
        let Some(edit) = picked.or_else(|| self.nearest_edit(t).map(|c| (c, Side::Both))) else {
            return self.status = "Put a clip on the timeline first".into();
        };
        self.trim_edit(edit, t, picked.is_some() && self.tool == Tool::Trim);
    }

    /// Nudge the picked edit by whole frames.
    pub(super) fn nudge_edit(&mut self, edit: (CutRef, Side), frames: i64) {
        let (fps, (r, end)) = (self.fps(), edit.0);
        let Some(at) = self.timeline.get(r).map(|c| if end { c.end() } else { c.start }) else { return };
        // Before 0 only a ripple goes, giving back exactly what it took.
        let to = fps.frame_of(at) + frames;
        self.trim_edit(edit, fps.time_of(to.abs()) * to.signum(), self.tool == Tool::Trim);
    }

    /// How long `c` lasts, on whole frames. (`len` can be a tick short of a frame's time where rates don't divide.)
    pub(super) fn frames_long(&self, c: &Clip) -> i64 {
        let fps = self.fps();
        fps.time_of(fps.frame_of(c.end()) - fps.frame_of(c.start))
    }

    /// Change Clip Duration's field. Whether what's typed is a time.
    pub(super) fn duration_ui(&mut self, ui: &mut egui::Ui, text: &mut String) -> bool {
        let fps = self.fps();
        let now = self.selection.first().and_then(|&r| self.timeline.get(r)).map_or(0, |c| self.frames_long(c));
        ui.weak("Hours, minutes, seconds and frames: 5:00 is five seconds, 12 is twelve frames. +10 adds ten frames, -1:00 takes a second off.");
        ui.add_space(6.0);
        let to = fps.parse(text, now);
        ui.horizontal(|ui| {
            ui.add(egui::TextEdit::singleline(text).desired_width(120.0).hint_text(fps.timecode(now))).request_focus();
            ui.weak(match to {
                _ if text.is_empty() => String::new(),
                Some(t) => fps.timecode(t.max(fps.time_of(1))),
                None => "isn't a time".into(),
            });
        });
        ui.checkbox(&mut self.prefs.ripple_duration, "Move the clips after it").on_hover_text("Otherwise a clip that gets longer stops at the next one, and a shorter one leaves a gap");
        to.is_some()
    }

    /// Give every selected clip a length as typed ("+10" and "-1:00" count from its own), as one undo step.
    pub(super) fn change_duration(&mut self, text: &str) {
        let (before, fps) = (self.timeline.clone(), self.fps());
        let lens: Vec<i64> = self.media.iter().map(|m| m.info.duration).collect();
        // By where they start: the clips there, each with its end now and then.
        let (mut done, mut jobs) = (Vec::new(), std::collections::BTreeMap::<i64, Vec<(ClipRef, i64, i64)>>::new());
        for &r in &self.selection {
            let Some(c) = before.get(r).filter(|_| !done.contains(&r)) else { continue };
            done.extend(before.with_links(r));
            let Some(len) = fps.parse(text, self.frames_long(c)) else { return };
            let to = fps.time_of(fps.frame_of(c.start) + fps.frame_of(len).max(1));
            jobs.entry(c.start).or_default().push((r, c.end(), to));
        }
        let mut short = false;
        // The later ones first: the earlier ones move them.
        for clips in jobs.into_values().rev() {
            // Of clips over each other only the longest move what follows, and together, so it moves only once.
            let (end, to) = clips.iter().map(|c| (c.1, c.2)).max().unwrap();
            let (lead, rest): (Vec<&(ClipRef, i64, i64)>, Vec<_>) = clips.iter().partition(|c| self.prefs.ripple_duration && (c.1, c.2) == (end, to));
            if !lead.is_empty() {
                self.timeline.ripple_trim(&lead.iter().map(|c| c.0).collect::<Vec<_>>(), false, to, |m| lens[m], fps.time_of(1));
            }
            for &(r, _, to) in rest {
                self.timeline.trim(r, false, to, |m| lens[m], fps.time_of(1));
            }
            short |= clips.iter().any(|&(r, _, to)| self.timeline.get(r).is_some_and(|c| c.end() != to));
        }
        self.reselect(&before);
        self.status = if short { "Changed as far as the media or the next clip allows" } else { "Duration changed" }.into();
        self.commit(before);
    }

    /// A viewer's time: click it to type one to go to.
    pub(super) fn time_ui(&mut self, ui: &mut egui::Ui, source: bool, fps: Fps) {
        let now = if source { self.source_mon.playhead } else { self.timeline_mon.playhead };
        let time = fps.timecode(now);
        let Some(mut text) = self.time_entry.take_if(|e| e.0 == source).map(|e| e.1) else {
            let tip = "Click to type a time to go to: 1:02:03, or 10203 for the same. +10 goes on 10 frames, -1:00 back a second";
            if ui.add(egui::Label::new(RichText::new(time).strong()).selectable(false).sense(egui::Sense::click())).on_hover_text(tip).clicked() {
                self.time_entry = Some((source, String::new()));
            }
            return;
        };
        let r = ui.add(egui::TextEdit::singleline(&mut text).desired_width(84.0).hint_text(time));
        if !r.lost_focus() {
            if !r.has_focus() {
                r.request_focus();
            }
            self.time_entry = Some((source, text));
        } else if ui.input(|i| i.key_pressed(egui::Key::Enter)) && !text.trim().is_empty() {
            match fps.parse(&text, now) {
                Some(t) => {
                    let end = if source { self.source_program() } else { self.timeline_program() }.duration();
                    let audio = self.audio.clone();
                    if source { &mut self.source_mon } else { &mut self.timeline_mon }.seek(&audio, t.min(end));
                }
                None => self.status = format!("\"{text}\" isn't a time"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_times() {
        let f = Fps(25, 1);
        let at = |s: &str| f.parse(s, f.time_of(100)).map(|t| f.frame_of(t));
        assert_eq!(at("1:02:03:04"), Some(((3600 + 2 * 60 + 3) * 25) + 4));
        assert_eq!((at("01020304"), at("1020304"), at("1 2 3 4")), (at("1:02:03:04"), at("1:02:03:04"), at("1:02:03:04")));
        assert_eq!((at("5"), at("100"), at("2."), at("1:00:00")), (Some(5), Some(25), Some(50), Some(1500)));
        assert_eq!((at("+10"), at("-1:00"), at("-99:00"), at(" 7 ")), (Some(110), Some(75), Some(0), Some(7)));
        assert_eq!((at(""), at("+"), at("abc"), at("1:2:3:4:5"), at("-é"), at("1:-2"), at("99999999999999999999999")), (None, None, None, None, None, None, None));
    }

    #[test]
    fn a_scene_stands_out_from_movement_and_flashes() {
        let still = |v: &[f32]| scene_starts(v);
        assert_eq!(still(&[0.0, 1.0, 2.0, 60.0, 1.0, 1.0]), vec![3]);
        assert_eq!(still(&[0.0, 30.0, 32.0, 35.0, 31.0, 30.0]), Vec::<usize>::new(), "fast movement");
        assert_eq!(still(&[0.0, 1.0, 90.0, 88.0, 1.0, 1.0]), Vec::<usize>::new(), "a flash");
        assert_eq!(still(&[0.0, 1.0, 8.0, 1.0]), Vec::<usize>::new(), "too little to be another scene");
        assert_eq!(still(&[]), Vec::<usize>::new());
    }

    #[test]
    fn silence_is_found_with_room_beside_it() {
        let clip = Clip { start: SEC, src_in: 0, src_out: 10 * SEC, ..Clip::default() };
        // Heard at 2..4 s and 7..8 s of the file, with a 0.2 s pause in the first.
        let wave: Vec<u8> = (0..1000).map(|i| if (200..300).contains(&i) || (320..400).contains(&i) || (700..800).contains(&i) { 200 } else { 1 }).collect();
        let s = Silence { db: -30.0, min: 0.5, pad: 0.2, close: true };
        let f = Fps(25, 1);
        let secs = |v: Vec<(i64, i64)>| v.into_iter().map(|(a, b)| (a as f64 / SEC as f64, b as f64 / SEC as f64)).collect::<Vec<_>>();
        assert_eq!(secs(s.find(&[(&clip, &wave)], f)), vec![(1.0, 2.8), (5.2, 7.8), (9.2, 11.0)]);
        let loud = Clip { volume: 20.0, ..clip.clone() };
        assert_eq!(s.find(&[(&loud, &vec![2u8; 1000])], f).len(), 0, "the clip's own level counts");
        assert_eq!(secs(s.find(&[(&clip, &[1; 1000])], f)), vec![(1.0, 11.0)], "all of it");
        assert!(s.find(&[(&clip, &wave), (&clip, &[255; 1000])], f).is_empty(), "another microphone hears something");
        assert!(s.find(&[], f).is_empty());
    }
}
