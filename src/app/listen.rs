//! What listening to clips is good for: music that ducks under speech, markers on the beats of a song, and clips lined
//! up by their sound.

use eframe::egui;
use serde::{Deserialize, Serialize};

use super::cutting::Silence;
use super::sound::level_of;
use super::{App, Msg};
use crate::anim::{Curve, Interp, Key};
use crate::audio::{Source, mix};
use crate::mf::RATE;
use crate::monitor::Fps;
use crate::player::Seg;
use crate::timeline::{Clip, ClipRef, Kind, Marker, SEC, Timeline};

// ---- ducking -------------------------------------------------------------------------------------

/// The choices in Duck Under Other Sound.
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Duck {
    /// How much quieter (dB).
    pub by: f32,
    /// Other sound louder than this (dB) counts.
    pub db: f32,
    /// How long turning down and up again takes, and how short a pause stays down (seconds).
    pub down: f32,
    pub up: f32,
    pub pause: f32,
}

impl Default for Duck {
    fn default() -> Self {
        Self { by: 12.0, db: -35.0, down: 0.2, up: 0.6, pause: 0.8 }
    }
}

fn ticks(secs: f32) -> i64 {
    (secs.max(0.01) as f64 * SEC as f64) as i64
}

impl Duck {
    /// When any of `clips` (each with its waveform) is heard. Pauses too short to come up in between count as heard.
    fn spans(&self, clips: &[(&Clip, &[u8])], fps: Fps) -> Vec<(i64, i64)> {
        let quiet = Silence { db: self.db, min: 0.0, pad: 0.0, close: false };
        let mut all = Vec::new();
        for one in clips {
            let mut t = one.0.start;
            for (a, b) in quiet.find(std::slice::from_ref(one), fps) {
                if a > t {
                    all.push((t, a));
                }
                t = b;
            }
            if one.0.end() > t {
                all.push((t, one.0.end()));
            }
        }
        all.sort_unstable();
        // The way down to one must not begin before the way up from the last has ended.
        let pause = ticks(self.pause).max(ticks(self.down) + ticks(self.up) + 1);
        let mut out: Vec<(i64, i64)> = Vec::new();
        for (a, b) in all {
            match out.last_mut() {
                Some(l) if a - l.1 < pause => l.1 = l.1.max(b),
                _ => out.push((a, b)),
            }
        }
        out
    }

    /// The volume keys that turn `c` down during `spans`. Empty: nothing is heard near it.
    fn keys(&self, c: &Clip, spans: &[(i64, i64)]) -> Vec<Key> {
        let (down, up, base) = (ticks(self.down), ticks(self.up), level_of(c));
        let low = (base - self.by).max(-60.0);
        (spans.iter().filter(|s| s.0 - down < c.end() && s.1 + up > c.start))
            .flat_map(|&(a, b)| [(a - down, base), (a, low), (b, low), (b + up, base)])
            .map(|(t, v)| Key { t: t - c.start + c.src_in, v, interp: Interp::Linear, bend: [None; 2] })
            .collect()
    }
}

// ---- listening -----------------------------------------------------------------------------------

/// Steps a second in what `onsets` gives.
const STEPS: i64 = 100;

/// How much louder each 1/100 s gets, over three bands: hits and syllables, whatever the microphone or the level.
fn onsets(segs: Vec<Seg>, len: i64) -> Vec<f32> {
    const HOP: usize = (RATE / STEPS) as usize;
    let (mut source, mut decoders) = ([Source::new(segs, 0)], Vec::new());
    let (mut low, mut mid, mut sum, mut was) = (0f32, 0f32, [0f32; 3], None::<[f32; 3]>);
    let (mut out, mut n, mut left) = (Vec::new(), 0, len * RATE / SEC);
    while left > 0 {
        let k = left.min(RATE);
        for f in mix(&mut source, &mut decoders, k as usize).chunks_exact(4) {
            let x = (i16::from_le_bytes([f[0], f[1]]) as f32 + i16::from_le_bytes([f[2], f[3]]) as f32) / 2.0;
            low += (x - low) * 0.02; // under 150 Hz
            mid += (x - mid) * 0.26; // under 2.3 kHz
            for (s, v) in sum.iter_mut().zip([low, mid - low, x - mid]) {
                *s += v * v;
            }
            n += 1;
            if n == HOP {
                // Below about -70 dB counts as silence.
                let now = sum.map(|s| (s / HOP as f32 + 100.0).ln());
                out.push(was.map_or(0.0, |w| (0..3).map(|i| (now[i] - w[i]).max(0.0)).sum()));
                (was, sum, n) = (Some(now), [0.0; 3], 0);
            }
        }
        left -= k;
    }
    out
}

/// `v` around 0 with a spread of 1. None: nothing goes on in it.
fn level(v: &[f32]) -> Option<Vec<f32>> {
    let n = v.len().max(1) as f32;
    let mean = v.iter().sum::<f32>() / n;
    let spread = (v.iter().map(|x| (x - mean).powi(2)).sum::<f32>() / n).sqrt();
    (spread > 1e-3).then(|| v.iter().map(|x| (x - mean) / spread).collect())
}

/// The steps on which the beats of a piece of music fall (Ellis' dynamic programming: beats sit on hits, evenly spaced).
// shortcut: one tempo per clip, and it may count half or double time; follow the tempo if songs drift.
fn beats(hits: &[f32]) -> Vec<usize> {
    let Some(o) = level(hits).filter(|o| o.len() >= 4 * STEPS as usize) else { return Vec::new() };
    // The gap at which the hits repeat best, 60 to 200 a minute, with a liking for 120.
    let alike = |lag: usize| {
        let sum: f32 = o.iter().zip(&o[lag..]).map(|(a, b)| a * b).sum();
        sum / (o.len() - lag) as f32 * (-0.5 * ((lag as f32 / 50.0).log2() / 0.9).powi(2)).exp()
    };
    let p = (30..=100).max_by(|&a, &b| alike(a).total_cmp(&alike(b))).unwrap();
    let (mut score, mut from) = (o.clone(), vec![usize::MAX; o.len()]);
    for i in p / 2..o.len() {
        let best = (i.saturating_sub(2 * p)..=i - p / 2).map(|j| (score[j] - 100.0 * ((i - j) as f32 / p as f32).ln().powi(2), j)).max_by(|a, b| a.0.total_cmp(&b.0));
        if let Some((s, j)) = best.filter(|b| b.0 > 0.0) {
            score[i] += s;
            from[i] = j;
        }
    }
    let mut at = (0..o.len()).max_by(|&a, &b| score[a].total_cmp(&score[b])).unwrap();
    let mut out = vec![at];
    while from[at] != usize::MAX {
        at = from[at];
        out.push(at);
    }
    out.reverse();
    out
}

/// Fast Fourier transform in place; the length is a power of two.
fn fft(v: &mut [[f64; 2]]) {
    let n = v.len();
    let mut j = 0;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
        if i < j {
            v.swap(i, j);
        }
    }
    let mut len = 2;
    while len <= n {
        let turns: Vec<[f64; 2]> = (0..len / 2).map(|k| { let (s, c) = (-std::f64::consts::TAU * k as f64 / len as f64).sin_cos(); [c, s] }).collect();
        for part in v.chunks_mut(len) {
            let (a, b) = part.split_at_mut(len / 2);
            for ((a, b), w) in a.iter_mut().zip(b).zip(&turns) {
                let x = [b[0] * w[0] - b[1] * w[1], b[0] * w[1] + b[1] * w[0]];
                (*a, *b) = ([a[0] + x[0], a[1] + x[1]], [a[0] - x[0], a[1] - x[1]]);
            }
        }
        len *= 2;
    }
}

/// How many steps after `a` begins `b` does, going by what's heard in both. None: they don't sound alike anywhere.
fn shift(a: &[f32], b: &[f32]) -> Option<i64> {
    // No single hit counts for much: two clips that both begin with a jump out of silence aren't alike for that.
    let calm = |v: &[f32]| Some(level(v)?.into_iter().map(|x| x.min(5.0)).collect::<Vec<f32>>());
    let (a, b) = (calm(a)?, calm(b)?);
    let n = (a.len() + b.len()).next_power_of_two();
    let ready = |v: &[f32]| {
        let mut f: Vec<[f64; 2]> = v.iter().map(|x| [*x as f64, 0.0]).collect();
        f.resize(n, [0.0; 2]);
        fft(&mut f);
        f
    };
    // The correlation at every shift at once. (It comes out times n; a second forward transform turns it round.)
    let mut r: Vec<[f64; 2]> = ready(&a).iter().zip(&ready(&b)).map(|(x, y)| [x[0] * y[0] + x[1] * y[1], -(x[1] * y[0] - x[0] * y[1])]).collect();
    fft(&mut r);
    let (la, lb) = (a.len() as i64, b.len() as i64);
    // Sound with nothing in common gives about 1 however long both are; the same sound the root of the steps shared.
    (1 - lb..la)
        .filter_map(|k| {
            let both = (la.min(k + lb) - k.max(0)) as f64;
            (both >= 2.0 * STEPS as f64).then(|| (r[k.rem_euclid(n as i64) as usize][0] / n as f64 / both.sqrt(), k))
        })
        .max_by(|a, b| a.0.total_cmp(&b.0))
        .filter(|best| best.0 > 8.0)
        .map(|best| best.1)
}

/// Move clip `r` and its links by `dt` without covering anything: onto free tracks if its own have something there.
fn put(tl: &Timeline, r: ClipRef, dt: i64) -> Option<(Timeline, Vec<ClipRef>)> {
    let total = |t: &Timeline| t.video.iter().chain(&t.audio).flat_map(|t| &t.clips).map(Clip::len).sum::<i64>();
    let all = |t: &Timeline| t.video.iter().chain(&t.audio).map(|t| t.clips.len()).sum::<usize>();
    let go = |mut new: Timeline, dv, da| {
        let moved = new.move_clips(&[r], dt, dv, da);
        let there = moved.iter().any(|m| m.kind == r.kind && m.start == r.start + dt);
        (there && total(&new) == total(tl) && all(&new) == all(tl)).then_some((new, moved))
    };
    if let Some(done) = go(tl.clone(), 0, 0) {
        return Some(done);
    }
    let (mut new, group) = (tl.clone(), tl.linked(r));
    let mut up = |kind: Kind| {
        let own = || group.iter().filter(|x| x.kind == kind);
        let Some(first) = own().map(|x| x.track).min() else { return Some(0) };
        let (a, b) = (own().map(|x| x.start).min()?, own().filter_map(|x| Some(tl.get(*x)?.end())).max()?);
        let free = new.free_track(kind, a + dt, b + dt)?;
        let last = own().map(|x| x.track).max()? - first + free;
        while new.under_subtitles(kind) <= last {
            new.add_track(kind);
        }
        Some(free as isize - first as isize)
    };
    let (dv, da) = (up(Kind::Video)?, up(Kind::Audio)?);
    go(new, dv, da)
}

impl App {
    /// The waveforms of these clips. None: some are still being read (that's started here).
    fn heard_waves<'a>(&'a mut self, clips: &'a [Clip], ctx: &egui::Context) -> Option<Vec<(&'a Clip, &'a [u8])>> {
        for c in clips {
            super::read_wave(&mut self.waves, &self.tx, &self.media[c.media].path, ctx);
        }
        clips.iter().map(|c| Some((c, self.waves.get(&self.media[c.media].path).filter(|w| !w.is_empty())?.as_slice()))).collect()
    }

    /// The keys that duck `refs` under track `over` (None: under every track that has none of them).
    fn ducked(&mut self, refs: &[ClipRef], over: Option<usize>, ctx: &egui::Context) -> Option<Vec<(ClipRef, Vec<Key>)>> {
        let (d, fps) = (self.prefs.duck, self.fps());
        let music: Vec<(ClipRef, Clip)> = refs.iter().filter(|r| !self.timeline.audio[r.track].locked).filter_map(|&r| Some((r, self.timeline.get(r)?.clone()))).collect();
        let (a, b) = (music.iter().map(|m| m.1.start).min()? - ticks(d.up), music.iter().map(|m| m.1.end()).max()? + ticks(d.down));
        let others: Vec<Clip> = (self.timeline.audio.iter().enumerate())
            .filter(|(i, t)| !t.off && over.is_none_or(|o| o == *i) && !refs.iter().any(|r| r.track == *i))
            .flat_map(|(_, t)| &t.clips)
            .filter(|c| !c.disabled && c.rate.speed != 0.0 && c.start < b && c.end() > a && !self.media[c.media].offline)
            .cloned()
            .collect();
        let spans = d.spans(&self.heard_waves(&others, ctx)?, fps);
        Some(music.into_iter().map(|(r, c)| (r, d.keys(&c, &spans))).collect())
    }

    /// `seen`: the choices the last count was made for, and what it said.
    pub(super) fn duck_ui(&mut self, ui: &mut egui::Ui, refs: &[ClipRef], over: &mut Option<usize>, seen: &mut Option<(Duck, Option<usize>, String)>) {
        use super::settings::row;
        let names: Vec<(usize, String)> = (0..self.timeline.audio.len()).filter(|i| !refs.iter().any(|r| r.track == *i)).map(|i| (i, self.timeline.track_name(Kind::Audio, i))).collect();
        row(ui, "While", "Whose sound turns these clips down", |ui| {
            let name = names.iter().find(|n| Some(n.0) == *over).map_or("Any other track", |n| &n.1);
            egui::ComboBox::from_id_salt("duck-over").selected_text(format!("{name} is heard")).show_ui(ui, |ui| {
                ui.selectable_value(over, None, "Any other track");
                for (i, n) in &names {
                    ui.selectable_value(over, Some(*i), n);
                }
            })
        });
        let d = &mut self.prefs.duck;
        let secs = |v, most| egui::DragValue::new(v).speed(0.01).fixed_decimals(2).suffix(" s").range(0.05..=most);
        row(ui, "Turn down by", "", |ui| ui.add(egui::Slider::new(&mut d.by, 3.0..=40.0).step_by(1.0).suffix(" dB")));
        row(ui, "Louder than", "Other sound below this level doesn't count", |ui| ui.add(egui::Slider::new(&mut d.db, -50.0..=-10.0).step_by(1.0).suffix(" dB")));
        row(ui, "Fade down", "Ends just as the other sound begins", |ui| ui.add(secs(&mut d.down, 3.0)));
        row(ui, "Fade up", "", |ui| ui.add(secs(&mut d.up, 5.0)));
        row(ui, "Stay down for", "Pauses shorter than this don't bring it up again", |ui| ui.add(secs(&mut d.pause, 10.0)));
        ui.add_space(6.0);
        ui.weak("Made with volume keyframes you can change after. They take the place of the ones these clips have.");
        // Counting takes a while on long clips. How far down doesn't matter to it.
        let now = (Duck { by: 0.0, ..self.prefs.duck }, *over);
        if seen.as_ref().is_none_or(|s| (s.0, s.1) != now) {
            *seen = self.ducked(refs, *over, &ui.ctx().clone()).map(|found| {
                let text = match found.iter().map(|f| f.1.len() / 4).sum::<usize>() {
                    0 => "Nothing else is heard here with these settings".into(),
                    1 => "Turned down once".into(),
                    n => format!("Turned down {n} times"),
                };
                (now.0, now.1, text)
            });
        }
        match seen {
            Some(s) => _ = ui.strong(&s.2),
            None => {
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(300));
                ui.strong("Still reading the sound…");
            }
        }
    }

    pub(super) fn duck(&mut self, refs: &[ClipRef], over: Option<usize>, ctx: &egui::Context) {
        let Some(found) = self.ducked(refs, over, ctx) else { return self.status = "Still reading the sound; try again in a moment".into() };
        let (before, mut n) = (self.timeline.clone(), 0);
        for (r, keys) in found {
            if let Some(c) = self.timeline.get_mut(r).filter(|_| !keys.is_empty()) {
                c.volume_keys = Curve { keys };
                n += 1;
            }
        }
        self.status = if n == 0 { "Nothing else is heard here: no levels were changed" } else { "Ducked: the volume keyframes are on the clip" }.into();
        self.commit(before);
    }

    /// Only the clip's own sound: nothing that takes time to work out or smears what's heard.
    fn plain(&mut self, c: &Clip) -> Vec<Seg> {
        self.alone(&Clip { clean: None, sound_fx: None, eq: None, volume_keys: Curve::default(), ..c.clone() })
    }

    /// Put a marker on every beat of these clips, once a thread has listened to them.
    pub(super) fn mark_beats(&mut self, refs: &[ClipRef], ctx: &egui::Context) {
        let clips: Vec<(ClipRef, Clip)> = refs.iter().filter_map(|&r| Some((r, self.timeline.get(r)?.clone()))).filter(|c| c.1.rate.speed != 0.0).collect();
        let jobs: Vec<_> = clips.into_iter().map(|(r, c)| { let s = self.plain(&c); (r, c, s) }).collect();
        self.status = "Listening for the beat…".into();
        self.on_thread(ctx, move |tl| {
            let found = jobs.into_iter().map(|(r, c, segs)| {
                let at = beats(&onsets(segs, c.len())).into_iter().map(|i| c.start + i as i64 * SEC / STEPS).collect();
                (r, c, at)
            });
            Msg::Beats(tl, found.collect())
        });
    }

    /// Run `work` (which is told which timeline is open) on a thread that can decode, and send what it gives.
    pub(super) fn on_thread(&self, ctx: &egui::Context, work: impl FnOnce(usize) -> Msg + Send + 'static) {
        let (tx, tl, ctx) = (self.tx.clone(), self.current_tl, ctx.clone());
        std::thread::spawn(move || {
            let m = match crate::mf::init_thread() {
                Ok(_) => work(tl),
                Err(e) => Msg::Note(e.message()),
            };
            let _ = tx.send(m);
            ctx.request_repaint();
        });
    }

    pub(super) fn on_beats(&mut self, tl: usize, found: Vec<(ClipRef, Clip, Vec<i64>)>) {
        if tl != self.current_tl {
            return self.status = "Another timeline is open now: no markers were added".into();
        }
        let (before, fps, mut n) = (self.timeline.clone(), self.fps(), 0);
        let mut none = "No steady beat found";
        for (r, c, times) in found {
            if self.timeline.get(r) != Some(&c) {
                none = "The clip was changed meanwhile: no markers were added";
                continue;
            }
            if !times.is_empty() {
                none = "The beats are marked already";
            }
            for t in times.into_iter().map(|t| fps.snap(t + fps.time_of(1) / 2)).filter(|t| (c.start..c.end()).contains(t)) {
                if !self.timeline.markers.iter().any(|m| fps.frame_of(m.t) == fps.frame_of(t)) {
                    self.timeline.put_marker(Marker { t, len: 0, name: "Beat".into(), note: String::new(), color: 4 });
                    n += 1;
                }
            }
        }
        self.status = if n == 0 { none.into() } else { format!("{n} beats marked: clips snap to them") };
        self.commit(before);
    }

    /// Move clips so what's heard in all of them is heard at once. A clip with a picture stays where it is, or else the
    /// longest; a thread listens first.
    pub(super) fn line_up(&mut self, refs: &[ClipRef], ctx: &egui::Context) {
        let (mut clips, mut done) = (Vec::<(ClipRef, Clip, bool)>::new(), Vec::new());
        for &r in refs {
            let Some(c) = self.timeline.get(r).filter(|c| c.rate.speed != 0.0 && !c.disabled && !done.contains(&r)).cloned() else { continue };
            let Some(group) = self.whole_link(r) else { continue };
            clips.push((r, c, group.iter().any(|g| g.kind == Kind::Video)));
            done.extend(group);
        }
        if clips.len() < 2 {
            return self.status = "Select two or more clips with sound (none linked to a locked track)".into();
        }
        let one = clips.iter().filter(|c| c.2).count() == 1;
        let still = (0..clips.len()).max_by_key(|&i| (one && clips[i].2, clips[i].1.len())).unwrap();
        let first = clips.swap_remove(still);
        let stays = (first.0, first.1.clone(), self.plain(&first.1));
        let jobs: Vec<_> = clips.into_iter().map(|(r, c, _)| { let s = self.plain(&c); (r, c, s) }).collect();
        self.status = "Listening to line the clips up…".into();
        self.on_thread(ctx, move |tl| {
            let (r, c, segs) = stays;
            let a = onsets(segs, c.len());
            let found = jobs.into_iter().map(|(r, c, segs)| {
                let by = shift(&a, &onsets(segs, c.len())).map(|k| k * SEC / STEPS);
                (r, c, by)
            });
            Msg::LinedUp { tl, still: (r, c), found: found.collect() }
        });
    }

    pub(super) fn on_lined_up(&mut self, tl: usize, (still, own): (ClipRef, Clip), found: Vec<(ClipRef, Clip, Option<i64>)>) {
        if tl != self.current_tl || self.timeline.get(still) != Some(&own) {
            return self.status = "The timeline was changed meanwhile: no clips were moved".into();
        }
        let (before, fps, all) = (self.timeline.clone(), self.fps(), found.len());
        let mut picked = self.timeline.linked(still);
        let (mut n, mut alike) = (0, 0);
        for (r, c, by) in found {
            let Some(by) = by.filter(|_| self.timeline.get(r) == Some(&c)) else { continue };
            alike += 1;
            let dt = fps.snap(own.start + by + fps.time_of(1) / 2) - c.start;
            // What would lie before the timeline's start is cut off.
            let (mut tl, mut r) = (self.timeline.clone(), r);
            tl.solo.0 = false; // both halves are picked afterwards
            let over = -(tl.linked(r).iter().map(|x| x.start).min().unwrap_or(c.start) + dt);
            if over > 0 {
                r = tl.trim(r, true, c.start + over, |m| self.media[m].info.duration, fps.time_of(1));
                if r.start != c.start + over {
                    continue;
                }
            }
            if let Some((new, moved)) = put(&tl, r, dt) {
                self.timeline = new;
                picked.extend(moved);
                n += 1;
            }
        }
        self.status = match (n, alike) {
            (_, 0) => "No sound in common found: no clips were moved".into(),
            (n, _) if n == all => "Lined up by sound".into(),
            (n, a) if n == a => format!("{n} of {all} clips lined up; the others have no sound in common with the longest or the one with a picture"),
            _ => format!("{n} of {all} clips lined up; there was no room for the rest"),
        };
        if n > 0 {
            self.selection = picked;
        }
        self.commit(before);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn random(seed: &mut u32) -> f32 {
        *seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (*seed >> 8) as f32 / (1 << 24) as f32
    }

    #[test]
    fn music_ducks_under_speech_and_comes_up_again() {
        let fps = Fps(25, 1);
        let d = Duck { by: 10.0, down: 0.2, up: 0.4, pause: 0.5, ..Duck::default() };
        // Speech at 2 to 3, 3.3 to 4 (too close to come up between) and 8 to 9.
        let wave: Vec<u8> = (0..1200).map(|i| if [(200, 300), (330, 400), (800, 900)].iter().any(|r| (r.0..r.1).contains(&i)) { 200 } else { 0 }).collect();
        let voice = Clip { start: 0, src_out: 12 * SEC, ..Clip::default() };
        let spans = d.spans(&[(&voice, &wave)], fps);
        assert_eq!(spans, [(2 * SEC, 4 * SEC), (8 * SEC, 9 * SEC)]);
        let mut music = Clip { start: SEC, src_in: 5 * SEC, src_out: 25 * SEC, volume: -2.0, ..Clip::default() };
        for _ in 0..2 {
            // Doing it again gives the same.
            music.volume_keys = Curve { keys: d.keys(&music, &spans) };
            let at = |s: f64| music.volume_at(music.src_in + (s * SEC as f64) as i64 - music.start);
            assert_eq!(music.volume_keys.keys.len(), 8);
            assert!(music.volume_keys.keys.is_sorted_by(|a, b| a.t < b.t));
            for (s, db) in [(1.5, -2.0), (1.9, -7.0), (2.0, -12.0), (3.2, -12.0), (4.0, -12.0), (4.2, -7.0), (6.0, -2.0), (8.5, -12.0), (12.0, -2.0)] {
                assert!((at(s) - db).abs() < 0.1, "{s} s: {} dB", at(s));
            }
        }
        assert!(d.keys(&Clip { start: 20 * SEC, src_out: SEC, ..Clip::default() }, &spans).is_empty());
    }

    #[test]
    fn one_jump_out_of_silence_isnt_the_same_sound() {
        let mut seed = 5;
        let mut hum = |at: usize| -> Vec<f32> { (0..4500).map(|i| if i == at { 25.0 } else { 0.3 * random(&mut seed) }).collect() };
        let (a, b) = (hum(120), hum(700));
        assert_eq!(shift(&a, &b), None);
    }

    /// Bursts of noise on a camera's sound and, quieter, on a recorder that was started earlier: ducking, beats and lining
    /// up through the app, on real files.
    #[test]
    fn listening_works_end_to_end() {
        use crate::app::tests::Rig;
        let dir = std::env::temp_dir().join("rustcut-test").join("listen");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // 20 s of talk: bursts of uneven length; the recorder hears 1.234 s more before it, and has hiss.
        let (mut seed, rate) = (11, 48_000);
        let mut talk = vec![0.0f32; 20 * rate];
        let mut at = rate / 2;
        while at < 19 * rate {
            let len = (rate as f32 * (0.05 + 0.2 * random(&mut seed))) as usize;
            for i in 0..len {
                talk[at + i] = (random(&mut seed) - 0.5) * (1.0 - i as f32 / len as f32);
            }
            at += len + (rate as f32 * (0.05 + 0.4 * random(&mut seed))) as usize;
        }
        let early = (1.234 * rate as f64) as usize;
        let recorder: Vec<f32> = (0..early).map(|_| 0.0).chain(talk.iter().map(|v| v * 0.2)).map(|v| v + (random(&mut seed) - 0.5) * 0.004).collect();
        // A song at 120: a thump every half second.
        let song: Vec<f32> = (0..20 * rate).map(|i| { let t = (i % (rate / 2)) as f32 / rate as f32; (t * 60.0 * std::f32::consts::TAU).sin() * (-t * 18.0).exp() * 0.8 }).collect();
        let files = [("camera.wav", &talk), ("recorder.wav", &recorder), ("song.wav", &song)].map(|(n, v)| { let p = dir.join(n); crate::clean::tests::write_wav(&p, v, v); p });
        let mut r = Rig::new(&dir.join("library"));
        let ctx = r.ctx().clone();
        let wait = |r: &mut Rig, done: &dyn Fn(&App) -> bool| {
            let t0 = std::time::Instant::now();
            while !done(&r.app) {
                assert!(t0.elapsed().as_secs() < 20, "waited in vain: {}", r.app.status);
                r.step(vec![]);
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        };
        r.app.import(files.to_vec(), crate::app::Then::Append);
        wait(&mut r, &|a| a.timeline.audio[0].clips.len() == 3);
        r.app.page = crate::app::Page::Edit;
        let at = |r: &Rig, i: usize| ClipRef { kind: Kind::Audio, track: 0, start: r.app.timeline.audio[0].clips[i].start };
        let all: Vec<ClipRef> = (0..3).map(|i| at(&r, i)).collect();
        let before = r.app.timeline.clone();
        r.app.undo.clear();

        // The recorder is longer, so it stays, and the camera goes under it, on a track of its own.
        r.app.line_up(&all[..2], &ctx);
        wait(&mut r, &|a| !a.status.starts_with("Listening"));
        r.step(vec![]);
        let t = &r.app.timeline;
        assert_eq!((t.audio[0].clips.len(), t.audio[1].clips.len(), r.app.undo.len()), (2, 1, 1), "{}", r.app.status);
        let (cam, rec) = (&t.audio[1].clips[0], &t.audio[0].clips[0]);
        let by = (cam.start - rec.start) as f64 / SEC as f64;
        assert!((by - 1.234).abs() < 0.03 && cam.len() == before.audio[0].clips[0].len(), "{by}");
        assert_eq!(r.app.selection.len(), 2);
        r.app.undo();
        assert_eq!(r.app.timeline, before);
        // The song has nothing in common with them.
        r.app.line_up(&[all[0], all[2]], &ctx);
        wait(&mut r, &|a| !a.status.starts_with("Listening"));
        assert_eq!(r.app.timeline, before, "{}", r.app.status);

        r.app.mark_beats(&all[2..], &ctx);
        wait(&mut r, &|a| !a.status.starts_with("Listening"));
        let fps = r.app.fps();
        let song = r.app.timeline.get(all[2]).unwrap().clone();
        let off = |t: i64| { let k = (t - song.start) as f64 / SEC as f64 * 2.0; (k - k.round()).abs() / 2.0 };
        let marks = &r.app.timeline.markers;
        assert!((36..=41).contains(&marks.len()) && marks.iter().all(|m| off(m.t) < 0.05 && fps.snap(m.t) == m.t), "{}: {:?}", r.app.status, marks.iter().map(|m| off(m.t)).collect::<Vec<_>>());
        r.app.undo();
        assert_eq!(r.app.timeline, before);

        // The song under the talk, through the window.
        let moved = r.app.timeline.move_clips(&all[2..], -all[2].start, 0, 1)[0];
        assert_eq!(moved.track, 1);
        r.app.selection = vec![moved];
        r.app.dialog = Some(crate::app::Dialog::Duck(vec![moved], None, None));
        let t0 = std::time::Instant::now();
        while r.app.ducked(&[moved], None, &ctx).is_none() {
            assert!(t0.elapsed().as_secs() < 20, "never read");
            r.step(vec![]);
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        (0..3).for_each(|_| r.step(vec![]));
        r.click_text("Duck");
        let c = r.app.timeline.get(moved).unwrap();
        assert!(r.app.dialog.is_none() && !c.volume_keys.is_empty(), "{}", r.app.status);
        let heard = c.volume_at(c.src_in + 5 * SEC);
        assert!((heard + 12.0).abs() < 0.1, "{heard}");
    }

    #[test]
    fn beats_are_found() {
        for (bpm, seed) in [(120.0, 1), (97.0, 2), (140.0, 3)] {
            let mut seed = seed;
            let gap = 6000.0 / bpm;
            // Beats of uneven strength, half as strong ones between them, and noise.
            let mut v: Vec<f32> = (0..3000).map(|_| random(&mut seed) * 0.5).collect();
            for i in 0..(2990.0 / gap) as usize {
                v[(i as f32 * gap + 7.0) as usize] += 3.0 + 2.0 * random(&mut seed);
                v[((i as f32 + 0.5) * gap + 7.0) as usize] += 1.5;
            }
            let b = beats(&v);
            let good = b.iter().filter(|&&i| { let k = (i as f32 - 7.0) / gap; (k - k.round()).abs() * gap < 2.5 }).count();
            assert!((b.len() as f32 - 3000.0 / gap).abs() < 4.0 && good as f32 > 0.95 * b.len() as f32, "{bpm}: {good} of {} right", b.len());
        }
        assert!(beats(&[0.0; 1000]).is_empty() && beats(&[1.0; 50]).is_empty());
    }

    #[test]
    fn the_same_sound_is_found_wherever_it_is() {
        let mut seed = 5;
        let mut hits = |n: usize| -> Vec<f32> { (0..n).map(|_| random(&mut seed).powi(8) * 6.0).collect() };
        let (long, other) = (hits(6000), hits(4000));
        let noisy = |v: &[f32], add: &[f32]| v.iter().zip(add).map(|(a, b)| a * 0.4 + b * 0.4).collect::<Vec<_>>();
        assert_eq!(shift(&long, &noisy(&long[1234..2234], &other)), Some(1234));
        assert_eq!(shift(&long[1234..2234], &noisy(&long, &other)), Some(-1234));
        // It begins before the other and shares only its end.
        assert_eq!(shift(&long[500..3000], &noisy(&long[..1500], &other)), Some(-500));
        for (a, b) in [(0, 1000), (1000, 4000), (2000, 2300)] {
            assert_eq!(shift(&long, &other[a..b]), None, "nothing in common");
        }
        assert_eq!(shift(&long, &[0.0; 1000]), None);
    }
}
