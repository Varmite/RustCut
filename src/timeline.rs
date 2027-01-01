//! Multi-track timeline. Clips sit at free positions; clips on one track never overlap
//! (placing a clip overwrites whatever was under it). A video clip and its audio share a `link` id.
//! All times are Media Foundation units (100 ns ticks).

use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::afx::Eq;
use crate::clean::Clean;
use crate::anim::{Curve, Interp};
use crate::comp::{Blend, Comp, Op};
use crate::fx::Fx;
use crate::grade::Grade;

pub const SEC: i64 = 10_000_000;

/// How a clip plays its file. Everything about a clip (`src_in`, trims, volume keys) counts in the time it plays;
/// this says which moment of the file that is. Compositions, grades and tracks go by the file's own time.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Rate {
    /// Times normal speed. Negative: backwards. 0: one frame, held. With speed points its size is their average.
    pub speed: f64,
    /// The file's moment at 0: its end when playing backwards, the held frame when frozen.
    pub from: i64,
    /// Slow motion: mix the two frames around each moment instead of repeating them.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub blend: bool,
    /// Speed points: a played time and the speed there (0.1 to 8, whichever way it plays), in order. The speed changes
    /// evenly from one to the next and stays before the first and after the last. Empty: `speed` all along.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub points: Vec<(i64, f64)>,
    /// Go gently from point to point instead of evenly. Takes just as long.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ease: bool,
    /// The sound keeps its pitch. Else faster is higher and slower lower, as on tape. Files from before this had no
    /// choice: theirs was kept.
    #[serde(default = "kept_pitch")]
    pub keep_pitch: bool,
}

fn kept_pitch() -> bool {
    true
}

impl Default for Rate {
    fn default() -> Self {
        Self { speed: 1.0, from: 0, blend: false, points: Vec::new(), ease: false, keep_pitch: false }
    }
}

impl Rate {
    /// Goes through `points` (a moment of the file and the speed there; at least one) in a file `len` long.
    pub fn ramp(back: bool, len: i64, points: &[(i64, f64)], ease: bool, blend: bool) -> Rate {
        let mut way: Vec<(i64, f64)> = points.iter().map(|&(at, v)| (if back { len - at } else { at }, v.clamp(0.1, 8.0))).collect();
        way.sort_by_key(|p| p.0);
        way.dedup_by_key(|p| p.0);
        let (mut t, mut out) = (0.0, vec![(0, way[0].1)]);
        for w in way.windows(2) {
            t += (w[1].0 - w[0].0) as f64 * 2.0 / (w[0].1 + w[1].1);
            out.push((t.round() as i64, w[1].1));
        }
        let mut r = Rate { from: if back { len } else { 0 }, blend, points: out, ease, ..Rate::default() };
        // Played time 0 is the file's start, or its end.
        let zero = r.time(-way[0].0 as f64).round() as i64;
        r.points.iter_mut().for_each(|p| p.0 -= zero);
        // Rounded, so it reads back from a file as it was written.
        let average = ((len as f64 / r.time(len as f64).max(1.0)).clamp(0.1, 8.0) * 1e4).round() / 1e4;
        r.speed = if back { -average } else { average };
        r
    }

    pub fn is_normal(&self) -> bool {
        (self.speed, self.from) == (1.0, 0) && self.points.is_empty()
    }

    /// Forwards and slow somewhere: where there are moments between two frames.
    pub fn is_slow(&self) -> bool {
        self.speed > 0.0 && if self.points.is_empty() { self.speed < 1.0 } else { self.points.iter().any(|p| p.1 < 1.0) }
    }

    /// How fast it plays at `t`, whichever way.
    pub fn at(&self, t: i64) -> f64 {
        let p = &self.points;
        match p.partition_point(|p| p.0 <= t) {
            _ if p.is_empty() => self.speed.abs(),
            0 => p[0].1,
            i if i == p.len() => p[i - 1].1,
            i => {
                let (a, b) = (p[i - 1], p[i]);
                let s = (t - a.0) as f64 / (b.0 - a.0) as f64;
                a.1 + (b.1 - a.1) * if self.ease { s * s * (3.0 - 2.0 * s) } else { s }
            }
        }
    }

    /// How far it gets in the file from played time 0 to `t`, whichever way: the area under `at`.
    pub fn travel(&self, t: f64) -> f64 {
        let Some(&first) = self.points.first() else { return t * self.speed.abs() };
        let walk = |t: f64| {
            let (mut a, mut d) = (first, 0.0);
            if t > a.0 as f64 {
                for &b in &self.points[1..] {
                    let len = (b.0 - a.0) as f64;
                    if len <= 0.0 {
                        a = b;
                        continue;
                    }
                    let s = ((t - a.0 as f64) / len).min(1.0);
                    d += len * (a.1 * s + (b.1 - a.1) * if self.ease { s * s * s * (1.0 - s / 2.0) } else { s * s / 2.0 });
                    if s < 1.0 {
                        return d;
                    }
                    a = b;
                }
            }
            d + (t - a.0 as f64) * a.1
        };
        walk(t) - walk(0.0)
    }

    /// The played time at which `travel` is `d`.
    pub fn time(&self, d: f64) -> f64 {
        if self.points.is_empty() {
            return d / self.speed.abs();
        }
        // Speeds are 0.1 to 8, so it lies between these.
        let (mut lo, mut hi) = ((d / 8.0).min(d / 0.1), (d / 8.0).max(d / 0.1));
        for _ in 0..64 {
            let mid = (lo + hi) / 2.0;
            if self.travel(mid) < d { lo = mid } else { hi = mid }
        }
        hi
    }

    /// `file`, without the hair that playing backwards needs.
    pub fn edge(&self, t: i64) -> i64 {
        self.from + (self.travel(t as f64) * self.speed.signum()) as i64
    }

    /// The speed points by their moment in the file.
    pub fn file_points(&self) -> Vec<(i64, f64)> {
        self.points.iter().map(|&(t, v)| (self.edge(t), v)).collect()
    }

    /// The moment of the file shown at `t`.
    pub fn file(&self, t: i64) -> i64 {
        // Backwards a frame shows while the time runs down through it: a hair earlier is inside it.
        if self.is_normal() { t } else { self.edge(t) - if self.speed < 0.0 { SEC / 1000 } else { 0 } }
    }

    /// The time keyframes and masks go by at `t`: the file's, but a held frame can still be animated.
    pub fn look(&self, t: i64) -> i64 {
        if self.speed == 0.0 { t } else { self.file(t) }
    }

    /// When `look` is at `at`.
    pub fn when(&self, at: i64) -> i64 {
        if self.is_normal() || self.speed == 0.0 { at } else { self.time((at - self.from) as f64 * self.speed.signum()) as i64 - if self.speed < 0.0 { SEC / 500 } else { 0 } }
    }

    /// How much there is to play of a file `len` long.
    pub fn room(&self, len: i64) -> i64 {
        if self.is_normal() { len } else if self.speed == 0.0 { 3600 * SEC } else { self.time(len as f64) as i64 }
    }
}

fn is_zero(n: &i64) -> bool {
    *n == 0
}

fn is_normal(b: &Blend) -> bool {
    *b == Blend::Normal
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Clip {
    pub media: usize,
    /// Timeline position of the first frame.
    pub start: i64,
    pub src_in: i64,
    pub src_out: i64,
    /// Clips with the same non-zero link move, trim, split and delete together.
    #[serde(default)]
    pub link: u64,
    /// Node composition and colour grade (video clips). Shared until edited (`Arc::make_mut`).
    #[serde(default)]
    pub comp: Option<Arc<Comp>>,
    #[serde(default)]
    pub grade: Option<Arc<Grade>>,
    /// Flagged by hand for the render cache.
    #[serde(default)]
    pub cache: bool,
    /// Audio clips: level change in dB and balance (-1 left .. 1 right).
    #[serde(default)]
    pub volume: f32,
    /// Keyframes for the level, in dB by source time. While there are any, `volume` isn't used.
    #[serde(default, skip_serializing_if = "Curve::is_empty")]
    pub volume_keys: Curve,
    #[serde(default)]
    pub pan: f32,
    /// Switched off: skipped in playback and renders (D).
    #[serde(default)]
    pub disabled: bool,
    /// Fade from black/silence at the start and to it at the end (ticks).
    #[serde(default)]
    pub fade_in: i64,
    #[serde(default)]
    pub fade_out: i64,
    /// Clip colour (an index into the app's palette); None: the usual video/audio colour.
    #[serde(default)]
    pub color: Option<u8>,
    /// Shown instead of the file's name (titles, generators).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    /// An adjustment clip: its composition and grade change everything on the tracks below.
    #[serde(default)]
    pub adjust: bool,
    /// Sound effects, first to last.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sound_fx: Option<Arc<Vec<Fx>>>,
    /// Noise removal, before everything else.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clean: Option<Clean>,
    /// The equalizer, after the sound effects.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eq: Option<Eq>,
    /// Transitions at the clip's start (from the clip touching it, or from nothing) and at its end. Where two
    /// clips meet, the incoming clip's start counts first (`cuts`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trans_in: Option<Trans>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trans_out: Option<Trans>,
    #[serde(default, skip_serializing_if = "Rate::is_normal")]
    pub rate: Rate,
    /// Made up to 4 times bigger by a network when it's rendered (`enhance.rs`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub upscale: bool,
    /// How the picture mixes with the tracks below.
    #[serde(default, skip_serializing_if = "is_normal")]
    pub blend: Blend,
    /// A slow move from one part of the picture to another, over the whole clip however it's trimmed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zoom: Option<Zoom>,
    /// A subtitle: `name` holds its words, drawn in the style of its track.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub caption: bool,
    /// When each of its words is said, in source time. Another number of them than it has words: they're said evenly.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub words: Vec<i64>,
    /// Its colour versions, once it has more than one. `grade` is the one in use, whose own entry is out of date.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub versions: Vec<Version>,
    #[serde(default)]
    pub version: usize,
}

/// What Dynamic Zoom shows at a clip's start and end: the middle (0..1 of the picture) and how many times bigger.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Zoom {
    pub from: ([f32; 2], f32),
    pub to: ([f32; 2], f32),
    /// Start and stop gently instead of moving at one speed.
    pub ease: bool,
}

impl Default for Zoom {
    fn default() -> Self {
        Self { from: ([0.5; 2], 1.0), to: ([0.5; 2], 1.2), ease: true }
    }
}

impl Zoom {
    /// The parts of the picture shown at the start and the end: the middle, kept inside its edges, and how many times bigger.
    pub fn parts(&self) -> [([f32; 2], f32); 2] {
        [self.from, self.to].map(|(mid, size)| {
            let size = size.max(1.0);
            (mid.map(|c| c.clamp(0.5 / size, 1.0 - 0.5 / size)), size)
        })
    }

    /// Where the picture's middle goes and its size, at the start and the end. Never past the picture's own edges.
    pub fn ends(&self) -> [([f32; 2], f32); 2] {
        self.parts().map(|(mid, size)| (mid.map(|c| 0.5 + (0.5 - c) * size), size))
    }
}

/// One of several grades a clip can switch between.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Version {
    pub name: String,
    pub grade: Option<Arc<Grade>>,
}

impl Clip {
    /// Use version `i`, keeping the present one as it is now.
    pub fn load_version(&mut self, i: usize) {
        if i == self.version || i >= self.versions.len() {
            return;
        }
        let new = self.versions[i].grade.take();
        let old = std::mem::replace(&mut self.grade, new);
        if let Some(v) = self.versions.get_mut(self.version) {
            v.grade = old;
        }
        self.version = i;
    }

    /// Add a version that starts as a copy of the present one, and use it.
    pub fn add_version(&mut self) {
        if self.versions.is_empty() {
            self.versions.push(Version { name: "Version 1".into(), grade: None });
            self.version = 0;
        }
        let n = (self.versions.len() + 1..).find(|n| self.versions.iter().all(|v| v.name != format!("Version {n}"))).unwrap_or(0);
        self.versions.push(Version { name: format!("Version {n}"), grade: self.grade.clone() });
        self.load_version(self.versions.len() - 1);
    }

    /// Delete version `i`, unless it's the one in use.
    pub fn remove_version(&mut self, i: usize) {
        if i != self.version && i < self.versions.len() {
            self.versions.remove(i);
            self.version -= (i < self.version) as usize;
        }
    }
}

/// A transition: a picture or sound one from the effects library.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Trans {
    pub fx: Fx,
    pub len: i64,
    /// At a cut: 0 is centred on it, -1 ends there, 1 starts there.
    #[serde(default)]
    pub align: i8,
}

/// A transition where it plays: over `start..end`, from one clip to the next (or from or to nothing).
#[derive(Clone, Copy, Debug)]
pub struct Cut<'a> {
    pub trans: &'a Trans,
    pub from: Option<&'a Clip>,
    pub to: Option<&'a Clip>,
    pub start: i64,
    pub end: i64,
}

impl Cut<'_> {
    /// The clip the transition is stored on: its start, and whether it's at that clip's end.
    pub fn owner(&self) -> (i64, bool) {
        match (self.to, self.from) {
            (Some(c), _) if c.trans_in.is_some() => (c.start, false),
            (_, Some(c)) => (c.start, true),
            (Some(c), None) => (c.start, false),
            (None, None) => (0, false),
        }
    }
}

/// One layer of the picture during a `Span`: a clip, or a transition into it. `clip` is None when a
/// transition ends in nothing.
#[derive(Clone, Copy, Debug)]
pub struct Shown<'a> {
    pub clip: Option<&'a Clip>,
    pub cut: Option<Cut<'a>>,
}

/// A stretch of the timeline with the same layers throughout, top one first. None: black.
#[derive(Clone, Debug)]
pub struct Span<'a> {
    pub start: i64,
    pub len: i64,
    pub layers: Vec<Shown<'a>>,
}

/// Picture/sound level at source time `t` of a clip with `fade` = [src_in, fade in, src_out, fade out].
pub fn fade_gain(t: i64, fade: [i64; 4]) -> f32 {
    let [a, fin, b, fout] = fade;
    let up = if fin > 0 { (t - a) as f32 / fin as f32 } else { 1.0 };
    let down = if fout > 0 { (b - t) as f32 / fout as f32 } else { 1.0 };
    up.min(down).clamp(0.0, 1.0)
}

impl Clip {
    pub fn len(&self) -> i64 {
        self.src_out - self.src_in
    }

    /// The part of the file it plays, in the time compositions go by.
    pub fn file_range(&self) -> (i64, i64) {
        let (a, b) = (self.rate.look(self.src_in), self.rate.look(self.src_out));
        (a.min(b).max(0), a.max(b))
    }

    /// The marks in the file that select what it shows.
    pub fn file_marks(&self) -> (Option<i64>, Option<i64>) {
        let (a, b) = if self.rate.speed == 0.0 { (self.rate.from, self.rate.from + self.len()) } else { self.file_range() };
        (Some(a), Some(b))
    }

    /// Its first moment in the file, and whether it plays backwards from there.
    pub fn first(&self) -> (i64, bool) {
        let ((a, b), back) = (self.file_range(), self.rate.speed < 0.0);
        (if back { b + SEC / 1000 } else { a }, back) // see `Rate::file`
    }

    /// The composition's time at timeline time `t`.
    pub fn look_at(&self, t: i64) -> i64 {
        self.rate.look(self.src_in + t - self.start)
    }

    /// The timeline time at which the composition's time is `at`.
    pub fn when(&self, at: i64) -> i64 {
        self.start + self.rate.when(at) - self.src_in
    }

    /// `fade`, in the composition's time.
    pub fn look_fade(&self) -> [i64; 4] {
        let [a, fin, b, fout] = self.fade();
        if fin + fout == 0 || self.rate.is_normal() || self.rate.speed == 0.0 {
            return [a, fin, b, fout];
        }
        let (a, b) = self.file_range();
        let far = |x: i64, y: i64| (self.rate.edge(x) - self.rate.edge(y)).abs();
        let (fin, fout) = (far(self.src_in + fin, self.src_in), far(self.src_out, self.src_out - fout));
        if self.rate.speed < 0.0 { [a, fout, b, fin] } else { [a, fin, b, fout] }
    }

    /// The rate that gives `k`, which is linked to this clip, the same speed `points` (moments of this clip's file).
    pub fn ramp_for(&self, k: &Clip, media: i64, back: bool, points: &[(i64, f64)], ease: bool) -> Rate {
        // The same moments of the same file, unless one half was slipped: then the same moments of the timeline.
        let near = |t: i64| (k.look_at(t) - self.look_at(t)).abs() < SEC / 100;
        let same = k.media == self.media && near(self.start) && near(self.end());
        let own = |at: i64| {
            if same || k.rate.speed == 0.0 || self.rate.speed == 0.0 {
                return at;
            }
            let t = self.start - self.src_in + self.rate.time((at - self.rate.from) as f64 * self.rate.speed.signum()) as i64;
            k.rate.edge(k.src_in + t - k.start)
        };
        Rate { keep_pitch: self.rate.keep_pitch, ..Rate::ramp(back, media, &points.iter().map(|p| (own(p.0), p.1)).collect::<Vec<_>>(), ease, self.rate.blend) }
    }

    /// Dynamic Zoom with when it starts and ends, in the time compositions go by (backwards for a clip that is).
    pub fn look_zoom(&self) -> Option<(Zoom, i64, i64)> {
        Some((self.zoom?, self.rate.look(self.src_in), self.rate.look(self.src_out)))
    }

    pub fn fade(&self) -> [i64; 4] {
        // Trims can leave a fade longer than the clip: it then covers the whole clip.
        let (fin, fout) = (self.fade_in.clamp(0, self.len()), self.fade_out.clamp(0, self.len()));
        if fin == 0 && fout == 0 { [0; 4] } else { [self.src_in, fin, self.src_out, fout] }
    }

    /// The level (dB) at source time `t`.
    pub fn volume_at(&self, t: i64) -> f32 {
        // A smooth curve can swing past its keys.
        self.volume_keys.value(t).map_or(self.volume, |v| v.clamp(-60.0, 20.0))
    }

    /// Set the level at `t`: a key there while there are keys, else all of the clip.
    pub fn set_volume(&mut self, t: i64, db: f32) {
        if self.volume_keys.is_empty() { self.volume = db } else { self.volume_keys.set(t, db) }
    }

    /// Add a key at `t` on the line as it is. Returns its index.
    pub fn add_volume_key(&mut self, t: i64) -> usize {
        let first = self.volume_keys.is_empty();
        self.volume_keys.set(t, self.volume_at(t));
        if first {
            self.volume_keys.keys[0].interp = Interp::Linear;
        }
        self.volume_keys.find(t).unwrap_or(0)
    }

    /// Remove the key at `t`. The last one leaves its level behind.
    pub fn remove_volume_key(&mut self, t: i64) {
        if let Some(i) = self.volume_keys.find(t) {
            let k = self.volume_keys.keys.remove(i);
            if self.volume_keys.is_empty() {
                self.volume = k.v;
            }
        }
    }

    pub fn end(&self) -> i64 {
        self.start + self.len()
    }
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
pub struct Track {
    /// Sorted by start, never overlapping.
    pub clips: Vec<Clip>,
    /// Video: hidden. Audio: muted.
    #[serde(default)]
    pub off: bool,
    #[serde(default)]
    pub locked: bool,
    /// Audio: solo. When any audio track is soloed, only soloed ones are heard.
    #[serde(default)]
    pub solo: bool,
    /// Audio: the mixer's fader (dB) and balance, on top of each clip's own.
    #[serde(default)]
    pub volume: f32,
    #[serde(default)]
    pub pan: f32,
    /// Auto Select is off: commands that go by the playhead or ripple other tracks leave this one alone.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_auto: bool,
    /// How tall it's drawn, as a multiple of the height set for its kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<f32>,
    /// Audio: effects on everything the track plays, before its fader.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fx: Vec<Fx>,
    /// Audio: the mixer's equalizer, after the effects.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eq: Option<crate::afx::Eq>,
    /// Video: a subtitle track, and how its captions look. New tracks go under it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<Arc<crate::text::Text>>,
    /// The user's name for it; empty: "Video 1", "Audio 1"…
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    /// An index into the app's palette, for the header, the mixer and clips without a colour of their own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<u8>,
}

impl Track {
    /// What it does to its clips, without them, its looks and its locks.
    pub fn setup(&self) -> Track {
        Track { off: self.off, solo: self.solo, volume: self.volume, pan: self.pan, fx: self.fx.clone(), eq: self.eq.clone(), subtitle: self.subtitle.clone(), ..Track::default() }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash, Serialize, Deserialize)]
pub enum Kind {
    Video,
    Audio,
}

/// Identifies a clip by track and start time, which stay unique because clips can't overlap.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub struct ClipRef {
    pub kind: Kind,
    pub track: usize,
    pub start: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Marker {
    pub t: i64,
    /// How long a stretch it marks; 0 for a point.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub len: i64,
    pub name: String,
    #[serde(default)]
    pub note: String,
    /// An index into the app's palette.
    #[serde(default)]
    pub color: u8,
}

/// Copied clips: where each sat (kind, track) and the clip, its start counted from the earliest one.
pub type Clipboard = Vec<(Kind, usize, Clip)>;

/// What Paste Attributes gives to other clips.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Attributes {
    /// The composition with its effects, but for the inspector's transform, crop and opacity: those are `inspector`.
    pub effects: bool,
    pub inspector: bool,
    pub grade: bool,
    pub blend: bool,
    pub zoom: bool,
    pub volume: bool,
    pub pan: bool,
    pub eq: bool,
    pub clean: bool,
    pub sound_fx: bool,
    pub speed: bool,
    pub fades: bool,
}

impl Default for Attributes {
    fn default() -> Self {
        Self { effects: true, inspector: true, grade: true, blend: true, zoom: true, volume: true, pan: true, eq: true, clean: true, sound_fx: true, speed: false, fades: false }
    }
}

/// Pool item `index` is being removed: drop copied clips that use it and renumber the rest.
pub fn forget_media(clips: &mut Clipboard, index: usize) {
    clips.retain(|(_, _, c)| c.media != index);
    clips.iter_mut().filter(|(_, _, c)| c.media > index).for_each(|(_, _, c)| c.media -= 1);
}

/// What a track does to all of its sound.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TrackSound {
    pub fx: Vec<Fx>,
    pub eq: Option<crate::afx::Eq>,
    pub volume: f32,
    pub pan: f32,
}

/// A stretch of the flattened timeline: a piece of a media file, or a gap.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Piece {
    pub media: Option<usize>,
    pub src_in: i64,
    pub len: i64,
    pub comp: Option<Arc<Comp>>,
    pub grade: Option<Arc<Grade>>,
    /// The clip is flagged for the render cache.
    pub cache: bool,
    /// Audio level (dB) and balance.
    pub volume: f32,
    /// The clip's level over source time, on top of `volume`.
    pub volume_keys: Curve,
    pub pan: f32,
    /// The clip's fades, for `fade_gain` (all zero: none).
    pub fade: [i64; 4],
    pub sound_fx: Option<Arc<Vec<Fx>>>,
    pub clean: Option<Clean>,
    pub eq: Option<Eq>,
    pub rate: Rate,
    /// Its track's effects with the fader and balance that come after them. None: those are in `volume` and `pan`.
    pub track: Option<Arc<TrackSound>>,
    /// Cross fades at its start and end: the kind, and its source time range.
    pub cross: [Option<(String, i64, i64)>; 2],
}

impl Shown<'_> {
    /// `next` carries on where this layer stops: the same transition, or the same source and look.
    fn same(&self, next: &Shown) -> bool {
        let cut = |c: &Option<Cut>| c.as_ref().map(|c| (c.start, c.end));
        cut(&self.cut) == cut(&next.cut)
            && match (self.clip, next.clip) {
                (Some(a), Some(b)) => {
                    std::ptr::eq(a, b)
                        || (!a.caption && a.upscale == b.upscale && a.media == b.media && a.src_in - a.start == b.src_in - b.start && a.comp == b.comp && a.grade == b.grade && (a.cache, &a.rate, a.blend) == (b.cache, &b.rate, b.blend) && a.fade() == b.fade() && a.look_zoom() == b.look_zoom() && a.adjust == b.adjust)
                }
                (None, None) => true,
                _ => false,
            }
    }
}

impl Track {
    /// Auto Select is on, and it can be changed.
    pub fn auto(&self) -> bool {
        !self.no_auto && !self.locked
    }

    /// This track's transitions in order. Each side stays within its clip, and within half of it when the
    /// clip's other end has one too. `snap` puts their ends on frames.
    pub fn cuts(&self, snap: impl Fn(i64) -> i64) -> Vec<Cut<'_>> {
        let clips = &self.clips;
        // The transition at the start of clip `i` (`clips.len()`: none), and the clip touching it there.
        let before = |i: usize| i.checked_sub(1).map(|p| &clips[p]).filter(|p| clips.get(i).is_some_and(|c| p.end() == c.start));
        let into = |i: usize| clips.get(i).and_then(|c| c.trans_in.as_ref()).or_else(|| before(i)?.trans_out.as_ref());
        let out_of = |i: usize| if before(i + 1).is_some() { into(i + 1) } else { clips[i].trans_out.as_ref() };
        let live = |c: &&Clip| !c.disabled;
        let mut out = Vec::new();
        for (i, c) in clips.iter().enumerate() {
            if let Some(t) = into(i).filter(|t| t.len > 0) {
                let room = if out_of(i).is_some() { c.len() / 2 } else { c.len() };
                let prev = before(i);
                let (back, ahead) = match prev {
                    Some(p) => {
                        let back = match t.align { 0 => t.len / 2, a if a < 0 => t.len, _ => 0 };
                        (back.min(if into(i - 1).is_some() { p.len() / 2 } else { p.len() }), (t.len - back).min(room))
                    }
                    None => (0, t.len.min(room)),
                };
                out.push(Cut { trans: t, from: prev.filter(live), to: Some(c).filter(live), start: snap(c.start - back), end: snap(c.start + ahead) });
            }
            if let Some(t) = c.trans_out.as_ref().filter(|t| t.len > 0 && before(i + 1).is_none()) {
                let room = if into(i).is_some() { c.len() / 2 } else { c.len() };
                out.push(Cut { trans: t, from: Some(c).filter(live), to: None, start: snap(c.end() - t.len.min(room)), end: c.end() });
            }
        }
        out.retain(|c| c.end > c.start && (c.from.is_some() || c.to.is_some()));
        out
    }
}

/// The timeline's picture: size and frame rate (numerator, denominator). Pictures of another shape are
/// fitted inside it, with black bars, or fill it (`Timeline::fill`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Format {
    pub width: u32,
    pub height: u32,
    pub fps: (u32, u32),
}

/// Data burn-in: what's written along the bottom of every frame, over everything else.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Burn {
    pub timecode: bool,
    /// The name of the clip on screen.
    pub clip: bool,
    pub text: String,
}

impl Burn {
    pub fn is_off(&self) -> bool {
        !self.timecode && !self.clip && self.text.trim().is_empty()
    }
}

/// Clips picked with Alt act without the ones linked to them. Part of the selection, not of the edit: it's
/// never saved and doesn't make two timelines different.
#[derive(Clone, Copy, Debug, Default)]
pub struct Solo(pub bool);

impl PartialEq for Solo {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Timeline {
    pub video: Vec<Track>,
    pub audio: Vec<Track>,
    #[serde(default)]
    pub markers: Vec<Marker>,
    /// Markers move along when an edit moves the clips after it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ripple_markers: bool,
    #[serde(default)]
    pub mark_in: Option<i64>,
    #[serde(default)]
    pub mark_out: Option<i64>,
    #[serde(default)]
    pub next_link: u64,
    /// Project Settings ▸ timeline format. None: the first picture's size and rate.
    #[serde(default)]
    pub format: Option<Format>,
    /// Zoom to Fit: pictures of another shape fill the frame, cut off at two sides, instead of having black bars.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fill: bool,
    #[serde(default, skip_serializing_if = "Burn::is_off")]
    pub burn: Burn,
    /// The mixer's main fader (dB), and its mute.
    #[serde(default)]
    pub main_db: f32,
    #[serde(default)]
    pub main_off: bool,
    #[serde(skip)]
    pub solo: Solo,
}

impl Default for Timeline {
    fn default() -> Self {
        Self { video: vec![Track::default()], audio: vec![Track::default()], markers: Vec::new(), ripple_markers: false, mark_in: None, mark_out: None, next_link: 0, format: None, fill: false, burn: Burn::default(), main_db: 0.0, main_off: false, solo: Solo(false) }
    }
}

impl Timeline {
    pub fn tracks(&self, kind: Kind) -> &Vec<Track> {
        match kind {
            Kind::Video => &self.video,
            Kind::Audio => &self.audio,
        }
    }

    pub fn is_subtitles(&self, kind: Kind, track: usize) -> bool {
        self.tracks(kind).get(track).is_some_and(|t| t.subtitle.is_some())
    }

    /// How many tracks lie under the subtitles.
    pub fn under_subtitles(&self, kind: Kind) -> usize {
        self.tracks(kind).iter().rposition(|t| t.subtitle.is_none()).map_or(0, |i| i + 1)
    }

    /// Add an empty track: on top, but under the subtitles. Returns its index.
    pub fn add_track(&mut self, kind: Kind) -> usize {
        let at = self.under_subtitles(kind);
        self.tracks_mut(kind).insert(at, Track::default());
        at
    }

    pub fn track_name(&self, kind: Kind, i: usize) -> String {
        match self.tracks(kind).get(i).map(|t| t.name.as_str()) {
            Some(name) if !name.is_empty() => name.into(),
            _ => format!("{} {}", if kind == Kind::Video { "Video" } else { "Audio" }, i + 1),
        }
    }

    pub fn tracks_mut(&mut self, kind: Kind) -> &mut Vec<Track> {
        match kind {
            Kind::Video => &mut self.video,
            Kind::Audio => &mut self.audio,
        }
    }

    pub fn all_tracks_mut(&mut self) -> impl Iterator<Item = &mut Track> {
        self.video.iter_mut().chain(self.audio.iter_mut())
    }

    pub fn clip_count(&self) -> usize {
        self.video.iter().map(|t| t.clips.len()).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.video.iter().chain(&self.audio).all(|t| t.clips.is_empty())
    }

    pub fn duration(&self) -> i64 {
        self.video.iter().chain(&self.audio).flat_map(|t| t.clips.last()).map(Clip::end).max().unwrap_or(0)
    }

    pub fn new_link(&mut self) -> u64 {
        self.next_link += 1;
        self.next_link
    }

    pub fn get(&self, r: ClipRef) -> Option<&Clip> {
        self.tracks(r.kind).get(r.track)?.clips.iter().find(|c| c.start == r.start)
    }

    pub fn get_mut(&mut self, r: ClipRef) -> Option<&mut Clip> {
        self.tracks_mut(r.kind).get_mut(r.track)?.clips.iter_mut().find(|c| c.start == r.start)
    }

    pub fn uses_media(&self, media: usize) -> usize {
        self.video.iter().chain(&self.audio).flat_map(|t| &t.clips).filter(|c| c.media == media).count()
    }

    /// The clip under `t` on a track.
    pub fn at(&self, kind: Kind, track: usize, t: i64) -> Option<ClipRef> {
        let c = self.tracks(kind).get(track)?.clips.iter().find(|c| c.start <= t && t < c.end())?;
        Some(ClipRef { kind, track, start: c.start })
    }

    /// The empty stretch around `t` on a track, up to the next clip. None at a clip, or after the last one.
    pub fn gap_at(&self, kind: Kind, track: usize, t: i64) -> Option<(i64, i64)> {
        let clips = &self.tracks(kind).get(track)?.clips;
        let i = clips.partition_point(|c| c.end() <= t);
        let start = i.checked_sub(1).map_or(0, |p| clips[p].end());
        Some((start, clips.get(i)?.start)).filter(|&(a, b)| a <= t && t < b)
    }

    fn locked(&self, kind: Kind, track: usize) -> bool {
        self.tracks(kind).get(track).is_some_and(|t| t.locked)
    }

    /// `r` plus every clip linked to it: the clips an edit of `r` changes. Locked tracks are left alone,
    /// so a clip on one (or a locked partner) is never part of an edit.
    pub fn with_links(&self, r: ClipRef) -> Vec<ClipRef> {
        if self.solo.0 && !self.locked(r.kind, r.track) {
            return vec![r];
        }
        self.linked(r)
    }

    /// `r` and its linked clips, even while it's picked alone.
    pub fn linked(&self, r: ClipRef) -> Vec<ClipRef> {
        if self.locked(r.kind, r.track) {
            return Vec::new();
        }
        let Some(link) = self.get(r).map(|c| c.link).filter(|&l| l != 0) else { return vec![r] };
        let mut out = vec![r];
        for kind in [Kind::Video, Kind::Audio] {
            for (ti, t) in self.tracks(kind).iter().enumerate().filter(|(_, t)| !t.locked) {
                for c in t.clips.iter().filter(|c| c.link == link) {
                    let other = ClipRef { kind, track: ti, start: c.start };
                    if other != r {
                        out.push(other);
                    }
                }
            }
        }
        out
    }

    /// Make room on a track: cut away everything in `[a, b)`.
    pub fn clear_range(&mut self, kind: Kind, track: usize, a: i64, b: i64) {
        let Some(t) = self.tracks_mut(kind).get_mut(track) else { return };
        let mut out = Vec::with_capacity(t.clips.len() + 1);
        for c in t.clips.drain(..) {
            if c.end() <= a || c.start >= b {
                out.push(c);
                continue;
            }
            if c.start < a {
                out.push(Clip { src_out: c.src_in + (a - c.start), fade_out: 0, trans_out: None, ..c.clone() });
            }
            if c.end() > b {
                out.push(Clip { start: b, src_in: c.src_in + (b - c.start), fade_in: 0, trans_in: None, ..c });
            }
        }
        t.clips = out;
    }

    /// Put a clip on a track, overwriting what's under it.
    pub fn place(&mut self, kind: Kind, mut track: usize, clip: Clip) -> ClipRef {
        if !clip.caption && track >= self.under_subtitles(kind) && self.is_subtitles(kind, track.min(self.tracks(kind).len().saturating_sub(1))) {
            track = self.add_track(kind);
        }
        while self.tracks(kind).len() <= track {
            self.tracks_mut(kind).push(Track::default());
        }
        self.clear_range(kind, track, clip.start, clip.end());
        let start = clip.start;
        let clips = &mut self.tracks_mut(kind)[track].clips;
        let at = clips.partition_point(|c| c.start < start);
        clips.insert(at, clip);
        ClipRef { kind, track, start }
    }

    /// The lowest unlocked track above (for sound, below) every clip between `a` and `b`; it may be a new one.
    pub fn free_track(&self, kind: Kind, a: i64, b: i64) -> Option<usize> {
        let tracks = &self.tracks(kind)[..self.under_subtitles(kind)];
        let above = tracks.iter().rposition(|t| t.clips.iter().any(|c| c.start < b && c.end() > a)).map_or(0, |i| i + 1);
        (above..16).find(|&i| tracks.get(i).is_none_or(|t| !t.locked))
    }

    /// After an overwrite of `[a, b)`: where it cut a whole linked group in two, the right halves get a link of
    /// their own, as a blade cut would give them. A group with a clip still spanning the cut stays together.
    pub fn relink_cut(&mut self, a: i64, b: i64) {
        let clips = || [&self.video, &self.audio].into_iter().flatten().flat_map(|t| &t.clips);
        let mut cut: Vec<u64> = (self.video.iter().chain(&self.audio))
            .flat_map(|t| t.clips.windows(2).chain(t.clips.windows(3)))
            .filter_map(|w| Some((w.first()?, w.last()?)))
            .filter(|(l, r)| l.link != 0 && l.link == r.link && l.media == r.media && l.end() == a && r.start == b && r.src_in - l.src_out == b - a)
            .map(|(l, _)| l.link)
            .collect();
        cut.sort();
        cut.dedup();
        cut.retain(|&k| !clips().any(|c| c.link == k && c.start < b && c.end() > a));
        for old in cut {
            let new = self.new_link();
            for c in self.all_tracks_mut().flat_map(|t| &mut t.clips).filter(|c| c.link == old && c.start >= b) {
                c.link = new;
            }
        }
    }

    pub fn take(&mut self, r: ClipRef) -> Option<Clip> {
        let clips = &mut self.tracks_mut(r.kind).get_mut(r.track)?.clips;
        let i = clips.iter().position(|c| c.start == r.start)?;
        Some(clips.remove(i))
    }

    /// Cut one clip (not its links) at `t`. Returns the right half's ref.
    fn split_one(&mut self, r: ClipRef, t: i64, link: u64) -> Option<ClipRef> {
        let c = self.get(r)?.clone();
        if t <= c.start || t >= c.end() {
            return None;
        }
        let clips = &mut self.tracks_mut(r.kind)[r.track].clips;
        let i = clips.iter().position(|x| x.start == c.start)?;
        clips[i].src_out = c.src_in + (t - c.start);
        clips[i].fade_out = 0; // the fade out stays with the right half, the fade in with the left
        clips[i].trans_out = None;
        clips.insert(i + 1, Clip { start: t, src_in: c.src_in + (t - c.start), link, fade_in: 0, trans_in: None, ..c });
        Some(ClipRef { start: t, ..r })
    }

    /// The cut before clip `i` changes nothing: the one before it runs on into it, with the same settings.
    pub fn through(clips: &[Clip], i: usize) -> bool {
        // Halves of a cut share these; whole compositions are only compared when they don't.
        fn same<T: PartialEq>(a: &Option<Arc<T>>, b: &Option<Arc<T>>) -> bool {
            match (a, b) {
                (Some(a), Some(b)) => Arc::ptr_eq(a, b) || a == b,
                (a, b) => a.is_none() && b.is_none(),
            }
        }
        let Some([l, r]) = i.checked_sub(1).and_then(|p| clips.get(p..=i)) else { return false };
        let plain = |c: &Clip| Clip { start: 0, src_in: 0, src_out: 0, link: 0, fade_in: 0, fade_out: 0, trans_in: None, trans_out: None, comp: None, grade: None, ..c.clone() };
        l.media == r.media
            && l.end() == r.start
            && l.src_out == r.src_in
            && (l.fade_out, r.fade_in, &l.trans_out, &r.trans_in) == (0, 0, &None, &None)
            && l.zoom.is_none() // each half has the whole move
            && same(&l.comp, &r.comp)
            && same(&l.grade, &r.grade)
            && plain(l) == plain(r)
    }

    /// Undo cuts that change nothing (`through`), on tracks that aren't locked: those between clips in `refs`, or beside
    /// it if it's just one. Returns how many.
    pub fn join(&mut self, refs: &[ClipRef]) -> usize {
        let refs: std::collections::HashSet<ClipRef> = refs.iter().flat_map(|&r| self.with_links(r)).collect();
        let mut n = 0;
        for kind in [Kind::Video, Kind::Audio] {
            for track in 0..self.tracks(kind).len() {
                let starts: Vec<i64> = refs.iter().filter(|r| (r.kind, r.track) == (kind, track)).map(|r| r.start).collect();
                for i in (1..self.tracks(kind)[track].clips.len()).rev() {
                    let clips = &mut self.tracks_mut(kind)[track].clips;
                    let (l, r) = (starts.contains(&clips[i - 1].start), starts.contains(&clips[i].start));
                    if (l && r || (l || r) && starts.len() == 1) && Self::through(clips, i) {
                        let r = clips.remove(i);
                        let l = &mut clips[i - 1];
                        (l.src_out, l.fade_out, l.trans_out) = (r.src_out, r.fade_out, r.trans_out);
                        // What was linked to the second half now goes with the whole.
                        let link = l.link;
                        if link != 0 && r.link != 0 {
                            self.all_tracks_mut().flat_map(|t| &mut t.clips).filter(|c| c.link == r.link).for_each(|c| c.link = link);
                        }
                        n += 1;
                    }
                }
            }
        }
        n
    }

    /// Blade: cut a clip and its links at `t`; the right halves get a new shared link.
    pub fn split(&mut self, r: ClipRef, t: i64) -> bool {
        let mut refs = self.with_links(r);
        refs.retain(|&x| self.get(x).is_some_and(|c| c.start < t && t < c.end()));
        if refs.is_empty() {
            return false;
        }
        let link = if self.get(refs[0]).is_some_and(|c| c.link != 0) { self.new_link() } else { 0 };
        let mut any = false;
        for x in refs {
            any |= self.split_one(x, t, link).is_some();
        }
        any
    }

    /// Every track with Auto Select on.
    pub fn auto_tracks(&self) -> Vec<(Kind, usize)> {
        let of = |kind| self.tracks(kind).iter().enumerate().filter(|(_, t)| t.auto()).map(move |(i, _)| (kind, i));
        of(Kind::Video).chain(of(Kind::Audio)).collect()
    }

    /// Cut every track with Auto Select on at `t`.
    pub fn split_all(&mut self, t: i64) -> bool {
        let refs = self.auto_tracks().into_iter().filter_map(|(k, i)| self.at(k, i, t)).collect();
        self.split_clips(refs, t)
    }

    /// Cut these clips at `t`. False if none of them is there.
    pub fn split_clips(&mut self, refs: Vec<ClipRef>, t: i64) -> bool {
        // Halves of a linked pair stay linked to each other.
        let mut links = std::collections::HashMap::new();
        let mut any = false;
        for r in refs {
            let Some(old) = self.get(r).filter(|c| c.start < t && t < c.end()).map(|c| c.link) else { continue };
            let link = if old == 0 { 0 } else { *links.entry(old).or_insert_with(|| self.new_link()) };
            any |= self.split_one(r, t, link).is_some();
        }
        any
    }

    /// Lift: remove clips and their links, leaving a gap.
    pub fn remove(&mut self, refs: &[ClipRef]) -> Vec<Clip> {
        let mut all: Vec<ClipRef> = refs.iter().flat_map(|&r| self.with_links(r)).collect();
        all.dedup();
        all.into_iter().filter_map(|r| self.take(r)).collect()
    }

    /// Remove clips and their links, then close the room they leave.
    pub fn ripple_delete(&mut self, refs: &[ClipRef]) {
        let all: Vec<ClipRef> = refs.iter().flat_map(|&r| self.with_links(r)).collect();
        let gone = all.into_iter().filter_map(|r| self.take(r).map(|c| (r.kind, r.track, c.start, c.end()))).collect();
        self.close(gone);
    }

    /// Close the room left at `gone` (track, start, end). Where clips went from several tracks at once, all of them
    /// move by what every one has room for, so what comes after stays in step; the other tracks follow (`ripple`).
    fn close(&mut self, mut gone: Vec<(Kind, usize, i64, i64)>) {
        gone.sort_by_key(|g| g.2);
        // Stretches that touch, on whatever track, are one.
        let mut runs: Vec<Vec<(Kind, usize, i64, i64)>> = Vec::new();
        let mut end = i64::MIN;
        for g in gone {
            if g.2 > end || runs.is_empty() {
                runs.push(Vec::new());
            }
            end = end.max(g.3);
            runs.last_mut().unwrap().push(g);
        }
        for run in runs.into_iter().rev() {
            let mut tracks: Vec<(Kind, usize)> = Vec::new();
            for g in &run {
                if !tracks.contains(&(g.0, g.1)) {
                    tracks.push((g.0, g.1));
                }
            }
            let on = |t: (Kind, usize)| run.iter().filter(move |g| (g.0, g.1) == t);
            let by = tracks.iter().map(|&t| on(t).map(|g| g.3 - g.2).sum()).min().unwrap_or(0);
            let from = tracks.iter().filter_map(|&t| on(t).map(|g| g.3).max()).min().unwrap_or(0);
            self.ripple(from, -by, &tracks);
            for &t in &tracks {
                for c in &mut self.tracks_mut(t.0)[t.1].clips {
                    c.start -= on(t).filter(|g| g.3 <= c.start).map(|g| g.3 - g.2).sum::<i64>().min(by);
                }
            }
        }
    }

    /// Close a gap (`gap_at`): what comes after it moves left, on the other tracks too (`ripple`).
    pub fn close_gap(&mut self, kind: Kind, track: usize, a: i64, b: i64) {
        if !self.locked(kind, track) {
            self.close(vec![(kind, track, a, b)]);
        }
    }

    /// Close every stretch that's empty on all tracks with Auto Select on. Returns how many there were.
    pub fn close_gaps(&mut self) -> usize {
        let tracks = self.auto_tracks();
        let mut clips: Vec<(i64, i64)> = tracks.iter().flat_map(|&(k, i)| &self.tracks(k)[i].clips).map(|c| (c.start, c.end())).collect();
        clips.sort();
        let (mut end, mut gaps) = (0, Vec::new());
        for (a, b) in clips {
            if a > end {
                gaps.push((end, a));
            }
            end = end.max(b);
        }
        for &(a, b) in gaps.iter().rev() {
            self.close(tracks.iter().map(|&(k, i)| (k, i, a, b)).collect());
        }
        gaps.len()
    }

    /// The start of the nearest gap after `t` (forward) or before it, on tracks with Auto Select on.
    pub fn next_gap(&self, t: i64, forward: bool) -> Option<i64> {
        let of = |(k, i): (Kind, usize)| {
            let clips = &self.tracks(k)[i].clips;
            let ends = std::iter::once(0).chain(clips.iter().map(Clip::end));
            ends.zip(clips.iter().map(|c| c.start)).filter(|(a, b)| a < b).map(|g| g.0).collect::<Vec<_>>()
        };
        let gaps = self.auto_tracks().into_iter().flat_map(of);
        if forward { gaps.filter(|&g| g > t).min() } else { gaps.filter(|&g| g < t).max() }
    }

    /// Keep the other tracks in step with an edit that's about to move what follows `t` by `d` on the tracks in `done`:
    /// on every track with Auto Select on, whole clips starting at `t` or later move too. Clips already running at `t`
    /// stay as they are (unless what they're linked to moves), and a track where something is in the way doesn't move,
    /// nor do the ones linked to it.
    fn ripple(&mut self, t: i64, d: i64, done: &[(Kind, usize)]) {
        if d == 0 {
            return;
        }
        if self.ripple_markers {
            self.markers.iter_mut().filter(|m| m.t >= t).for_each(|m| m.t += d);
            self.markers.sort_by_key(|m| m.t);
        }
        let links = |tl: &Self, (k, i, at): (Kind, usize, usize)| tl.tracks(k)[i].clips[at..].iter().map(|c| c.link).filter(|&l| l != 0).collect::<std::collections::HashSet<u64>>();
        let from = |tl: &Self, k: Kind, i: usize| (k, i, tl.tracks(k)[i].clips.partition_point(|c| c.start < t));
        let mut moved: std::collections::HashSet<u64> = done.iter().flat_map(|&(k, i)| links(self, from(self, k, i))).collect();
        let mut moving: Vec<(Kind, usize, usize)> = self.auto_tracks().into_iter().filter(|t| !done.contains(t)).map(|(k, i)| from(self, k, i)).collect();
        loop {
            let n = moved.len();
            for m in &mut moving {
                // The sound of a clip may start before its picture.
                let early = m.2.checked_sub(1).map(|p| &self.tracks(m.0)[m.1].clips[p]);
                if early.is_some_and(|c| c.end() > t && moved.contains(&c.link)) {
                    m.2 -= 1;
                }
                moved.extend(links(self, *m));
            }
            if moved.len() == n {
                break;
            }
        }
        moving.retain(|&(k, i, at)| at < self.tracks(k)[i].clips.len());
        let mut stuck = std::collections::HashSet::new();
        loop {
            let n = moving.len();
            moving.retain(|&(k, i, at)| {
                let clips = &self.tracks(k)[i].clips;
                let blocked = clips[at].start + d < at.checked_sub(1).map_or(0, |p| clips[p].end()) || !links(self, (k, i, at)).is_disjoint(&stuck);
                if blocked {
                    stuck.extend(links(self, (k, i, at)));
                }
                !blocked
            });
            if moving.len() == n {
                break;
            }
        }
        for (k, i, at) in moving {
            self.tracks_mut(k)[i].clips[at..].iter_mut().for_each(|c| c.start += d);
        }
    }

    /// Open `len` of space at `t` for an insert edit onto the tracks `on`: clips there (and their links) are cut, and
    /// everything after moves along on all tracks (`ripple`).
    pub fn insert_space(&mut self, t: i64, len: i64, on: &[(Kind, usize)]) {
        let on: Vec<(Kind, usize)> = on.iter().copied().filter(|&(k, i)| i < self.tracks(k).len() && !self.locked(k, i)).collect();
        let mut cut: Vec<ClipRef> = on.iter().filter_map(|&(k, i)| self.at(k, i, t)).flat_map(|r| self.linked(r)).collect();
        cut.sort_by_key(|r| (r.kind == Kind::Audio, r.track, r.start));
        cut.dedup();
        cut.retain(|r| on.contains(&(r.kind, r.track)) || self.tracks(r.kind)[r.track].auto());
        self.split_clips(cut, t);
        self.ripple(t, len, &on);
        for &(k, i) in &on {
            self.tracks_mut(k)[i].clips.iter_mut().filter(|c| c.start >= t).for_each(|c| c.start += len);
        }
    }

    /// Move clips (with links) by `dt`, video tracks by `dv`, audio tracks by `da`, overwriting at the destination.
    pub fn move_clips(&mut self, refs: &[ClipRef], dt: i64, dv: isize, da: isize) -> Vec<ClipRef> {
        let mut all: Vec<ClipRef> = refs.iter().flat_map(|&r| self.with_links(r)).collect();
        all.dedup();
        let moved: Vec<(ClipRef, Clip)> = all.into_iter().filter_map(|r| Some((r, self.take(r)?))).collect();
        let earliest = moved.iter().map(|(_, c)| c.start).min().unwrap_or(0);
        let dt = dt.max(-earliest); // nothing moves before zero
        let on: Vec<(Kind, usize, bool)> = moved.iter().map(|(r, c)| (r.kind, r.track, c.caption)).collect();
        let (dv, da) = (self.track_shift(&on, Kind::Video, dv), self.track_shift(&on, Kind::Audio, da));
        let spans: Vec<(i64, i64)> = moved.iter().map(|(_, c)| (c.start + dt, c.end() + dt)).collect();
        let out = moved
            .into_iter()
            .map(|(r, c)| {
                let d = if r.kind == Kind::Video { dv } else { da };
                let track = (r.track as isize + d) as usize;
                self.place(r.kind, track, Clip { start: c.start + dt, ..c })
            })
            .collect();
        spans.into_iter().for_each(|(a, b)| self.relink_cut(a, b));
        out
    }

    /// How far clips on these tracks can go up or down when `d` is asked for. A group shifts as one (V1..V16, A1..A16),
    /// so its clips never land on each other. `on`: each clip's track, and whether it's a caption.
    fn track_shift(&self, on: &[(Kind, usize, bool)], kind: Kind, d: isize) -> isize {
        let tracks = || on.iter().filter(|t| t.0 == kind).map(|t| t.1 as isize);
        let (Some(lo), Some(hi)) = (tracks().min(), tracks().max()) else { return 0 };
        let d = d.clamp(-lo, 15 - hi);
        // Nothing lands on a locked track, nor a picture among subtitles, nor do captions leave theirs for a
        // new track or along with pictures: the group stays on its own tracks instead.
        let (len, mixed) = (self.tracks(kind).len(), on.iter().any(|t| t.0 == kind && !t.2));
        let blocked = on.iter().filter(|t| t.0 == kind).any(|&(_, t, caption)| {
            let to = (t as isize + d) as usize;
            let lost = if caption { to >= len || mixed && self.is_subtitles(kind, t) } else { self.is_subtitles(kind, to) };
            self.locked(kind, to) || to != t && lost
        });
        if blocked { 0 } else { d }
    }

    /// Like `move_clips`, but the clips stay and copies go there. What would land on itself isn't copied.
    pub fn duplicate(&mut self, refs: &[ClipRef], dt: i64, dv: isize, da: isize) -> Vec<ClipRef> {
        let mut clips = self.copy(refs);
        let all: Vec<ClipRef> = refs.iter().flat_map(|&r| self.with_links(r)).collect();
        let first = all.iter().map(|r| r.start).min().unwrap_or(0);
        let on: Vec<(Kind, usize, bool)> = clips.iter().map(|c| (c.0, c.1, c.2.caption)).collect();
        let (mut dv, mut da) = (self.track_shift(&on, Kind::Video, dv), self.track_shift(&on, Kind::Audio, da));
        let at = (first + dt).max(0);
        // Copies for another track don't cover the originals with their other half: that takes the nearest free track.
        if dt != 0 && clips.iter().all(|c| !c.2.caption) {
            match (dv, da) {
                (0, 0) => {}
                (_, 0) => da = self.free_shift(&clips, Kind::Audio, at),
                (0, _) => dv = self.free_shift(&clips, Kind::Video, at),
                _ => {}
            }
        }
        let shift = |kind| if kind == Kind::Video { dv } else { da };
        clips.retain(|c| dt != 0 || shift(c.0) != 0);
        clips.iter_mut().for_each(|c| c.1 = (c.1 as isize + shift(c.0)) as usize);
        self.paste(&clips, at)
    }

    /// How many tracks further out copies have to go to cover nothing at `at`; missing tracks are added. 0 if there's no room.
    fn free_shift(&mut self, clips: &Clipboard, kind: Kind, at: i64) -> isize {
        let on: Vec<&(Kind, usize, Clip)> = clips.iter().filter(|c| c.0 == kind).collect();
        let Some(top) = on.iter().map(|c| c.1).max() else { return 0 };
        let under = self.under_subtitles(kind);
        let free = |to: usize, c: &Clip| to >= under || !self.locked(kind, to) && self.tracks(kind)[to].clips.iter().all(|k| k.end() <= at + c.start || k.start >= at + c.end());
        let Some(up) = (0..16usize.saturating_sub(top)).find(|up| on.iter().all(|(_, t, c)| free(t + up, c))) else { return 0 };
        self.make_tracks(kind, top + up);
        up as isize
    }

    /// Add tracks until there's one numbered `to` that isn't for subtitles.
    pub fn make_tracks(&mut self, kind: Kind, to: usize) {
        while self.under_subtitles(kind) <= to {
            self.add_track(kind);
        }
    }

    /// Ripple trim: drag an edge of the first of `on` toward `t`, the others' (and the links') by as much, and the clips
    /// after them follow, on the other tracks too, so no gap opens and nothing is overwritten. A clip keeps its start
    /// when its left edge is trimmed. `media_len(media)` is how much a source has.
    pub fn ripple_trim(&mut self, on: &[ClipRef], left: bool, t: i64, media_len: impl Fn(usize) -> i64, min_len: i64) {
        let Some(c) = on.iter().find(|r| !self.locked(r.kind, r.track)).and_then(|&r| self.get(r)) else { return };
        let (start, end) = (c.start, c.end());
        let want = t - if left { start } else { end };
        let mut refs: Vec<ClipRef> = on.iter().flat_map(|&r| self.with_links(r)).collect();
        let (mut lo, mut hi) = (i64::MIN, i64::MAX);
        for k in refs.iter().filter_map(|&x| self.get(x)) {
            let room = (k.len() - min_len).max(0);
            let (a, b) = if left { (-k.src_in, room) } else { (-room, k.rate.room(media_len(k.media)) - k.src_out) };
            (lo, hi) = (lo.max(a.min(0)), hi.min(b.max(0)));
        }
        let d = want.clamp(lo.min(0), hi.max(0));
        let grow = if left { -d } else { d };
        // The tracks shift by the same amount, so they stay in step. Later clips first, so starts still match.
        refs.sort_by_key(|x| (std::cmp::Reverse(x.start), x.kind == Kind::Audio, x.track));
        refs.dedup();
        let done: Vec<(Kind, usize)> = refs.iter().map(|x| (x.kind, x.track)).collect();
        // What lies over the clip goes with its picture; what starts with it stays at its start.
        self.ripple(if left { start + 1 } else { end }, grow, &done);
        for x in refs {
            let clips = &mut self.tracks_mut(x.kind)[x.track].clips;
            let Some(i) = clips.iter().position(|k| k.start == x.start) else { continue };
            if left { clips[i].src_in += d } else { clips[i].src_out += d }
            clips[i + 1..].iter_mut().for_each(|k| k.start += grow);
        }
    }

    /// Roll: move the cut between a clip and the one touching its edge, so one gets longer as the other gets
    /// shorter. Linked clips cut at the same spot roll along. False if nothing touches that edge.
    pub fn roll(&mut self, r: ClipRef, left: bool, t: i64, media_len: impl Fn(usize) -> i64, min_len: i64) -> bool {
        let Some(c) = self.get(r) else { return false };
        let cut = if left { c.start } else { c.end() };
        // (kind, track, index of the clip before the cut)
        let pair = |tl: &Self, x: ClipRef| {
            let clips = &tl.tracks(x.kind)[x.track].clips;
            let i = clips.windows(2).position(|w| w[0].end() == cut && w[1].start == cut)?;
            (x.start == clips[i].start || x.start == clips[i + 1].start).then_some((x.kind, x.track, i))
        };
        let Some(first) = pair(self, r).filter(|_| !self.locked(r.kind, r.track)) else { return false };
        let i = first.2;
        let ends = [i, i + 1].map(|i| ClipRef { start: self.tracks(r.kind)[r.track].clips[i].start, ..r });
        let mut pairs: Vec<_> = ends.into_iter().flat_map(|x| self.with_links(x)).filter_map(|x| pair(self, x)).collect();
        pairs.sort_by_key(|p| (p.0 == Kind::Audio, p.1));
        pairs.dedup();
        let (mut lo, mut hi) = (i64::MIN, i64::MAX);
        for &(kind, track, i) in &pairs {
            let (a, b) = (&self.tracks(kind)[track].clips[i], &self.tracks(kind)[track].clips[i + 1]);
            lo = lo.max((min_len - a.len()).max(-b.src_in));
            hi = hi.min((b.len() - min_len).min(a.rate.room(media_len(a.media)) - a.src_out));
        }
        let d = (t - cut).clamp(lo.min(0), hi.max(0));
        for (kind, track, i) in pairs {
            let clips = &mut self.tracks_mut(kind)[track].clips;
            clips[i].src_out += d;
            clips[i + 1].start += d;
            clips[i + 1].src_in += d;
        }
        true
    }

    /// Slip: show another part of the source (`d` later) without moving the clip or changing its length.
    pub fn slip(&mut self, r: ClipRef, d: i64, media_len: impl Fn(usize) -> i64) {
        let refs = self.with_links(r);
        let (mut lo, mut hi) = (i64::MIN, i64::MAX);
        for k in refs.iter().filter_map(|&x| self.get(x)) {
            (lo, hi) = (lo.max(-k.src_in), hi.min(k.rate.room(media_len(k.media)) - k.src_out));
        }
        let d = d.clamp(lo.min(0), hi.max(0));
        for x in refs {
            if let Some(k) = self.get_mut(x) {
                (k.src_in, k.src_out) = (k.src_in + d, k.src_out + d);
            }
        }
    }

    /// Clips that touch each other on the first one's track change places with the clip next to them. Linked clips go
    /// along, and overwrite where they're longer. None if there's nothing next to them, or their track is locked.
    pub fn swap(&mut self, refs: &[ClipRef], right: bool) -> Option<Vec<ClipRef>> {
        let lead = *refs.first()?;
        let clips = &self.tracks(lead.kind)[lead.track].clips;
        let at: Vec<usize> = (0..clips.len()).filter(|&i| refs.contains(&ClipRef { start: clips[i].start, ..lead })).collect();
        let (first, last) = (*at.first()?, *at.last()?);
        let next = if right { last + 1 } else { first.checked_sub(1)? };
        let run = clips.get(first.min(next)..=last.max(next))?;
        if last - first + 1 != at.len() || run.windows(2).any(|w| w[0].end() != w[1].start) {
            return None;
        }
        let block = clips[last].end() - clips[first].start;
        let (by, back) = if right { (clips[next].len(), -block) } else { (-clips[next].len(), block) };
        if self.locked(lead.kind, lead.track) {
            return None;
        }
        let next = ClipRef { start: clips[next].start, ..lead };
        let on = |tl: &Self, r: ClipRef| if tl.solo.0 { vec![r] } else { tl.linked(r) };
        let mut moving: Vec<(ClipRef, i64)> = on(self, next).into_iter().map(|r| (r, back)).collect();
        for i in at {
            moving.extend(on(self, ClipRef { start: self.tracks(lead.kind)[lead.track].clips[i].start, ..lead }).into_iter().map(|r| (r, by)));
        }
        if moving.iter().any(|&(r, d)| r.start + d < 0) {
            return None;
        }
        let taken: Vec<(ClipRef, i64, Clip)> = moving.into_iter().filter_map(|(r, d)| Some((r, d, self.take(r)?))).collect();
        let mut out = Vec::new();
        for (r, d, c) in taken {
            let r = self.place(r.kind, r.track, Clip { start: c.start + d, ..c });
            if d == by {
                out.push(r);
            }
        }
        Some(out)
    }

    /// Slide: move a clip (and its links) by `d` with what it shows, while the clips touching it get longer and shorter
    /// to make up for it. Next to a gap it moves within the gap. Returns where the clip went.
    pub fn slide(&mut self, r: ClipRef, d: i64, media_len: impl Fn(usize) -> i64, min_len: i64) -> ClipRef {
        let refs = self.with_links(r);
        let (mut lo, mut hi, mut at) = (i64::MIN, i64::MAX, Vec::new());
        for &x in &refs {
            let clips = &self.tracks(x.kind)[x.track].clips;
            let Some(i) = clips.iter().position(|c| c.start == x.start) else { continue };
            let c = &clips[i];
            // One it's linked to moves along.
            let other = |k: &&Clip| !refs.contains(&ClipRef { start: k.start, ..x });
            let (before, after) = (i.checked_sub(1).map(|p| &clips[p]).filter(other), clips.get(i + 1).filter(other));
            let (left, right) = (before.filter(|b| b.end() == c.start), after.filter(|a| a.start == c.end()));
            lo = lo.max(left.map_or(before.map_or(0, Clip::end) - c.start, |b| min_len - b.len())).max(right.map_or(i64::MIN, |a| -a.src_in));
            hi = hi.min(left.map_or(i64::MAX, |b| b.rate.room(media_len(b.media)) - b.src_out)).min(right.map_or(after.map_or(i64::MAX, |a| a.start - c.end()), |a| a.len() - min_len));
            at.push((x, i, left.is_some(), right.is_some()));
        }
        let d = d.clamp(lo.min(0), hi.max(0));
        for (x, i, left, right) in at {
            let clips = &mut self.tracks_mut(x.kind)[x.track].clips;
            clips[i].start += d;
            if left {
                clips[i - 1].src_out += d;
            }
            if right {
                clips[i + 1].start += d;
                clips[i + 1].src_in += d;
            }
        }
        ClipRef { start: r.start + d, ..r }
    }

    /// Play a clip and its links at `speed` (negative: backwards); see `retime`.
    pub fn set_speed(&mut self, r: ClipRef, speed: f64, ripple: bool, media_len: impl Fn(usize) -> i64, snap: impl Fn(i64) -> i64) {
        let rate = |k: &Clip, media| if speed == 1.0 { Rate::default() } else { Rate { speed, from: if speed < 0.0 { media } else { 0 }, blend: k.rate.blend, keep_pitch: k.rate.keep_pitch, ..Rate::default() } };
        self.retime(r, rate, ripple, media_len, snap);
    }

    /// Give a clip and its links another rate (`rate`: from the clip and its file's length), showing the same part of
    /// the file, so they get longer or shorter. `ripple`: the clips after them move along, on the other tracks too; else a clip
    /// that grows stops at the next one. `snap` puts ends on frames.
    pub fn retime(&mut self, r: ClipRef, rate: impl Fn(&Clip, i64) -> Rate, ripple: bool, media_len: impl Fn(usize) -> i64, snap: impl Fn(i64) -> i64) {
        // Of several linked clips on its track the first: the others move away from it, not into what's before it.
        let r = self.with_links(r).into_iter().filter(|x| (x.kind, x.track) == (r.kind, r.track)).min_by_key(|x| x.start).unwrap_or(r);
        let Some(lead) = self.get(r).cloned() else { return };
        // The part of the file a clip plays; a held frame counts as playing on from there.
        let part = |c: &Clip| {
            let (a, b) = (c.rate.edge(c.src_in), c.rate.edge(c.src_out));
            if c.rate.speed == 0.0 { (a, a + c.len()) } else { (a.min(b).max(0), a.max(b)) }
        };
        // How far into the file, the way it will play, that part begins.
        let first = |c: &Clip, next: &Rate| (if next.speed < 0.0 { media_len(c.media) - part(c).1 } else { part(c).0 }) as f64;
        let (len, start) = (lead.len(), lead.start);
        let next = rate(&lead, media_len(lead.media));
        let (d, (from, to)) = (first(&lead, &next), part(&lead));
        let zero = next.time(d);
        let whole = next.time(d + (to - from) as f64) - zero;
        let same_way = lead.rate.speed * next.speed > 0.0;
        // Everything linked stretches around this clip's start as this clip does.
        let longer = |t: i64| {
            let new = if same_way { next.time(d + lead.rate.travel((lead.src_in + t) as f64) - lead.rate.travel(lead.src_in as f64)) - zero } else { t as f64 * whole / len.max(1) as f64 };
            new.round() as i64
        };
        let mut new: Vec<(ClipRef, i64, i64)> = (self.with_links(r).into_iter())
            .filter_map(|x| {
                let c = self.get(x)?;
                let a = if c.start == start { start } else { snap(start + longer(c.start - start)) };
                Some((x, a, snap(start + longer(c.end() - start))))
            })
            .collect();
        new.sort_by_key(|x| x.0.start);
        let mut tracks: Vec<(Kind, usize)> = new.iter().map(|x| (x.0.kind, x.0.track)).collect();
        tracks.sort_by_key(|t| (t.0 == Kind::Audio, t.1));
        tracks.dedup();
        // The last of them on a track.
        let last = |t: &(Kind, usize)| new.iter().rfind(|x| (x.0.kind, x.0.track) == *t);
        // One amount for every track, so what follows stays in step: the most any of them needs.
        let by = tracks.iter().filter_map(last).map(|&(x, a, b)| if b > a { b - self.get(x).map_or(b, Clip::end) } else { 0 }).max().unwrap_or(0);
        if ripple {
            let end = last(&(r.kind, r.track)).and_then(|x| self.get(x.0)).map_or(start + len, Clip::end);
            self.ripple(end, by, &tracks);
        }
        for (kind, track) in tracks {
            let clips = &mut self.tracks_mut(kind)[track].clips;
            let place = |c: &Clip| new.iter().find(|x| (x.0.kind, x.0.track, x.0.start) == (kind, track, c.start)).map(|x| (x.1, x.2));
            let places: Vec<_> = clips.iter().map(place).collect();
            let Some(i) = places.iter().position(|p| p.is_some()) else { continue };
            // Getting shorter each makes room for the next, getting longer each needs what the next leaves.
            let shorter = clips.iter().zip(&places).all(|(c, p)| p.is_none_or(|(a, b)| a <= c.start && b <= c.end()));
            let mut order: Vec<usize> = (i..clips.len()).collect();
            if !ripple && !shorter {
                order.reverse();
            }
            for i in order {
                let free = i.checked_sub(1).map_or(0, |p| clips[p].end());
                let Some((a, b)) = places[i] else {
                    if ripple {
                        clips[i].start = (clips[i].start + by).max(free);
                    }
                    continue;
                };
                // One that can't begin that early begins further on in its file, or it would come late.
                let (a, cut) = (a.max(free), (free - a).max(0));
                let b = if ripple { b } else if shorter { b.min(clips[i].end()) } else { b.min(clips.get(i + 1).map_or(i64::MAX, |n| n.start)) };
                if b <= a {
                    clips[i].start = clips[i].start.max(free);
                    continue; // too short to show even one frame at this speed
                }
                let media = media_len(clips[i].media);
                let next = rate(&clips[i], media);
                let at = next.time(first(&clips[i], &next)).round() as i64;
                let k = &mut clips[i];
                let was = std::mem::replace(&mut k.rate, next);
                k.src_in = (at + cut).min(k.rate.room(media) - (b - a)).max(0);
                (k.start, k.src_out) = (a, k.src_in + b - a);
                for key in &mut k.volume_keys.keys {
                    key.t = k.rate.when(was.file(key.t));
                }
                match was.speed * k.rate.speed < 0.0 {
                    true => k.volume_keys.turn_round(1),
                    false => k.volume_keys.keys.sort_by_key(|key| key.t),
                }
            }
        }
    }

    /// Give clips another rate: `f` does one of them with its links. With `ripple`, what comes after several that lie over
    /// each other moves once, to follow the last of them.
    pub fn retime_all(&mut self, refs: &[ClipRef], ripple: bool, f: impl Fn(&mut Self, ClipRef, bool)) {
        // (start, end, the one picked, it and its links)
        let mut groups: Vec<(i64, i64, ClipRef, Vec<ClipRef>)> = Vec::new();
        for &r in refs {
            let all = self.with_links(r);
            let clips = || all.iter().filter_map(|&x| self.get(x));
            let (Some(a), Some(b), false) = (clips().map(|c| c.start).min(), clips().map(Clip::end).max(), groups.iter().any(|g| g.3.contains(&r))) else { continue };
            groups.push((a, b, r, all));
        }
        groups.sort_by_key(|g| g.0);
        let mut end = 0;
        let over = groups.iter().any(|g| {
            let over = g.0 < end;
            end = end.max(g.1);
            over
        });
        // Something else lies between two linked clips on a track.
        let between = groups.iter().any(|g| {
            g.3.iter().any(|x| {
                let on = || g.3.iter().filter(|y| (y.kind, y.track) == (x.kind, x.track));
                let last = on().map(|y| y.start).max().unwrap_or(x.start);
                self.tracks(x.kind)[x.track].clips.iter().filter(|c| (x.start..=last).contains(&c.start)).count() > on().filter(|y| y.start >= x.start).count()
            })
        });
        if !ripple || !(over || between) {
            // Later ones first: the earlier ones move them.
            return groups.iter().rev().for_each(|g| f(self, g.2, ripple));
        }

        // How far things from `t` on go: they follow the last of the clips before them, wherever that ends now.
        let mut ends: Vec<(i64, i64)> = Vec::new(); // of each group, before and after
        let shift = |ends: &[(i64, i64)], t: i64| {
            let before = || ends.iter().filter(|e| e.0 <= t);
            before().map(|e| e.0).max().map_or(0, |was| before().map(|e| e.1).max().unwrap_or(was) - was)
        };
        let mut new: std::collections::HashMap<ClipRef, (usize, Clip)> = Default::default();
        let mut bare = Timeline { ripple_markers: false, markers: Vec::new(), ..self.clone() };
        for t in bare.video.iter_mut().chain(&mut bare.audio) {
            t.clips.clear();
        }
        for (n, (a, b, r, all)) in groups.iter().enumerate() {
            // By itself on a timeline, so nothing is in its way.
            let mut alone = bare.clone();
            let mut sorted = all.clone();
            sorted.sort_by_key(|x| x.start);
            for x in &sorted {
                alone.tracks_mut(x.kind)[x.track].clips.push(self.get(*x).unwrap().clone());
            }
            f(&mut alone, *r, true);
            let after = |i: usize| {
                let x: ClipRef = sorted[i];
                let nth = sorted[..i].iter().filter(|y| (y.kind, y.track) == (x.kind, x.track)).count();
                &alone.tracks(x.kind)[x.track].clips[nth]
            };
            // Right after others that are picked it stays there, also where their sound runs over the cut.
            let next = (0..sorted.len()).filter_map(|i| {
                let clips = &self.tracks(sorted[i].kind)[sorted[i].track].clips;
                let before = &clips[clips.partition_point(|c| c.start < sorted[i].start).checked_sub(1)?];
                let (m, was) = new.get(&ClipRef { start: before.start, ..sorted[i] })?;
                (*m != n && before.end() == sorted[i].start).then(|| was.end() - after(i).start)
            });
            let (by, mut to) = (next.max().unwrap_or_else(|| shift(&ends, *a)), 0);
            for (i, x) in sorted.iter().enumerate() {
                let mut c = after(i).clone();
                c.start += by;
                to = to.max(c.end());
                new.insert(*x, (n, c));
            }
            ends.push((*b, to));
        }

        // Every clip that may move, track by track, and which move together: linked ones that lie over each other.
        let auto = self.auto_tracks();
        let free = |t: &(Kind, usize)| auto.contains(t) || groups.iter().any(|g| g.3.iter().any(|x| (x.kind, x.track) == *t));
        let all = [Kind::Video, Kind::Audio].into_iter().flat_map(|k| (0..self.tracks(k).len()).map(move |i| (k, i)));
        let tracks: Vec<(Kind, usize)> = all.filter(|t| !self.locked(t.0, t.1)).collect();
        let (mut clips, mut rows): (Vec<Clip>, Vec<std::ops::Range<usize>>) = Default::default();
        let (mut linked, mut stays, mut old) = (std::collections::BTreeMap::<(bool, u64), Vec<usize>>::new(), Vec::new(), Vec::new());
        for &(kind, track) in &tracks {
            let first = clips.len();
            for c in &self.tracks(kind)[track].clips {
                let (i, picked) = (clips.len(), new.remove(&ClipRef { kind, track, start: c.start }));
                let key = picked.as_ref().map_or(if c.link == 0 { (false, u64::MAX - i as u64) } else { (false, c.link) }, |p| (true, p.0 as u64));
                linked.entry(key).or_default().push(i);
                stays.push(picked.is_none() && !free(&(kind, track)));
                old.push(picked.is_none());
                clips.push(picked.map_or_else(|| c.clone(), |p| p.1));
            }
            rows.push(first..clips.len());
        }
        let (mut units, mut unit): (Vec<Vec<usize>>, Vec<usize>) = (Vec::new(), vec![0; clips.len()]);
        for ((picked, _), mut on) in linked {
            on.sort_by_key(|&i| clips[i].start);
            let (from, mut end) = (units.len(), i64::MIN);
            for i in on {
                if clips[i].start >= end {
                    units.push(Vec::new());
                }
                end = end.max(clips[i].end());
                units.last_mut().unwrap().push(i);
                unit[i] = units.len() - 1;
            }
            for u in units[from..].iter().filter(|u| !picked && !u.iter().any(|&i| stays[i])) {
                let by = shift(&ends, u.iter().map(|&i| clips[i].start).max().unwrap());
                u.iter().for_each(|&i| clips[i].start += by);
            }
        }
        // Whatever would lie over the clip before it goes further, with its links. Where those push each other round in
        // circles, in the end each by itself.
        for round in 0.. {
            let mut moved = false;
            for row in &rows {
                let mut end = 0;
                for i in row.clone() {
                    let by = end - clips[i].start;
                    // Sound that begins before its picture, but not that early any more: the picture stays, as in `retime`.
                    if by > 0 && by < clips[i].len() && !old[i] && i > row.start && old[i - 1] && units[unit[i]].iter().any(|&u| clips[u].start >= end) {
                        (clips[i].start, clips[i].src_in) = (end, clips[i].src_in + by);
                    }
                    let by = end - clips[i].start;
                    if by > 0 {
                        moved = true;
                        let alone = [i];
                        let with = if round < 100 { &units[unit[i]][..] } else { &alone };
                        with.iter().for_each(|&i| clips[i].start += by);
                    }
                    end = clips[i].end();
                }
            }
            if !moved {
                break;
            }
        }
        for (&(kind, track), row) in tracks.iter().zip(rows) {
            self.tracks_mut(kind)[track].clips = clips[row].to_vec();
        }
        if self.ripple_markers {
            self.markers.iter_mut().for_each(|m| m.t += shift(&ends, m.t));
            self.markers.sort_by_key(|m| m.t);
        }
    }

    /// Hold the frame a clip shows at `t` for as long as the clip lasts. Its sound plays on.
    pub fn freeze(&mut self, r: ClipRef, t: i64) {
        if self.locked(r.kind, r.track) {
            return;
        }
        if let Some(c) = self.get_mut(r).filter(|c| c.rate.speed != 0.0) {
            let (len, first, at) = (c.len(), c.file_range().0, c.look_at(t));
            // With a Time Stretcher that's another one than the clip's own.
            let at = c.comp.as_ref().map_or(at, |c| c.shown_at(at));
            c.rate = Rate { speed: 0.0, from: at.max(0), keep_pitch: c.rate.keep_pitch, ..Rate::default() };
            (c.src_in, c.src_out) = (first, first + len); // where its keyframes are
        }
    }

    /// Give `refs` (and their links) what's asked for of the first copied clip of each kind. Not the speed, which
    /// changes how long clips are: `App::paste_attributes` does that.
    pub fn paste_attributes(&mut self, from: &Clipboard, refs: &[ClipRef], what: Attributes) {
        for r in refs.iter().flat_map(|&r| self.with_links(r)).collect::<Vec<_>>() {
            let Some((_, _, src)) = from.iter().find(|(k, ..)| *k == r.kind) else { continue };
            // A caption has no composition of its own.
            let Some(c) = self.get_mut(r).filter(|c| !c.caption && !src.caption) else { continue };
            match r.kind {
                Kind::Video => {
                    // Keyframes are in source time: keep them at the same place in the clip.
                    let (d, was, now) = (c.file_range().0 - src.file_range().0, src.first(), c.first());
                    if what.blend {
                        c.blend = src.blend;
                    }
                    if what.zoom {
                        c.zoom = src.zoom;
                    }
                    let mut theirs = src.comp.clone();
                    if let Some(comp) = theirs.as_mut().filter(|c| (d != 0 || was != now) && c.nodes.iter().any(|n| n.animated() || matches!(n.op, Op::Clip { .. } | Op::Stretch { .. }))) {
                        Arc::make_mut(comp).nodes.iter_mut().for_each(|n| n.shift(d, was, now));
                    }
                    let (new, other) = if what.effects { (theirs, c.comp.take()) } else { (c.comp.take(), theirs) };
                    c.comp = match (new, other) {
                        (None, None) => None,
                        (new, _) if what.effects == what.inspector => new,
                        (new, other) => {
                            let mut comp = new.as_deref().cloned().unwrap_or_default();
                            comp.copy_inspector(&other.as_deref().cloned().unwrap_or_default());
                            Some(Arc::new(comp))
                        }
                    };
                    if what.grade {
                        let own = c.media == src.media;
                        c.grade = src.grade.clone().map(|g| if own { g } else { Arc::new(Grade::clone(&g).portable()) }).filter(|g| **g != Grade::default());
                    }
                    if what.speed && c.rate.is_slow() {
                        c.rate.blend = src.rate.blend;
                    }
                }
                Kind::Audio => {
                    if what.volume {
                        let d = c.src_in - src.src_in;
                        (c.volume, c.volume_keys) = (src.volume, src.volume_keys.clone());
                        c.volume_keys.keys.iter_mut().for_each(|k| k.t += d);
                    }
                    if what.pan {
                        c.pan = src.pan;
                    }
                    if what.eq {
                        c.eq = src.eq;
                    }
                    if what.clean {
                        c.clean = src.clean;
                    }
                    if what.sound_fx {
                        c.sound_fx = src.sound_fx.clone();
                    }
                }
            }
            if what.fades {
                (c.fade_in, c.fade_out) = (src.fade_in.min(c.len()), src.fade_out.min(c.len()));
            }
        }
    }

    /// Drag a clip's edge (and its links') toward `t`. Every linked clip's edge moves by the same amount,
    /// kept inside its media and its neighbours and no shorter than `min_len`. Returns the clip's new ref.
    pub fn trim(&mut self, r: ClipRef, left: bool, t: i64, media_len: impl Fn(usize) -> i64, min_len: i64) -> ClipRef {
        let Some(c) = self.get(r).cloned() else { return r };
        let refs = self.with_links(r);
        let want = t - if left { c.start } else { c.end() };
        // The range the edge may move by (negative = earlier), over every linked clip.
        let (mut lo, mut hi) = (i64::MIN, i64::MAX);
        for x in &refs {
            let clips = &self.tracks(x.kind)[x.track].clips;
            let Some(i) = clips.iter().position(|k| k.start == x.start) else { continue };
            let k = &clips[i];
            let room = (k.len() - min_len).max(0);
            if left {
                let prev = if i > 0 { clips[i - 1].end() } else { 0 };
                lo = lo.max((prev - k.start).max(-k.src_in));
                hi = hi.min(room);
            } else {
                let next = clips.get(i + 1).map_or(i64::MAX, |n| n.start);
                lo = lo.max(-room);
                // A clip of a file that got shorter since may run past its end already.
                hi = hi.min((next - k.end()).min((k.rate.room(media_len(k.media)) - k.src_out).max(0)));
            }
        }
        let d = if lo > hi { 0 } else { want.clamp(lo.min(0), hi.max(0)).clamp(lo, hi) };
        let mut out = r;
        for x in refs {
            let clips = &mut self.tracks_mut(x.kind)[x.track].clips;
            if let Some(k) = clips.iter_mut().find(|k| k.start == x.start) {
                if left {
                    k.start += d;
                    k.src_in += d;
                } else {
                    k.src_out += d;
                }
                if x == r {
                    out = ClipRef { start: k.start, ..x };
                }
            }
        }
        out
    }

    /// What shows at each moment, layer by layer from the top track down to the first one nothing shows
    /// through. `opaque`: a clip's picture fills the frame (its fades are looked at here).
    pub fn spans(&self, opaque: impl Fn(&Clip) -> bool, snap: impl Fn(i64) -> i64) -> Vec<Span<'_>> {
        let tracks: Vec<(&Track, Vec<Cut>)> = self.video.iter().rev().filter(|t| !t.off).map(|t| (t, t.cuts(&snap))).collect();
        let mut edges = vec![0, self.duration()];
        for (t, cuts) in &tracks {
            for c in &t.clips {
                edges.extend([c.start, c.end()]);
                if let [_, fin, _, fout] = c.fade()
                    && fin + fout > 0
                {
                    edges.extend([c.start + fin, c.end() - fout]);
                }
            }
            edges.extend(cuts.iter().flat_map(|c| [c.start, c.end]));
        }
        edges.sort();
        edges.dedup();
        let mut out: Vec<Span> = Vec::new();
        for w in edges.windows(2) {
            let (a, b) = (w[0], w[1]);
            let mut layers = Vec::new();
            for (t, cuts) in &tracks {
                // Fading (or a clip that isn't there) lets the tracks below show.
                let solid = |c: Option<&Clip>| c.is_some_and(|c| opaque(c) && { let [_, fin, _, fout] = c.fade(); a >= c.start + fin && b <= c.end() - fout });
                if let Some(cut) = cuts.iter().find(|c| c.start <= a && a < c.end) {
                    layers.push(Shown { clip: cut.to, cut: Some(*cut) });
                    if solid(cut.to) && solid(cut.from) && cut.trans.fx.covers() {
                        break;
                    }
                } else if let Some(c) = t.clips.iter().find(|c| !c.disabled && c.start <= a && a < c.end()) {
                    layers.push(Shown { clip: Some(c), cut: None });
                    if solid(Some(c)) {
                        break;
                    }
                }
            }
            match out.last_mut() {
                Some(p) if p.layers.len() == layers.len() && p.layers.iter().zip(&layers).all(|(x, y)| x.same(y)) => p.len += b - a,
                _ => out.push(Span { start: a, len: b - a, layers }),
            }
        }
        out
    }

    /// Stretches of picture clips that show something of their file that's shown elsewhere too: by clip, from and to where on
    /// the timeline. `counts`: whether a pool item has pictures that can repeat. Held frames don't count.
    pub fn repeats(&self, frame: i64, counts: impl Fn(usize) -> bool) -> Vec<(ClipRef, i64, i64)> {
        let mut files: std::collections::HashMap<usize, Vec<(ClipRef, &Clip)>> = Default::default();
        for (track, t) in self.video.iter().enumerate().filter(|t| !t.1.off) {
            for c in t.clips.iter().filter(|c| !c.disabled && c.rate.speed != 0.0 && counts(c.media)) {
                files.entry(c.media).or_default().push((ClipRef { kind: Kind::Video, track, start: c.start }, c));
            }
        }
        let mut out = Vec::new();
        for clips in files.values().filter(|c| c.len() > 1) {
            // Walk through the file, counting the clips that show each part of it.
            let mut edges: Vec<(i64, i32)> = clips.iter().flat_map(|(_, c)| { let (a, b) = c.file_range(); [(a, 1), (b, -1)] }).collect();
            edges.sort();
            let (mut twice, mut n): (Vec<(i64, i64)>, i32) = (Vec::new(), 0);
            for (t, d) in edges {
                match (n, n + d) {
                    (1, 2) => twice.push((t, t)),
                    (2, 1) => twice.last_mut().unwrap().1 = t,
                    _ => {}
                }
                n += d;
            }
            // Clips that follow on in the file may overlap by a rounding.
            twice.retain(|(a, b)| b - a > frame / 2);
            for (r, c) in clips {
                let (a, b) = c.file_range();
                for (x, y) in twice.iter().map(|&(x, y)| (x.max(a), y.min(b))).filter(|(x, y)| y > x) {
                    let (p, q) = (c.when(x), c.when(y));
                    out.push((*r, p.min(q).max(c.start), p.max(q).min(c.end())));
                }
            }
        }
        out
    }

    /// Each unmuted audio track as pieces with gaps, all spanning the whole timeline. During a cross fade both
    /// clips sound, so a track with some plays as two streams that take turns.
    pub fn audio_pieces(&self) -> Vec<Vec<Piece>> {
        let dur = self.duration();
        let solo = self.audio.iter().any(|t| t.solo);
        let mut all = Vec::new();
        for t in self.audio.iter().filter(|t| !self.main_off && !t.off && !t.clips.is_empty() && (!solo || t.solo)) {
            let cuts = t.cuts(|t| t);
            // Turning every track down by the main fader is the same as turning their sum down.
            let level = t.volume + self.main_db;
            let on = (t.eq.is_some() || t.fx.iter().any(|f| !f.off)).then(|| Arc::new(TrackSound { fx: t.fx.clone(), eq: t.eq, volume: level, pan: t.pan }));
            let (volume, pan) = if on.is_some() { (0.0, 0.0) } else { (level, t.pan) };
            let mut lanes = [(Vec::new(), 0), (Vec::new(), 0)];
            let mut lane = 0;
            for c in t.clips.iter().filter(|c| !c.disabled) {
                let (mut a, mut b, mut cross) = (c.start, c.end(), [None, None]);
                let src = |t: i64| c.src_in + t - c.start;
                for cut in &cuts {
                    let kind = |cut: &Cut| Some((cut.trans.fx.name.clone(), src(cut.start), src(cut.end)));
                    if cut.to.is_some_and(|x| x.start == c.start) {
                        (a, cross[0]) = (cut.start, kind(cut));
                        lane ^= cut.from.is_some() as usize;
                    } else if cut.from.is_some_and(|x| x.start == c.start) {
                        (b, cross[1]) = (cut.end, kind(cut));
                    }
                }
                // Nothing to hear before the source starts: that part stays silent.
                a = a.max(c.start - c.src_in);
                let (out, at) = &mut lanes[lane];
                if a > *at {
                    out.push(Piece { len: a - *at, ..Piece::default() });
                }
                out.push(Piece { media: Some(c.media), src_in: src(a), len: b - a, volume: volume + if c.volume_keys.is_empty() { c.volume } else { 0.0 }, volume_keys: c.volume_keys.clone(), pan: (c.pan + pan).clamp(-1.0, 1.0), fade: c.fade(), sound_fx: c.sound_fx.clone(), clean: c.clean, eq: c.eq, rate: c.rate.clone(), cross, ..Piece::default() });
                *at = b;
            }
            let [first, second] = lanes;
            for (i, (mut out, at)) in [first, second].into_iter().enumerate() {
                if i == 1 && out.is_empty() {
                    continue;
                }
                if dur > at {
                    out.push(Piece { len: dur - at, ..Piece::default() });
                }
                out.iter_mut().for_each(|p: &mut Piece| p.track = on.clone());
                all.push(out);
            }
        }
        all
    }

    /// Every clip on tracks with Auto Select on starting at or after `t` (forward), or ending at or before it.
    pub fn select_from(&self, t: i64, forward: bool) -> Vec<ClipRef> {
        let mut out = Vec::new();
        for (kind, track) in self.auto_tracks() {
            for c in self.tracks(kind)[track].clips.iter().filter(|c| if forward { c.start >= t } else { c.end() <= t }) {
                out.push(ClipRef { kind, track, start: c.start });
            }
        }
        out
    }

    /// The nearest marker after `t` (forward) or before it.
    pub fn next_marker(&self, t: i64, forward: bool) -> Option<i64> {
        let ts = self.markers.iter().map(|m| m.t);
        if forward { ts.filter(|&m| m > t).min() } else { ts.filter(|&m| m < t).max() }
    }

    /// The clip showing at `t`: the top visible, enabled video clip, else the first audio clip there. Tracks with Auto
    /// Select off don't count.
    pub fn clip_at(&self, t: i64) -> Option<ClipRef> {
        let find = |kind: Kind, rev: bool| {
            let tracks = self.tracks(kind);
            let order: Vec<usize> = if rev { (0..tracks.len()).rev().collect() } else { (0..tracks.len()).collect() };
            order.into_iter().filter(|&i| !tracks[i].off && !tracks[i].no_auto).find_map(|i| tracks[i].clips.iter().find(|c| !c.disabled && c.start <= t && t < c.end()).map(|c| ClipRef { kind, track: i, start: c.start }))
        };
        find(Kind::Video, true).or_else(|| find(Kind::Audio, false))
    }

    /// Copies of `refs` (and the clips linked to them), timed from the earliest.
    pub fn copy(&self, refs: &[ClipRef]) -> Clipboard {
        let mut all: Vec<ClipRef> = refs.iter().flat_map(|&r| self.with_links(r)).collect();
        all.sort_by_key(|r| (r.kind == Kind::Audio, r.track, r.start));
        all.dedup();
        let first = all.iter().map(|r| r.start).min().unwrap_or(0);
        all.iter().filter_map(|&r| self.get(r).map(|c| (r.kind, r.track, Clip { start: c.start - first, ..c.clone() }))).collect()
    }

    /// What lies between `a` and `b` on tracks with Auto Select on, for `paste`.
    pub fn copy_range(&self, a: i64, b: i64) -> Clipboard {
        let mut t = self.clone();
        t.split_all(a);
        t.split_all(b);
        let inside = |(k, i): (Kind, usize)| t.tracks(k)[i].clips.iter().filter(|c| c.start >= a && c.end() <= b).map(move |c| (k, i, Clip { start: c.start - a, ..c.clone() })).collect::<Vec<_>>();
        t.auto_tracks().into_iter().flat_map(inside).collect()
    }

    /// Take that out, and with `ripple` close the room it leaves.
    pub fn remove_range(&mut self, a: i64, b: i64, ripple: bool) {
        for (k, i) in self.auto_tracks() {
            self.clear_range(k, i, a, b);
        }
        self.relink_cut(a, b);
        if ripple {
            self.ripple(b, a - b, &[]);
        }
    }

    /// Empty `a..b` on the tracks `on` and make it `len` long; what follows moves along on all tracks.
    pub fn resize_range(&mut self, a: i64, b: i64, len: i64, on: &[(Kind, usize)]) {
        for &(k, i) in on {
            self.clear_range(k, i, a, b);
        }
        self.relink_cut(a, b);
        let d = len - (b - a);
        self.ripple(b, d, on);
        for &(k, i) in on {
            self.tracks_mut(k)[i].clips.iter_mut().filter(|c| c.start >= b).for_each(|c| c.start += d);
        }
    }

    /// Lay copied clips down from `at` on the tracks they came from (added if missing, up to 16),
    /// overwriting what's there. Linked clips stay linked to each other, not to the originals. Clips
    /// for locked tracks are left out. Returns the new clips.
    pub fn paste(&mut self, clips: &Clipboard, at: i64) -> Vec<ClipRef> {
        let mut links = std::collections::HashMap::new();
        let mut out = Vec::new();
        // Tracks the pictures need go in first: they move the subtitles up.
        let (under, tracks) = (self.under_subtitles(Kind::Video), self.video.len());
        for (kind, track, _) in clips.iter().filter(|c| !c.2.caption && c.1 < 16) {
            while self.under_subtitles(*kind) <= *track {
                self.add_track(*kind);
            }
        }
        let up = self.video.len() - tracks;
        for (kind, track, c) in clips {
            if *track >= 16 {
                continue;
            }
            let track = &if c.caption && *track >= under { track + up } else { *track };
            if c.caption && !self.is_subtitles(*kind, *track) {
                continue; // `App::settle_captions` finds them a track
            }
            while self.tracks(*kind).len() <= *track {
                self.tracks_mut(*kind).push(Track::default());
            }
            if self.locked(*kind, *track) {
                continue;
            }
            let pair = clips.iter().filter(|o| o.2.link == c.link).count() > 1;
            let link = if c.link == 0 || !pair { 0 } else { *links.entry(c.link).or_insert_with(|| self.new_link()) };
            out.push(self.place(*kind, *track, Clip { start: at + c.start, link, ..c.clone() }));
        }
        for (_, _, c) in clips {
            self.relink_cut(at + c.start, at + c.end());
        }
        out
    }

    /// Returns the new marker's index.
    pub fn add_marker(&mut self, t: i64) -> usize {
        let name = format!("Marker {}", self.markers.len() + 1);
        self.put_marker(Marker { t, len: 0, name, note: String::new(), color: 0 })
    }

    /// Markers stay in order. Returns its index.
    pub fn put_marker(&mut self, m: Marker) -> usize {
        let at = self.markers.partition_point(|k| k.t < m.t);
        self.markers.insert(at, m);
        at
    }

    /// Clip edges on tracks that don't have Auto Select off, for jump-to-edit.
    pub fn edit_points(&self) -> Vec<i64> {
        let mut v: Vec<i64> = self.video.iter().chain(&self.audio).filter(|t| !t.no_auto).flat_map(|t| &t.clips).flat_map(|c| [c.start, c.end()]).collect();
        v.push(0);
        v.sort();
        v.dedup();
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The picture as pieces, every clip taken as opaque: the top one wins.
    fn pieces(t: &Timeline) -> Vec<Piece> {
        let piece = |s: Span| match s.layers.first().and_then(|l| l.clip) {
            Some(c) => Piece { media: Some(c.media), src_in: c.src_in + s.start - c.start, len: s.len, comp: c.comp.clone(), grade: c.grade.clone(), fade: c.fade(), ..Piece::default() },
            None => Piece { len: s.len, ..Piece::default() },
        };
        t.spans(|_| true, |t| t).into_iter().map(piece).collect()
    }

    fn clip(media: usize, start: i64, src_in: i64, src_out: i64, link: u64) -> Clip {
        Clip { media, start, src_in, src_out, link, ..Clip::default() }
    }

    /// V1: [0..10) media 0, gap, [20..30) media 1; A1 linked to both.
    fn tl() -> Timeline {
        let mut t = Timeline::default();
        t.place(Kind::Video, 0, clip(0, 0, 0, 10, 1));
        t.place(Kind::Audio, 0, clip(0, 0, 0, 10, 1));
        t.place(Kind::Video, 0, clip(1, 20, 5, 15, 2));
        t.place(Kind::Audio, 0, clip(1, 20, 5, 15, 2));
        t.next_link = 2;
        t
    }

    fn v(t: &Timeline) -> Vec<(i64, i64, i64)> {
        t.video[0].clips.iter().map(|c| (c.start, c.src_in, c.src_out)).collect()
    }

    #[test]
    fn volume_keys_follow_the_source() {
        let mut c = Clip { src_in: 2 * SEC, src_out: 6 * SEC, volume: -6.0, ..Clip::default() };
        assert_eq!(c.add_volume_key(3 * SEC), 0);
        assert_eq!((c.volume_at(0), c.volume_at(9 * SEC)), (-6.0, -6.0), "one key changes nothing by itself");
        c.set_volume(5 * SEC, -26.0);
        assert_eq!((c.volume_at(4 * SEC), c.volume), (-16.0, -6.0), "a straight line between keys");
        // Pasted onto a clip that starts elsewhere in its source, keys keep their place in the clip.
        let mut t = Timeline::default();
        t.place(Kind::Audio, 0, c.clone());
        t.place(Kind::Audio, 0, Clip { start: 10 * SEC, src_out: 4 * SEC, ..Clip::default() });
        let to = ClipRef { kind: Kind::Audio, track: 0, start: 10 * SEC };
        t.paste_attributes(&vec![(Kind::Audio, 0, c.clone())], &[to], Attributes::default());
        assert_eq!(t.get(to).unwrap().volume_at(2 * SEC), -16.0);
        // Both halves of a cut sound as before, and the last key leaves its level behind.
        t.split(ClipRef { start: 0, ..to }, 2 * SEC);
        assert_eq!(t.get(ClipRef { start: 2 * SEC, ..to }).unwrap().volume_at(5 * SEC), -26.0);
        c.remove_volume_key(3 * SEC);
        c.remove_volume_key(5 * SEC);
        assert!(c.volume_keys.is_empty() && c.volume == -26.0);
    }

    #[test]
    fn fades_ramp_and_split_between_halves() {
        assert_eq!(fade_gain(5, [0, 10, 100, 0]), 0.5);
        assert_eq!(fade_gain(95, [0, 0, 100, 20]), 0.25);
        assert_eq!(fade_gain(50, [0, 10, 100, 20]), 1.0);
        let mut t = Timeline::default();
        t.place(Kind::Video, 0, Clip { fade_in: 3, fade_out: 4, ..clip(0, 0, 0, 20, 0) });
        t.split(ClipRef { kind: Kind::Video, track: 0, start: 0 }, 10);
        let c = &t.video[0].clips;
        assert_eq!((c[0].fade_in, c[0].fade_out, c[1].fade_in, c[1].fade_out), (3, 0, 0, 4));
        t.video[0].clips[0].disabled = true;
        assert_eq!(pieces(&t)[0].media, None, "a disabled clip shows nothing");
    }

    /// Picture and sound both selected (a box selection): each clip is deleted once, never its neighbour.
    #[test]
    fn ripple_delete_of_a_linked_pair_spares_the_next_clip() {
        let mut t = Timeline::default();
        for i in 0..3 {
            for kind in [Kind::Video, Kind::Audio] {
                t.place(kind, 0, clip(i as usize, i * 10, 0, 10, i as u64 + 1));
            }
        }
        t.ripple_delete(&[ClipRef { kind: Kind::Video, track: 0, start: 0 }, ClipRef { kind: Kind::Audio, track: 0, start: 0 }]);
        for tr in [&t.video[0], &t.audio[0]] {
            assert_eq!(tr.clips.iter().map(|c| (c.media, c.start)).collect::<Vec<_>>(), [(1, 0), (2, 10)]);
        }
    }

    #[test]
    fn ripple_roll_and_slip_trims() {
        let abc = || {
            let mut t = Timeline::default();
            for i in 0..3 {
                for kind in [Kind::Video, Kind::Audio] {
                    t.place(kind, 0, clip(i as usize, i * 10, 5, 15, i as u64 + 1));
                }
            }
            t
        };
        let row = |t: &Timeline, k: Kind| t.tracks(k)[0].clips.iter().map(|c| (c.start, c.src_in, c.src_out)).collect::<Vec<_>>();
        let at = |start| ClipRef { kind: Kind::Video, track: 0, start };
        let media = |_: usize| 18;
        let check = |t: &Timeline, want: [(i64, i64, i64); 3]| {
            assert_eq!(row(t, Kind::Video), want);
            assert_eq!(row(t, Kind::Audio), want, "the sound follows");
        };
        let mut t = abc();
        t.ripple_trim(&[at(10)], false, 16, media, 1); // 4 shorter: the last clip closes up
        check(&t, [(0, 5, 15), (10, 5, 11), (16, 5, 15)]);
        let mut t = abc();
        t.ripple_trim(&[at(10)], false, 99, media, 1); // longer, as far as the media goes
        check(&t, [(0, 5, 15), (10, 5, 18), (23, 5, 15)]);
        let mut t = abc();
        t.ripple_trim(&[at(10)], true, 13, media, 1); // starts 3 later in the source, stays put
        check(&t, [(0, 5, 15), (10, 8, 15), (17, 5, 15)]);
        let mut t = abc();
        assert!(t.roll(at(10), true, 12, media, 1));
        check(&t, [(0, 5, 17), (12, 7, 15), (20, 5, 15)]);
        assert!(t.roll(at(0), false, -50, media, 1), "from the other side of the cut, down to one tick");
        check(&t, [(0, 5, 10), (5, 0, 15), (20, 5, 15)]);
        assert!(!t.roll(at(0), true, 3, media, 1), "nothing before the first clip");
        let mut t = abc();
        t.slip(at(10), -99, media);
        check(&t, [(0, 5, 15), (10, 0, 10), (20, 5, 15)]);
        // Locked tracks stay out of it.
        let mut t = abc();
        t.video[0].locked = true;
        let before = t.clone();
        t.ripple_trim(&[at(10)], false, 12, media, 1);
        t.slip(at(10), 2, media);
        assert!(!t.roll(at(10), true, 12, media, 1));
        assert_eq!(t, before);
    }

    #[test]
    fn attributes_paste_without_moving_the_clip() {
        use crate::comp::{Comp, Op, Xform};
        let mut comp = Comp::new();
        let id = comp.add(Op::Transform(Xform::default()), [0.0, 0.0]);
        comp.node_mut(id).unwrap().toggle_key("Size", 2);
        let mut t = tl();
        t.video[0].clips[0].comp = Some(Arc::new(comp));
        t.video[0].clips[0].grade = Some(Arc::new(Grade { contrast: 1.5, smart: Some(Default::default()), ..Grade::default() }));
        t.audio[0].clips[0].volume = -6.0;
        let r = |start| ClipRef { kind: Kind::Video, track: 0, start };
        let copied = t.copy(&[r(0)]);
        let plain = t.clone();
        t.paste_attributes(&copied, &[r(20)], Attributes::default());
        let c = &t.video[0].clips[1];
        assert_eq!((c.media, c.start, c.src_in, c.grade.as_ref().unwrap().contrast), (1, 20, 5, 1.5));
        assert_eq!(c.comp.as_ref().unwrap().node(id).unwrap().anim["Size"].keys[0].t, 7, "two ticks into the clip, as copied");
        assert!(c.grade.as_ref().unwrap().smart.is_none(), "a mask of the other file's picture stays behind");
        assert_eq!(t.audio[0].clips[1].volume, -6.0);

        // Only some of it. The clip has a place of its own; the copied one a keyed transform node and no place.
        let none = Attributes { effects: false, inspector: false, grade: false, blend: false, zoom: false, volume: false, pan: false, eq: false, clean: false, sound_fx: false, ..Default::default() };
        let mut own = Comp::new();
        let place = own.inspector();
        if let Op::Inspector(f) = &mut own.node_mut(place).unwrap().op {
            f.xform.size = 0.5;
        }
        t = plain;
        t.video[0].clips[1].comp = Some(Arc::new(own));
        let mine = t.clone();
        let size = |t: &Timeline| t.video[0].clips[1].comp.as_ref().unwrap().nodes.iter().find_map(|n| if let Op::Inspector(f) = &n.op { Some(f.xform.size) } else { None });
        let keyed = |t: &Timeline| t.video[0].clips[1].comp.as_ref().unwrap().nodes.iter().any(|n| n.anim.contains_key("Size"));
        t.paste_attributes(&copied, &[r(20)], none);
        assert_eq!(t, mine);
        t.paste_attributes(&copied, &[r(20)], Attributes { effects: true, ..none });
        assert_eq!((size(&t), keyed(&t), t.audio[0].clips[1].volume), (Some(0.5), true, 0.0));
        assert!(t.video[0].clips[1].grade.is_none());
        t = mine.clone();
        t.paste_attributes(&copied, &[r(20)], Attributes { inspector: true, volume: true, ..none });
        assert_eq!((size(&t), keyed(&t), t.audio[0].clips[1].volume), (Some(1.0), false, -6.0));

        // Removing pool item 0 leaves only item 1's clips on the clipboard, renumbered.
        let mut copied = t.copy(&[r(0), r(20)]);
        forget_media(&mut copied, 0);
        assert_eq!(copied.iter().map(|c| c.2.media).collect::<Vec<_>>(), [0, 0]);
    }

    /// Dropping a clip in the middle of a linked pair leaves two separate pairs, not four clips in one link.
    #[test]
    fn overwriting_the_middle_of_a_pair_leaves_two_pairs() {
        let mut t = Timeline::default();
        t.next_link = 9;
        for kind in [Kind::Video, Kind::Audio] {
            t.place(kind, 0, clip(0, 0, 0, 30, 1));
        }
        for kind in [Kind::Video, Kind::Audio] {
            t.place(kind, 0, clip(1, 10, 0, 10, 2));
        }
        t.relink_cut(10, 20);
        let links = |k: Kind| t.tracks(k)[0].clips.iter().map(|c| c.link).collect::<Vec<_>>();
        assert_eq!(links(Kind::Video), links(Kind::Audio));
        assert!(links(Kind::Video)[0] == 1 && links(Kind::Video)[2] > 9);
        // Only the picture overwritten: the sound still spans both halves, so all of it stays linked.
        let mut t = Timeline::default();
        for kind in [Kind::Video, Kind::Audio] {
            t.place(kind, 0, clip(0, 0, 0, 30, 1));
        }
        t.place(Kind::Video, 0, clip(1, 10, 0, 10, 2));
        t.relink_cut(10, 20);
        assert_eq!(t.video[0].clips[2].link, 1);
    }

    #[test]
    fn place_overwrites_what_is_under_it() {
        let mut t = tl();
        t.place(Kind::Video, 0, clip(2, 5, 100, 120, 0)); // covers 5..25
        assert_eq!(v(&t), vec![(0, 0, 5), (5, 100, 120), (25, 10, 15)]);
        // Dropping inside a clip leaves both sides.
        let mut t = tl();
        t.place(Kind::Video, 0, clip(2, 3, 0, 2, 0));
        assert_eq!(v(&t), vec![(0, 0, 3), (3, 0, 2), (5, 5, 10), (20, 5, 15)]);
    }

    #[test]
    fn split_keeps_links_paired() {
        let mut t = tl();
        assert!(t.split(ClipRef { kind: Kind::Video, track: 0, start: 0 }, 4));
        assert_eq!(v(&t), vec![(0, 0, 4), (4, 4, 10), (20, 5, 15)]);
        let a: Vec<_> = t.audio[0].clips.iter().map(|c| (c.start, c.link)).collect();
        assert_eq!(a[0].1, 1, "left halves keep the old link");
        assert_eq!(a[1].1, t.video[0].clips[1].link, "right halves share a new link");
        assert_ne!(a[1].1, 1);
        assert!(!t.split(ClipRef { kind: Kind::Video, track: 0, start: 4 }, 4), "an edge is not a split");
        assert!(t.split_all(25));
        assert_eq!(t.video[0].clips.len(), 4);
        assert_eq!(t.audio[0].clips.len(), 4);
    }

    #[test]
    fn lift_and_ripple_delete() {
        let mut t = tl();
        t.remove(&[ClipRef { kind: Kind::Audio, track: 0, start: 0 }]);
        assert_eq!(v(&t), vec![(20, 5, 15)], "the linked video went too");
        assert_eq!(t.duration(), 30, "lift leaves the gap");
        let mut t = tl();
        t.ripple_delete(&[ClipRef { kind: Kind::Video, track: 0, start: 0 }]);
        assert_eq!(v(&t), vec![(10, 5, 15)]);
        assert_eq!(t.audio[0].clips[0].start, 10, "audio rippled in sync");
    }

    #[test]
    fn subtitles_stay_on_top_and_to_themselves() {
        let mut t = tl();
        let mut words = clip(9, 0, 0, 10, 0);
        words.caption = true;
        t.video.push(Track { subtitle: Some(Default::default()), clips: vec![words.clone()], ..Track::default() });
        let first = ClipRef { kind: Kind::Video, track: 0, start: 0 };
        let same = t.clone();
        assert_eq!(t.move_clips(&[first], 0, 1, 0)[0], first);
        assert!(t == same, "a picture doesn't land among them");
        // Moved over them, it gets a new track under them.
        assert_eq!(t.move_clips(&[first], 0, 2, 0)[0], ClipRef { track: 1, ..first });
        assert!(t.video.len() == 3 && t.video[2].clips == [words.clone()] && t.is_subtitles(Kind::Video, 2));
        assert_eq!((t.add_track(Kind::Video), t.add_track(Kind::Audio), t.video[3].clips.len()), (2, 1, 1));
        // A caption moves anywhere, and other clips' looks aren't pasted on it.
        let to = t.move_clips(&[ClipRef { track: 3, ..first }], 5, -1, 0)[0];
        assert_eq!((to.track, to.start), (2, 5));
        let mut look = clip(1, 0, 0, 5, 0);
        look.comp = Some(Arc::new(Comp::new()));
        t.paste_attributes(&vec![(Kind::Video, 0, look)], &[to], Attributes::default());
        assert!(t.get(to).unwrap().comp.is_none());
    }

    #[test]
    fn move_with_links_and_overwrite() {
        let mut t = tl();
        let moved = t.move_clips(&[ClipRef { kind: Kind::Video, track: 0, start: 20 }], -15, 1, 0);
        assert!(moved.contains(&ClipRef { kind: Kind::Video, track: 1, start: 5 }));
        assert_eq!(t.video[1].clips[0].start, 5);
        assert_eq!(t.audio[0].clips.iter().map(|c| (c.start, c.src_in, c.src_out)).collect::<Vec<_>>(), vec![(0, 0, 5), (5, 5, 15)], "audio overwrote the first clip's tail");
        // Can't move before zero.
        let mut t = tl();
        t.move_clips(&[ClipRef { kind: Kind::Video, track: 0, start: 0 }], -50, 0, 0);
        assert_eq!(t.video[0].clips[0].start, 0);
    }

    #[test]
    fn trim_respects_media_and_neighbours() {
        let mut t = tl();
        let r = ClipRef { kind: Kind::Video, track: 0, start: 0 };
        t.trim(r, false, 100, |_| 40, 1); // right edge can't pass the next clip at 20
        assert_eq!(t.video[0].clips[0].src_out, 20);
        assert_eq!(t.audio[0].clips[0].src_out, 20, "linked audio trimmed too");
        let r2 = ClipRef { kind: Kind::Video, track: 0, start: 20 };
        let r2 = t.trim(r2, true, 0, |_| 40, 1); // left edge: src_in 5 lets it reach 15, neighbour ends at 20
        assert_eq!(r2.start, 20);
        let mut t = tl();
        let r2 = t.trim(ClipRef { kind: Kind::Video, track: 0, start: 20 }, true, 0, |_| 40, 1);
        assert_eq!((r2.start, t.get(r2).unwrap().src_in), (15, 0), "stops at the media's first frame");
        t.trim(r2, false, 16, |_| 40, 3);
        assert_eq!(t.get(r2).unwrap().len(), 3, "minimum length");
    }

    #[test]
    fn pieces_flatten_tracks_and_gaps() {
        let mut t = tl();
        t.place(Kind::Video, 1, clip(3, 8, 0, 4, 0)); // V2 over the cut, 8..12
        let p = pieces(&t);
        assert_eq!(
            p,
            vec![
                Piece { media: Some(0), src_in: 0, len: 8, ..Piece::default() },
                Piece { media: Some(3), src_in: 0, len: 4, ..Piece::default() },
                Piece { media: None, src_in: 0, len: 8, ..Piece::default() },
                Piece { media: Some(1), src_in: 5, len: 10, ..Piece::default() },
            ]
        );
        assert_eq!(p.iter().map(|p| p.len).sum::<i64>(), t.duration());
        t.video[1].off = true;
        assert_eq!(pieces(&t)[0], Piece { media: Some(0), src_in: 0, len: 10, ..Piece::default() }, "hidden tracks don't show");
        let a = t.audio_pieces();
        assert_eq!(a.len(), 1);
        assert_eq!(a[0][1], Piece { media: None, src_in: 0, len: 10, ..Piece::default() });
        t.audio[0].off = true;
        assert!(t.audio_pieces().is_empty(), "muted tracks are silent");
    }

    #[test]
    fn insert_space_shifts_everything_after() {
        let mut t = tl();
        t.insert_space(5, 7, &[(Kind::Video, 0)]);
        assert_eq!(v(&t), vec![(0, 0, 5), (12, 5, 10), (27, 5, 15)]);
        assert_eq!(t.audio[0].clips[1].start, 12, "the linked sound is cut too");
        assert_eq!(t.audio[0].clips[1].link, t.video[0].clips[1].link);
        // Music under the insert stays whole; a title after it moves along.
        let mut t = tl();
        t.place(Kind::Audio, 1, clip(3, 0, 0, 40, 0));
        t.place(Kind::Video, 1, clip(4, 22, 0, 3, 0));
        t.insert_space(5, 7, &[(Kind::Video, 0), (Kind::Audio, 0)]);
        assert_eq!((t.audio[1].clips.len(), t.audio[1].clips[0].start, t.video[1].clips[0].start), (1, 0, 29));
    }

    #[test]
    fn joining_takes_back_cuts_that_change_nothing() {
        let mut t = Timeline::default();
        for kind in [Kind::Video, Kind::Audio] {
            t.place(kind, 0, Clip { fade_out: 3, ..clip(0, 0, 5, 35, 1) });
        }
        t.next_link = 1;
        let whole = t.clone();
        let at = |start| ClipRef { kind: Kind::Video, track: 0, start };
        t.split_all(10);
        t.split_all(20);
        assert!(Timeline::through(&t.video[0].clips, 1) && !Timeline::through(&t.video[0].clips, 0));
        assert_eq!(t.clone().join(&[at(10)]), 4, "beside one clip, both halves");
        assert_eq!(t.join(&[at(0), at(10)]), 2, "between two");
        assert_eq!(t.video[0].clips.iter().map(|c| c.start).collect::<Vec<_>>(), [0, 20]);
        assert_eq!(t.join(&[at(0), at(20)]), 2);
        assert_eq!((&t.video, &t.audio), (&whole.video, &whole.audio), "as it was, fade included");
        // A cut that means something stays: other settings, a fade, a transition, another part of the file.
        t.split_all(10);
        for change in [|c: &mut Clip| c.volume = 1.0, |c: &mut Clip| c.fade_in = 2, |c: &mut Clip| c.trans_in = Some(Trans { fx: Fx::named("Cross Dissolve"), len: 4, align: 0 }), |c: &mut Clip| c.src_in += 1] {
            let mut t = t.clone();
            change(&mut t.video[0].clips[1]);
            assert_eq!(t.join(&[at(10)]), 1, "only the sound");
            assert_eq!(t.linked(at(0)).len(), 3, "both pictures belong to it");
        }
        t.video[0].locked = true;
        t.audio[0].locked = true;
        assert_eq!(t.join(&[at(10)]), 0);
    }

    #[test]
    fn swap_trades_places_with_the_neighbour() {
        // 0..10, 10..14, 14..20 with sound, a gap, then 30..35.
        let mut t = Timeline::default();
        for (i, (a, b)) in [(0, 10), (10, 14), (14, 20), (30, 35)].into_iter().enumerate() {
            for kind in [Kind::Video, Kind::Audio] {
                t.place(kind, 0, clip(i, a, 0, b - a, i as u64 + 1));
            }
        }
        let start = t.clone();
        let at = |start| ClipRef { kind: Kind::Video, track: 0, start };
        let order = |t: &Timeline, k: Kind| t.tracks(k)[0].clips.iter().map(|c| (c.media, c.start)).collect::<Vec<_>>();
        assert!(t.swap(&[at(10)], true).unwrap().contains(&at(16)));
        assert_eq!(order(&t, Kind::Video), [(0, 0), (2, 10), (1, 16), (3, 30)]);
        assert_eq!(order(&t, Kind::Audio), order(&t, Kind::Video));
        assert!(t.swap(&[at(16)], false).unwrap().contains(&at(10)));
        assert_eq!(t, start, "and back");
        // Two at once.
        t.swap(&[at(10), at(14)], false).unwrap();
        assert_eq!(order(&t, Kind::Video), [(1, 0), (2, 4), (0, 10), (3, 30)]);
        // Nothing there: at the start, beside a gap, clips that don't touch, a locked track. Locked sound stays.
        let mut t = start.clone();
        assert!(t.swap(&[at(0)], false).is_none() && t.swap(&[at(14)], true).is_none() && t.swap(&[at(0), at(14)], true).is_none());
        t.audio[0].locked = true;
        assert!(t.swap(&[at(10)], true).is_some() && order(&t, Kind::Audio) == order(&start, Kind::Audio));
        t.video[0].locked = true;
        assert!(t.swap(&[at(10)], true).is_none());
    }

    #[test]
    fn slide_moves_a_clip_between_its_neighbours() {
        let media = |_| 25;
        // Three touching clips with their sound: 0..10, 10..20, 20..30, showing 5..15 of 25.
        let base = || {
            let mut t = Timeline::default();
            for i in 0..3 {
                for kind in [Kind::Video, Kind::Audio] {
                    t.place(kind, 0, clip(i as usize, i * 10, 5, 15, i as u64 + 1));
                }
            }
            t
        };
        let at = |start| ClipRef { kind: Kind::Video, track: 0, start };
        let shape = |t: &Timeline, k: Kind| t.tracks(k)[0].clips.iter().map(|c| (c.start, c.src_in, c.src_out)).collect::<Vec<_>>();
        let mut t = base();
        assert_eq!(t.slide(at(10), 3, media, 1), at(13));
        assert_eq!(shape(&t, Kind::Video), [(0, 5, 18), (13, 5, 15), (23, 8, 15)]);
        assert_eq!(shape(&t, Kind::Audio), shape(&t, Kind::Video));
        // As far as the neighbours go: the one after has 5 before its start, the one before 10 past its end, and they
        // keep a frame.
        assert_eq!((base().slide(at(10), -99, media, 1), base().slide(at(10), 99, media, 1)), (at(5), at(19)));
        // Locked sound stays; beside a gap the clip moves inside it.
        let mut t = base();
        t.audio[0].locked = true;
        t.video[0].clips.remove(0);
        assert_eq!(t.slide(at(10), -4, media, 1), at(6));
        assert_eq!((shape(&t, Kind::Video), shape(&t, Kind::Audio)[1]), (vec![(6, 5, 15), (16, 1, 15)], (10, 5, 15)));
        t.video[0].clips.pop();
        assert_eq!((t.slide(at(6), -99, media, 1), t.slide(at(0), 50, media, 1)), (at(0), at(50)));
        // Two linked clips side by side move as one, whichever is taken.
        for from in [10, 20] {
            let mut t = Timeline::default();
            for (i, link) in [0, 9, 9, 0].into_iter().enumerate() {
                t.place(Kind::Video, 0, clip(i, i as i64 * 10, 5, 15, link));
            }
            assert_eq!(t.slide(at(from), 3, media, 1), at(from + 3));
            assert_eq!(shape(&t, Kind::Video), [(0, 5, 18), (13, 5, 15), (23, 5, 15), (33, 8, 15)]);
        }
    }

    /// Ripples take every track with Auto Select along, whole clips only, and never overlap anything.
    #[test]
    fn ripples_keep_all_tracks_in_step() {
        let starts = |t: &Timeline, k: Kind, i: usize| t.tracks(k)[i].clips.iter().map(|c| c.start).collect::<Vec<_>>();
        // V1/A1: 0..10, 10..20, 20..30. V2: titles over the second and third. A2: music under it all, then an effect.
        let base = || {
            let mut t = Timeline::default();
            for i in 0..3 {
                for kind in [Kind::Video, Kind::Audio] {
                    t.place(kind, 0, clip(i as usize, i * 10, 5, 15, i as u64 + 1));
                }
            }
            t.place(Kind::Video, 1, clip(4, 12, 0, 3, 0));
            t.place(Kind::Video, 1, clip(4, 24, 0, 3, 0));
            t.place(Kind::Audio, 1, clip(3, 0, 0, 28, 0));
            t.place(Kind::Audio, 1, clip(5, 29, 0, 1, 0));
            t
        };
        let v1 = |start| ClipRef { kind: Kind::Video, track: 0, start };
        let mut t = base();
        t.ripple_delete(&[v1(0)]);
        assert_eq!((starts(&t, Kind::Video, 0), starts(&t, Kind::Video, 1)), (vec![0, 10], vec![2, 14]));
        assert_eq!(starts(&t, Kind::Audio, 1), [0, 29], "the music isn't cut, and stops what comes after it");
        // Two at once, and a track that's out of it.
        let mut t = base();
        t.audio.remove(1);
        t.ripple_delete(&[v1(0), v1(10)]);
        assert_eq!((starts(&t, Kind::Audio, 0), starts(&t, Kind::Video, 1)), (vec![0], vec![12, 24]), "the first title is in the way");
        let mut t = base();
        t.video[1].no_auto = true;
        t.ripple_delete(&[v1(0)]);
        assert_eq!((starts(&t, Kind::Video, 0), starts(&t, Kind::Video, 1)), (vec![0, 10], vec![12, 24]));
        // A sound longer than its picture: both tracks close by the same amount.
        let mut t = base();
        t.audio[0].clips[0].src_out = 13;
        t.audio[0].clips[0].src_in = 5; // 0..8
        t.ripple_delete(&[v1(0)]);
        assert_eq!((starts(&t, Kind::Video, 0), starts(&t, Kind::Audio, 0)), (vec![2, 12], vec![2, 12]));
        // Trims: at the end what follows moves, at the start what lies over the clip too.
        let mut t = base();
        t.ripple_trim(&[v1(0)], false, 7, |_| 100, 1);
        assert_eq!((starts(&t, Kind::Video, 0), starts(&t, Kind::Video, 1), starts(&t, Kind::Audio, 0)), (vec![0, 7, 17], vec![9, 21], vec![0, 7, 17]));
        let mut t = base();
        t.ripple_trim(&[v1(10)], true, 11, |_| 100, 1);
        assert_eq!((starts(&t, Kind::Video, 0), starts(&t, Kind::Video, 1)), (vec![0, 10, 19], vec![11, 23]));
        // Linked clips on tracks that only follow stay together when one of them is stuck.
        let mut t = base();
        t.place(Kind::Video, 2, clip(6, 30, 0, 4, 9));
        t.place(Kind::Audio, 2, clip(6, 30, 0, 4, 9));
        t.place(Kind::Audio, 2, clip(6, 5, 0, 24, 0));
        t.ripple_delete(&[v1(0)]);
        assert_eq!((starts(&t, Kind::Video, 2), starts(&t, Kind::Audio, 2)), (vec![30], vec![5, 30]));
        // Sound that starts before its picture goes with it, though it's running at the edit.
        let mut t = Timeline::default();
        t.place(Kind::Video, 0, clip(0, 10, 0, 10, 1));
        t.place(Kind::Audio, 0, clip(0, 7, 0, 13, 1));
        t.close_gap(Kind::Video, 0, 0, 10);
        assert_eq!((starts(&t, Kind::Video, 0), starts(&t, Kind::Audio, 0)), (vec![0], vec![7]), "no room to stay together");
        t.video[0].clips[0].start = 10;
        t.insert_space(0, 5, &[(Kind::Video, 0)]);
        assert_eq!((starts(&t, Kind::Video, 0), starts(&t, Kind::Audio, 0)), (vec![15], vec![12]));
        t.place(Kind::Video, 0, clip(1, 10, 0, 5, 0));
        t.ripple_delete(&[v1(10)]);
        assert_eq!((starts(&t, Kind::Video, 0), starts(&t, Kind::Audio, 0)), (vec![10], vec![7]));
        // Gaps: one by itself, then all that are empty everywhere.
        let gaps = || {
            let mut t = tl(); // 0..10, 20..30
            t.place(Kind::Video, 0, clip(2, 40, 0, 10, 0));
            t.place(Kind::Audio, 1, clip(3, 5, 0, 7, 0)); // over part of the first gap
            t
        };
        let mut t = gaps();
        assert_eq!((t.gap_at(Kind::Video, 0, 10), t.gap_at(Kind::Video, 0, 9), t.gap_at(Kind::Video, 0, 60)), (Some((10, 20)), None, None));
        assert_eq!((t.next_gap(0, true), t.next_gap(12, true), t.next_gap(12, false)), (Some(10), Some(30), Some(10)));
        t.close_gap(Kind::Video, 0, 10, 20);
        assert_eq!((starts(&t, Kind::Video, 0), starts(&t, Kind::Audio, 0), starts(&t, Kind::Audio, 1)), (vec![0, 10, 30], vec![0, 10], vec![5]));
        let mut t = gaps();
        assert_eq!(t.close_gaps(), 2);
        assert_eq!((starts(&t, Kind::Video, 0), starts(&t, Kind::Audio, 0), starts(&t, Kind::Audio, 1)), (vec![0, 12, 22], vec![0, 12], vec![5]));
        // Markers stay unless they're told to move along.
        let mut t = base();
        for i in 0..3 {
            t.add_marker(i * 10 + 5);
        }
        let mut moved = Timeline { ripple_markers: true, ..t.clone() };
        t.ripple_delete(&[v1(0)]);
        moved.ripple_delete(&[v1(0)]);
        let at = |t: &Timeline| t.markers.iter().map(|m| m.t).collect::<Vec<_>>();
        assert_eq!((at(&t), at(&moved)), (vec![5, 15, 25], vec![5, 5, 15]));
        // Speed: the title over the clip after moves along.
        let mut t = base();
        t.set_speed(v1(0), 0.5, true, |_| 100, |t| t);
        assert_eq!((starts(&t, Kind::Video, 0), starts(&t, Kind::Video, 1)), (vec![0, 20, 30], vec![22, 34]));
        // Commands without a selection leave the track alone.
        let mut t = base();
        t.audio[1].no_auto = true;
        t.split_all(5);
        assert_eq!((t.video[0].clips.len(), t.audio[1].clips.len(), t.select_from(0, true).len()), (4, 2, 10));
    }

    #[test]
    fn copy_and_paste_clips() {
        let mut t = tl(); // V1 0..10 and A1 0..10, linked (link 1)
        t.place(Kind::Video, 0, clip(2, 30, 0, 5, 0));
        let board = t.copy(&[ClipRef { kind: Kind::Video, track: 0, start: 0 }]);
        assert_eq!(board.len(), 2, "the linked sound comes along");
        let new = t.paste(&board, 50);
        assert_eq!(new.len(), 2);
        let (v, a) = (t.get(new[0]).unwrap().clone(), t.get(new[1]).unwrap().clone());
        assert_eq!((v.start, v.end(), a.start), (50, 60, 50));
        assert!(v.link != 0 && v.link == a.link && v.link != 1, "linked to each other, not to the originals");
        // Pasting over a clip overwrites it; pasting to a missing track adds it.
        t.paste(&vec![(Kind::Video, 2, clip(2, 3, 0, 4, 0))], 31);
        assert_eq!(t.video.len(), 3);
        assert_eq!(t.video[0].clips.iter().find(|c| c.media == 2).map(|c| (c.start, c.end())), Some((30, 35)), "V1 untouched");
        let over = t.paste(&vec![(Kind::Video, 0, clip(3, 0, 0, 2, 0))], 31);
        assert_eq!(t.get(over[0]).map(|c| (c.start, c.end())), Some((31, 33)));
        assert_eq!(t.video[0].clips.iter().filter(|c| c.media == 2).map(|c| (c.start, c.end())).collect::<Vec<_>>(), vec![(30, 31), (33, 35)]);
        // Nothing lands on a locked track.
        t.audio[0].locked = true;
        assert_eq!(t.paste(&board, 100).len(), 1);
    }

    #[test]
    fn markers_clips_at_a_time_and_solo() {
        let mut t = tl();
        for m in [40, 10, 25] {
            t.add_marker(m);
        }
        assert_eq!((t.next_marker(10, true), t.next_marker(10, false), t.next_marker(40, true)), (Some(25), None, None));
        assert_eq!(t.next_marker(26, false), Some(25));
        t.place(Kind::Video, 1, clip(2, 4, 0, 3, 0));
        assert_eq!(t.clip_at(5), Some(ClipRef { kind: Kind::Video, track: 1, start: 4 }), "the top track wins");
        t.video[1].off = true;
        assert_eq!(t.clip_at(5).map(|r| r.track), Some(0), "hidden tracks don't count");
        assert_eq!(t.clip_at(500), None);
        t.audio.push(Track { clips: vec![clip(4, 0, 0, 10, 0)], ..Track::default() });
        assert_eq!(t.audio_pieces().len(), 2);
        t.audio[1].solo = true;
        let p = t.audio_pieces();
        assert_eq!((p.len(), p[0][0].media), (1, Some(4)), "only the soloed track is heard");
    }

    #[test]
    fn locked_tracks_are_never_edited() {
        let mut t = tl(); // V1 and A1, linked
        t.place(Kind::Video, 1, clip(2, 100, 0, 10, 0));
        t.audio[0].locked = true;
        let a1 = t.audio[0].clone();
        let v = ClipRef { kind: Kind::Video, track: 0, start: 0 };
        t.trim(v, false, 5, |_| 100, 1);
        t.split(ClipRef { kind: Kind::Video, track: 0, start: 20 }, 25);
        t.move_clips(&[ClipRef { kind: Kind::Video, track: 0, start: 20 }], 40, 0, 0);
        t.remove(&[ClipRef { kind: Kind::Audio, track: 0, start: 0 }]);
        t.ripple_delete(&[ClipRef { kind: Kind::Video, track: 0, start: 0 }]);
        assert_eq!(t.audio[0], a1, "the locked sound track didn't change");
        // A move can't land on a locked track either.
        t.video[1].locked = true;
        let v2 = t.video[1].clone();
        let r = t.video[0].clips[0].start;
        t.move_clips(&[ClipRef { kind: Kind::Video, track: 0, start: r }], 0, 1, 0);
        assert_eq!(t.video[1], v2);
        assert_eq!(t.video[0].clips.len(), 2, "it stayed on V1");
    }

    #[test]
    fn moving_a_group_past_the_bottom_track_keeps_its_shape() {
        let mut t = Timeline::default();
        t.place(Kind::Video, 0, clip(0, 0, 0, 10, 0));
        t.place(Kind::Video, 1, clip(1, 0, 0, 10, 0));
        let refs = [ClipRef { kind: Kind::Video, track: 0, start: 0 }, ClipRef { kind: Kind::Video, track: 1, start: 0 }];
        t.move_clips(&refs, 5, -1, 0);
        // Can't go below V1: the pair only moves in time, and neither overwrites the other.
        assert_eq!(t.video[0].clips.iter().map(|c| (c.media, c.start)).collect::<Vec<_>>(), vec![(0, 5)]);
        assert_eq!(t.video[1].clips.iter().map(|c| (c.media, c.start)).collect::<Vec<_>>(), vec![(1, 5)]);
    }

    /// Thousands of random edits; after each, every track must still be sorted, gap-free of overlaps,
    /// with valid clips, and nothing may panic.
    #[test]
    fn versions_keep_their_own_grades() {
        let look = |v: f32| Some(Arc::new(Grade { saturation: v, ..Grade::default() }));
        let mut c = Clip { grade: look(0.5), ..Clip::default() };
        c.add_version();
        assert_eq!((c.versions.len(), c.version, c.grade.clone()), (2, 1, look(0.5)), "a copy to go on from");
        c.grade = look(1.5);
        c.load_version(0);
        assert_eq!(c.grade, look(0.5));
        c.load_version(1);
        assert_eq!(c.grade, look(1.5));
        c.add_version();
        c.grade = None;
        c.remove_version(2);
        assert_eq!(c.versions.len(), 3, "the one in use stays");
        c.remove_version(0);
        assert_eq!((c.version, c.grade.is_none(), &*c.versions[1].name), (1, true, "Version 3"));
        c.load_version(0);
        assert_eq!(c.grade, look(1.5));
        c.add_version();
        assert_eq!(c.versions[2].name, "Version 4", "names stay apart");
    }

    #[test]
    fn repeated_frames_are_found() {
        let v = |start: i64| ClipRef { kind: Kind::Video, track: 0, start: start * SEC };
        let clip = |media, start: i64, a: i64, b: i64| clip(media, start * SEC, a * SEC, b * SEC, 0);
        let mut t = Timeline::default();
        t.place(Kind::Video, 0, clip(0, 0, 0, 100));
        t.place(Kind::Video, 0, clip(0, 100, 100, 200)); // runs on: nothing twice
        t.place(Kind::Video, 0, clip(1, 200, 0, 100)); // another file
        assert_eq!(t.repeats(SEC / 30, |_| true), []);
        // Backwards over 150..190 of the first file, which the second clip has too.
        t.place(Kind::Video, 0, Clip { rate: Rate { speed: -1.0, from: 190 * SEC, ..Rate::default() }, ..clip(0, 300, 0, 40) });
        let found = |t: &Timeline| {
            let mut r = t.repeats(SEC / 30, |m| m == 0);
            r.sort_by_key(|r| r.1);
            r.into_iter().map(|(r, a, b)| (r, (a + SEC / 2) / SEC, (b + SEC / 2) / SEC)).collect::<Vec<_>>()
        };
        assert_eq!(found(&t), [(v(100), 150, 190), (v(300), 300, 340)]);
        t.get_mut(v(300)).unwrap().disabled = true;
        assert!(found(&t).is_empty());
    }

    #[test]
    fn random_edits_keep_the_timeline_valid() {
        let mut seed = 0x2545F4914F6CDD1Du64;
        let mut rnd = move |n: i64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n.max(1) as u64) as i64
        };
        const MEDIA_LEN: i64 = 200;
        // The second is what captions are made of.
        let media_len = |m: usize| if m == 0 { MEDIA_LEN } else { 10_000 };
        let n: i32 = std::env::var("FUZZ").map_or(300, |v| v.parse().unwrap());
        for round in 0..n {
            let mut t = Timeline::default();
            let mut log = Vec::new();
            let (mut board, mut locks) = (Clipboard::new(), 0);
            let subtitles = || Track { subtitle: Some(Arc::default()), ..Track::default() };
            if round % 3 > 0 {
                t.video.push(subtitles());
            }
            for _ in 0..40 {
                let was = t.clone();
                let any = |t: &Timeline, r: &mut dyn FnMut(i64) -> i64| -> Option<ClipRef> {
                    let all: Vec<ClipRef> = [Kind::Video, Kind::Audio]
                        .into_iter()
                        .flat_map(|k| t.tracks(k).iter().enumerate().flat_map(move |(ti, tr)| tr.clips.iter().map(move |c| ClipRef { kind: k, track: ti, start: c.start })))
                        .collect();
                    (!all.is_empty()).then(|| all[r(all.len() as i64) as usize])
                };
                let op = rnd(32);
                match op {
                    0 | 1 => {
                        // Linked picture + sound, like dropping media.
                        let (start, a) = (rnd(300), rnd(MEDIA_LEN - 1));
                        let b = a + 1 + rnd(MEDIA_LEN - a - 1);
                        let link = t.new_link();
                        let tr = rnd(3) as usize;
                        log.push(format!("place {tr} {start} {a}..{b}"));
                        if !t.locked(Kind::Video, tr) && !t.locked(Kind::Audio, tr) {
                            t.place(Kind::Video, tr, clip(0, start, a, b, link));
                            t.place(Kind::Audio, tr, clip(0, start, a, b, link));
                        }
                    }
                    2 => {
                        if let Some(r) = any(&t, &mut rnd) {
                            let at = r.start + rnd(60) - 10;
                            t.split(r, at);
                            log.push(format!("split {r:?} {at}"));
                        }
                    }
                    3 => {
                        let at = rnd(400);
                        t.split_all(at);
                        log.push(format!("split_all {at}"));
                    }
                    4 => {
                        if let Some(r) = any(&t, &mut rnd) {
                            t.remove(&[r]);
                            log.push(format!("remove {r:?}"));
                        }
                    }
                    5 => {
                        if let Some(r) = any(&t, &mut rnd) {
                            let r2 = any(&t, &mut rnd).unwrap();
                            t.ripple_delete(&[r, r2]);
                            log.push(format!("ripple {r:?} {r2:?}"));
                        }
                    }
                    6 => {
                        let (at, len, on) = (rnd(400), 1 + rnd(50), [(Kind::Video, rnd(3) as usize), (Kind::Audio, rnd(3) as usize)]);
                        t.insert_space(at, len, &on);
                        log.push(format!("insert {at} {len} {on:?}"));
                    }
                    8 => {
                        if let Some(r) = any(&t, &mut rnd) {
                            let r2 = any(&t, &mut rnd).unwrap();
                            let (left, at) = (rnd(2) == 0, r.start + rnd(300) - 150);
                            log.push(format!("ripple trim {r:?} {r2:?} left={left} {at}"));
                            t.ripple_trim(&[r, r2], left, at, media_len, 1);
                        }
                    }
                    9 => {
                        let (kind, i) = (if rnd(2) == 0 { Kind::Video } else { Kind::Audio }, rnd(3) as usize);
                        if let Some(tr) = t.tracks_mut(kind).get_mut(i) {
                            tr.no_auto = !tr.no_auto;
                            log.push(format!("auto {kind:?}{i}"));
                        }
                    }
                    15 | 16 => {
                        // A caption, on a subtitle track that takes it.
                        if let Some(i) = t.video.iter().position(|t| t.subtitle.is_some() && !t.locked) {
                            let (start, len) = (rnd(300), 1 + rnd(40));
                            log.push(format!("caption V{i} {start}..{}", start + len));
                            t.place(Kind::Video, i, Clip { caption: true, ..clip(1, start, 0, len, 0) });
                        }
                    }
                    17 => {
                        let kind = if rnd(2) == 0 { Kind::Video } else { Kind::Audio };
                        let i = rnd(t.tracks(kind).len() as i64) as usize;
                        locks += 1;
                        let tr = &mut t.tracks_mut(kind)[i];
                        (tr.locked, tr.name) = (!tr.locked, format!("L{locks}"));
                        log.push(format!("lock {kind:?}{i} {}", tr.locked));
                    }
                    18 => {
                        // An edit placed on top of everything there.
                        let (start, link) = (rnd(300), t.new_link());
                        let (v, a) = (t.free_track(Kind::Video, start, start + 30), t.free_track(Kind::Audio, start, start + 30));
                        log.push(format!("on top {v:?} {a:?} {start}"));
                        if let (Some(v), Some(a)) = (v, a) {
                            for (k, i) in [(Kind::Video, v), (Kind::Audio, a)] {
                                let r = t.place(k, i, clip(0, start, 0, 30, link));
                                assert_eq!(t.tracks(k)[r.track].clips.iter().map(Clip::len).sum::<i64>(), was.tracks(k).get(i).filter(|t| t.subtitle.is_none()).map_or(0, |t| t.clips.iter().map(Clip::len).sum()) + 30, "round {round}: covers nothing\n{}", log.join("\n"));
                            }
                        }
                    }
                    19 => {
                        let kind = if rnd(2) == 0 { Kind::Video } else { Kind::Audio };
                        log.push(format!("add track {kind:?}"));
                        if t.tracks(kind).len() < 8 {
                            t.add_track(kind);
                        }
                    }
                    20 | 21 => {
                        if let Some(r) = any(&t, &mut rnd) {
                            let r2 = any(&t, &mut rnd).unwrap();
                            let (dt, dv, da) = (rnd(200) - 100, rnd(5) as isize - 2, rnd(5) as isize - 2);
                            log.push(format!("duplicate {r:?} {r2:?} {dt} {dv} {da}"));
                            t.duplicate(&[r, r2], dt, dv, da);
                        }
                    }
                    22 => {
                        if let Some(r) = any(&t, &mut rnd) {
                            let r2 = any(&t, &mut rnd).unwrap();
                            log.push(format!("copy {r:?} {r2:?}"));
                            board = t.copy(&[r, r2]);
                        }
                    }
                    23 | 24 => {
                        let at = rnd(300);
                        log.push(format!("paste at {at}: {:?}", board.iter().map(|c| (c.0, c.1, c.2.start, c.2.end(), c.2.caption)).collect::<Vec<_>>()));
                        t.paste(&board, at);
                    }
                    25 => {
                        let a = rnd(300);
                        let (b, ripple) = (a + 1 + rnd(80), rnd(2) == 0);
                        log.push(format!("range {a}..{b} ripple={ripple}"));
                        board = t.copy_range(a, b);
                        t.remove_range(a, b, ripple);
                    }
                    26 => {
                        let a = rnd(300);
                        let (b, len) = (a + 1 + rnd(80), 1 + rnd(80));
                        let on: Vec<_> = [(Kind::Video, 0), (Kind::Audio, 0)].into_iter().filter(|&(k, i)| !t.locked(k, i)).collect();
                        log.push(format!("resize {a}..{b} to {len}"));
                        t.resize_range(a, b, len, &on);
                    }
                    27 => {
                        if let Some(r) = any(&t, &mut rnd).filter(|&r| !t.get(r).unwrap().caption) {
                            let (speed, ripple) = ([0.25, 0.5, 1.0, 2.0, 4.0, -1.0, -2.0][rnd(7) as usize], rnd(2) == 0);
                            log.push(format!("speed {r:?} {speed} ripple={ripple}"));
                            if rnd(2) == 0 {
                                t.set_speed(r, speed, ripple, media_len, |t| t);
                            } else {
                                let (lead, points) = (t.get(r).unwrap().clone(), [(rnd(200), speed.abs()), (rnd(200), 0.5), (rnd(200), 3.0)]);
                                t.retime(r, |k, media| lead.ramp_for(k, media, speed < 0.0, &points, ripple), ripple, media_len, |t| t);
                            }
                        }
                    }
                    28 => {
                        if let Some(r) = any(&t, &mut rnd) {
                            let (left, at) = (rnd(2) == 0, r.start + rnd(300) - 150);
                            log.push(format!("roll {r:?} left={left} {at}"));
                            t.roll(r, left, at, media_len, 1);
                        }
                    }
                    29 => {
                        if let Some(r) = any(&t, &mut rnd) {
                            let d = rnd(200) - 100;
                            log.push(format!("slip {r:?} {d}"));
                            t.slip(r, d, media_len);
                        }
                    }
                    30 => {
                        // Things that travel with clips.
                        if let Some(r) = any(&t, &mut rnd).filter(|&r| !t.locked(r.kind, r.track)) {
                            log.push(format!("dress {r:?}"));
                            let align = rnd(3) as i8 - 1;
                            let c = t.get_mut(r).unwrap();
                            c.trans_in = Some(Trans { fx: Fx::named("Cross Dissolve"), len: 10, align });
                            if r.kind == Kind::Video { c.add_version() } else { _ = c.add_volume_key(c.src_in) }
                        }
                    }
                    31 => {
                        let kind = if rnd(2) == 0 { Kind::Video } else { Kind::Audio };
                        let i = rnd(t.tracks(kind).len() as i64) as usize;
                        if t.tracks(kind).len() > 1 && t.tracks(kind)[i].clips.is_empty() && !t.locked(kind, i) {
                            log.push(format!("delete track {kind:?}{i}"));
                            t.tracks_mut(kind).remove(i);
                        }
                    }
                    13 => {
                        if let Some(r) = any(&t, &mut rnd) {
                            log.push(format!("join {r:?}"));
                            t.join(&[r]);
                        }
                    }
                    12 => {
                        if let Some(r) = any(&t, &mut rnd) {
                            let (r2, right) = (any(&t, &mut rnd).unwrap(), rnd(2) == 0);
                            log.push(format!("swap {r:?} {r2:?} right={right}"));
                            t.swap(&[r, r2], right);
                        }
                    }
                    11 => {
                        if let Some(r) = any(&t, &mut rnd) {
                            let d = rnd(200) - 100;
                            log.push(format!("slide {r:?} {d}"));
                            t.slide(r, d, media_len, 1);
                        }
                    }
                    10 => {
                        if let Some(r) = any(&t, &mut rnd)
                            && let Some((a, b)) = t.gap_at(r.kind, r.track, r.start - 1)
                        {
                            log.push(format!("gap {r:?} {a}..{b}"));
                            t.close_gap(r.kind, r.track, a, b);
                        } else {
                            log.push("gaps".into());
                            t.close_gaps();
                        }
                    }
                    7 => {
                        if let Some(r) = any(&t, &mut rnd) {
                            let r2 = any(&t, &mut rnd).unwrap();
                            let (dt, dv, da) = (rnd(200) - 100, rnd(5) as isize - 2, rnd(5) as isize - 2);
                            log.push(format!("move {r:?} {r2:?} {dt} {dv} {da}"));
                            t.move_clips(&[r, r2], dt, dv, da);
                        }
                    }
                    _ => {
                        if let Some(r) = any(&t, &mut rnd) {
                            let (left, at) = (rnd(2) == 0, r.start + rnd(300) - 150);
                            log.push(format!("trim {r:?} left={left} {at}"));
                            t.trim(r, left, at, media_len, 1);
                        }
                    }
                }
                // Subtitles stay on top and to themselves, and locked tracks as they were.
                let top = t.video.iter().rposition(|t| t.subtitle.is_none());
                let first = t.video.iter().position(|t| t.subtitle.is_some());
                assert!(first.is_none() || first > top, "round {round}: a track over the subtitles\n{}", log.join("\n"));
                assert!(t.video.iter().filter(|t| t.subtitle.is_some()).all(|t| t.clips.iter().all(|c| c.caption)), "round {round}: a picture among the subtitles\n{}", log.join("\n"));
                for old in was.video.iter().chain(&was.audio).filter(|t| t.locked) {
                    let bare = |t: &Track| t.clips.iter().map(|c| Clip { link: 0, ..c.clone() }).collect::<Vec<_>>();
                    assert!(t.video.iter().chain(&t.audio).any(|t| bare(t) == bare(old)), "round {round}: {} changed\n{}", old.name, log.join("\n"));
                }
                for kind in [Kind::Video, Kind::Audio] {
                    for (ti, tr) in t.tracks(kind).iter().enumerate() {
                        for c in &tr.clips {
                            assert!(c.len() > 0 && c.src_in >= 0 && c.src_out <= c.rate.room(media_len(c.media)) && c.start >= 0, "round {round}: bad clip {c:?} on {kind:?}{ti}\n{}", log.join("\n"));
                        }
                        for w in tr.clips.windows(2) {
                            assert!(w[0].end() <= w[1].start, "round {round}: overlap on {kind:?}{ti}: {:?} {:?}\n{}", (w[0].start, w[0].end()), (w[1].start, w[1].end()), log.join("\n"));
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn transitions_and_layers_on_the_timeline() {
        let cross = |len| Some(Trans { fx: Fx::named("Cross Dissolve"), len, align: 0 });
        let mut t = Timeline::default();
        t.place(Kind::Video, 0, clip(0, 0, 50, 150, 0));
        t.place(Kind::Video, 0, Clip { trans_in: cross(20), trans_out: cross(30), ..clip(1, 100, 50, 150, 0) });
        let cuts = |t: &Timeline| t.video[0].cuts(|t| t).iter().map(|c| (c.start, c.end, c.from.is_some(), c.to.is_some())).collect::<Vec<_>>();
        assert_eq!(cuts(&t), [(90, 110, true, true), (170, 200, true, false)]);
        // The halves of a cut clip count as one, unless they differ in what's shown.
        for (caption, upscale, want) in [(false, false, 1), (false, true, 2), (true, false, 2)] {
            let mut h = Timeline::default();
            h.place(Kind::Video, 0, Clip { caption, ..clip(0, 0, 50, 100, 0) });
            h.place(Kind::Video, 0, Clip { caption, upscale, ..clip(0, 50, 100, 150, 0) });
            assert_eq!(h.spans(|_| true, |t| t).len(), want, "{caption} {upscale}");
        }
        // Longer than the clips allow: held inside them.
        t.video[0].clips[1].trans_in = cross(1000);
        assert_eq!(cuts(&t)[0], (0, 150, true, true));
        // Ending or starting on the cut instead, and held inside the clip it's over.
        for (align, len, want) in [(-1, 20, (80, 100)), (1, 20, (100, 120)), (-1, 1000, (0, 100)), (1, 1000, (100, 150))] {
            t.video[0].clips[1].trans_in = cross(len).map(|t| Trans { align, ..t });
            assert_eq!(cuts(&t)[0], (want.0, want.1, true, true));
        }
        t.video[0].clips[1].trans_in = cross(20);
        // Pieces: a, both, b, b fading out (black under it).
        let spans = |t: &Timeline, solid: fn(&Clip) -> bool| t.spans(solid, |t| t).iter().map(|s| (s.start, s.len, s.layers.iter().map(|l| l.clip.map(|c| c.media)).collect::<Vec<_>>())).collect::<Vec<_>>();
        assert_eq!(spans(&t, |_| true), [(0, 90, vec![Some(0)]), (90, 20, vec![Some(1)]), (110, 60, vec![Some(1)]), (170, 30, vec![None])]);
        // A see-through clip on V2 shows V1 under it; an opaque one hides it.
        t.place(Kind::Video, 1, clip(2, 20, 0, 30, 0));
        assert_eq!(spans(&t, |c| c.media != 2)[1], (20, 30, vec![Some(2), Some(0)]));
        assert_eq!(spans(&t, |_| true)[1], (20, 30, vec![Some(2)]));
        // A fade shows it too, just while fading.
        t.video[1].clips[0].fade_in = 10;
        assert_eq!(spans(&t, |_| true)[1..3], [(20, 10, vec![Some(2), Some(0)]), (30, 20, vec![Some(2)])]);
        // A blade keeps each transition at its own end.
        t.split(ClipRef { kind: Kind::Video, track: 0, start: 100 }, 150);
        assert_eq!(cuts(&t), [(90, 110, true, true), (170, 200, true, false)]);

        // Sound: during a cross fade both clips play, on two streams of equal length.
        let mut t = Timeline::default();
        t.place(Kind::Audio, 0, clip(0, 0, 50, 150, 0));
        t.place(Kind::Audio, 0, Clip { trans_in: cross(20), ..clip(1, 100, 5, 105, 0) });
        let p = t.audio_pieces();
        assert_eq!(p.len(), 2);
        assert_eq!(p.iter().map(|l| l.iter().map(|p| p.len).sum()).collect::<Vec<i64>>(), [200, 200]);
        assert_eq!((p[0][0].src_in, p[0][0].len, p[0][0].cross[1].as_ref().map(|c| (c.1, c.2))), (50, 110, Some((140, 160))));
        // The second has only 5 of the 10 it needs before its start.
        assert_eq!((p[1][0].len, p[1][1].src_in, p[1][1].len), (95, 0, 105));
    }

    /// A ramp passes its points at their speeds, covers the whole file and can be read both ways.
    #[test]
    fn speed_ramps_add_up() {
        let near = |a: i64, b: i64, by: i64| (a - b).abs() <= by;
        for (back, ease) in [(false, false), (false, true), (true, false), (true, true)] {
            let points = [(2 * SEC, 0.5), (4 * SEC, 2.0), (7 * SEC, 1.0)];
            let r = Rate::ramp(back, 10 * SEC, &points, ease, false);
            let mut own = r.file_points();
            own.sort_by_key(|p| p.0);
            assert!(own.iter().zip(&points).all(|(a, b)| near(a.0, b.0, 10) && a.1 == b.1), "{own:?}");
            let end = r.room(10 * SEC);
            assert!(near(r.edge(end), if back { 0 } else { 10 * SEC }, 20) && near(r.edge(0), if back { 10 * SEC } else { 0 }, 20));
            assert!((r.speed.abs() - 10.0 * SEC as f64 / end as f64).abs() < 1e-3 && (r.speed < 0.0) == back);
            // Adding up the speed gives the way.
            let (mut sum, step) = (0.0, end / 10_000);
            for i in 0..10_000 {
                sum += r.at(i * step + step / 2) * step as f64;
                if i % 500 == 0 {
                    let t = (i + 1) * step;
                    assert!((sum - r.travel(t as f64)).abs() < SEC as f64 / 1000.0, "{back} {ease} {i}");
                    assert!(near(r.when(r.look(t)), t, SEC / 150));
                }
            }
        }
        // One point is that speed all along.
        let r = Rate::ramp(false, 10 * SEC, &[(3 * SEC, 2.0)], false, false);
        assert!(near(r.room(10 * SEC), 5 * SEC, 2) && r.speed == 2.0 && !r.is_normal());
    }

    /// A ramp keeps a clip's part of the file, and what's linked to it in step, also where it starts elsewhere.
    #[test]
    fn speed_ramps_keep_linked_clips_together() {
        let mut t = Timeline::default();
        let clip = |media, start, a, b| Clip { media, start, src_in: a, src_out: b, link: 1, ..Clip::default() };
        t.place(Kind::Video, 0, clip(0, 2 * SEC, 2 * SEC, 8 * SEC));
        t.place(Kind::Audio, 0, clip(0, SEC, SEC, 8 * SEC)); // the sound comes in a second early
        t.place(Kind::Audio, 1, clip(1, 2 * SEC, 5 * SEC, 11 * SEC)); // another file, 3 s further in
        t.place(Kind::Video, 0, Clip { link: 0, ..clip(0, 8 * SEC, 0, SEC) });
        t.audio[0].clips[0].volume_keys.set(5 * SEC, -6.0);
        let (r, len) = (ClipRef { kind: Kind::Video, track: 0, start: 2 * SEC }, 20 * SEC);
        for (back, points) in [(false, vec![(3 * SEC, 1.0), (5 * SEC, 0.25), (7 * SEC, 4.0)]), (false, vec![(5 * SEC, 3.0), (6 * SEC, 0.5)])] {
            let lead = t.get(r).unwrap().clone();
            t.retime(r, |k, media| lead.ramp_for(k, media, back, &points, true), true, |_| len, |t| t);
            let (v, a, b) = (&t.video[0].clips, &t.audio[0].clips[0], &t.audio[1].clips[0]);
            let near = |x: i64, y: i64| assert!((x - y).abs() < SEC / 200, "{x} {y}");
            near(v[0].file_range().0, 2 * SEC);
            near(v[0].file_range().1, 8 * SEC);
            assert_eq!(v[0].end(), v[1].start);
            near(a.end(), v[0].end());
            near(a.rate.file(a.volume_keys.keys[0].t), 5 * SEC);
            for i in 0..20 {
                let at = v[0].start + v[0].len() * i / 20;
                near(a.look_at(at), v[0].look_at(at));
                near(b.look_at(at), v[0].look_at(at) + 3 * SEC);
            }
        }
    }

    /// Speed changes keep showing the same part of the file, take linked clips along and never overlap others.
    #[test]
    fn speed_changes_keep_the_same_part_of_the_file() {
        let mut t = Timeline::default();
        let clip = |start, a, b| Clip { start, src_in: a, src_out: b, link: 1, ..Clip::default() };
        t.place(Kind::Video, 0, clip(0, 2 * SEC, 6 * SEC));
        t.place(Kind::Audio, 0, clip(0, 2 * SEC, 6 * SEC));
        t.audio[0].clips[0].volume_keys.set(3 * SEC, -6.0);
        t.place(Kind::Video, 0, Clip { link: 0, ..clip(4 * SEC, 0, SEC) });
        let r = ClipRef { kind: Kind::Video, track: 0, start: 0 };
        let base = t.clone();
        let near = |a: i64, b: i64| (a - b).abs() <= SEC / 200;
        for speed in [0.5, 2.0, -1.0, -0.25, 1.0, 8.0] {
            t.set_speed(r, speed, true, |_| 10 * SEC, |t| t);
            let (v, a) = (&t.video[0].clips, &t.audio[0].clips[0]);
            assert!(near(v[0].len(), (4.0 * SEC as f64 / speed.abs()) as i64) && v[1].start == v[0].end() && a.len() == v[0].len(), "{speed}: {v:?}");
            let (from, to) = v[0].file_range();
            assert!(near(from, 2 * SEC) && near(to, 6 * SEC), "{speed}: {from}..{to}");
            assert!(near(a.rate.file(a.volume_keys.keys[0].t), 3 * SEC), "{speed}: the key stays on its sound");
            // There and back again.
            assert!(near(v[0].look_at(v[0].when(3 * SEC)), 3 * SEC));
            // Trims stop at the file's ends.
            let mut long = t.clone();
            long.video[0].clips.truncate(1);
            long.trim(r, false, 1000 * SEC, |_| 10 * SEC, 1);
            let (from, to) = long.video[0].clips[0].file_range();
            assert!(near(if speed > 0.0 { to } else { from }, if speed > 0.0 { 10 * SEC } else { 0 }), "{speed}: {from}..{to}");
        }
        t.set_speed(r, 1.0, true, |_| 10 * SEC, |t| t);
        assert!(near(t.video[0].clips[0].src_in, 2 * SEC) && t.video[0].clips[0].rate.is_normal());
        // Without ripple it stops at the next clip.
        t = base.clone();
        t.set_speed(r, 0.5, false, |_| 10 * SEC, |t| t);
        assert_eq!((t.video[0].clips[0].end(), t.video[0].clips[1].start), (4 * SEC, 4 * SEC));
        // A held frame stays put, and its keyframes still run.
        t = base;
        t.freeze(r, SEC);
        let c = &t.video[0].clips[0];
        assert_eq!((c.rate.file(c.src_in), c.rate.file(c.src_out), c.len(), c.look_at(0)), (3 * SEC, 3 * SEC, 4 * SEC, 2 * SEC));
    }

    /// A cut where there's nothing to cut is no edit, and clips linked across files each go by their own file.
    #[test]
    fn edges_of_linked_clips() {
        let mut t = Timeline::default();
        let v = t.place(Kind::Video, 0, clip(0, 100, 0, 20, 7));
        let a = t.place(Kind::Audio, 0, clip(1, 100, 80, 100, 7));
        let before = t.clone();
        assert!(!t.split(v, 100) && !t.split_clips(vec![v, a], 120) && t == before);
        // The picture's file has 25, the sound's 104: the shorter way decides, whichever is dragged.
        for r in [v, a] {
            let mut t = before.clone();
            t.trim(r, false, 200, |m| [25, 104][m], 1);
            assert_eq!((t.video[0].clips[0].end(), t.audio[0].clips[0].end()), (124, 124));
            t.trim(r, false, 110, |m| [25, 104][m], 1);
            assert_eq!((t.video[0].clips[0].end(), t.audio[0].clips[0].end()), (110, 110));
        }
    }

    /// Backwards, a volume that's held and one that slides are still those of the same moments of the file.
    #[test]
    fn volume_keys_turn_round_with_their_clip() {
        use crate::anim::{Interp, Key};
        let (mut t, len) = (Timeline::default(), 10 * SEC);
        let r = t.place(Kind::Audio, 0, clip(0, 0, 0, len, 0));
        let keys = [(1, 0.0, Interp::Hold), (4, -20.0, Interp::Linear), (8, 0.0, Interp::Linear)];
        t.get_mut(r).unwrap().volume_keys.keys = keys.map(|(s, v, interp)| Key { t: s * SEC, v, interp, bend: [None; 2] }).to_vec();
        let was = t.get(r).unwrap().volume_keys.clone();
        t.set_speed(r, -1.0, true, |_| len, |t| t);
        let now = &t.get(r).unwrap().volume_keys;
        for tenth in [15, 25, 35, 45, 60, 75] {
            let at = tenth * SEC / 10;
            let (a, b) = (was.value(at).unwrap(), now.value(len - at).unwrap());
            assert!((a - b).abs() < 0.05, "{at}: {a} {b}");
        }
    }

    /// Several clips get another speed at once: whatever lies between, over or after them stays in step and whole.
    #[test]
    fn speeds_of_several_clips() {
        let long = |_: usize| 1000;
        let at = |kind, track, start| ClipRef { kind, track, start };
        let (v, a) = (Kind::Video, Kind::Audio);
        let make = |clips: &[(Kind, usize, i64, i64, u64)]| {
            let mut t = Timeline::default();
            for &(k, i, from, to, link) in clips {
                t.place(k, i, clip(0, from, 100, 100 + to - from, link));
            }
            t
        };
        let places = |t: &Timeline, k: Kind| t.tracks(k).iter().map(|t| t.clips.iter().map(|c| (c.start, c.end())).collect::<Vec<_>>()).collect::<Vec<_>>();
        let go = |t: &mut Timeline, refs: &[ClipRef], speed: f64, ripple: bool| t.retime_all(refs, ripple, |t, r, ripple| t.set_speed(r, speed, ripple, long, |t| t));
        // One that isn't picked runs past the end of those that are, and its sound is on a track of its own.
        let tl = make(&[(v, 0, 0, 10, 0), (v, 0, 10, 60, 5), (a, 0, 10, 60, 5), (v, 1, 5, 15, 0), (v, 1, 15, 20, 0)]);
        let picked = [at(v, 0, 0), at(v, 1, 5)];
        let mut t = tl.clone();
        go(&mut t, &picked, 0.5, true);
        assert_eq!((places(&t, v), places(&t, a)), (vec![vec![(0, 20), (20, 70)], vec![(5, 25), (25, 30)]], vec![vec![(20, 70)]]));
        let mut t = tl.clone();
        go(&mut t, &picked, 2.0, true);
        assert_eq!((places(&t, v), places(&t, a)), (vec![vec![(0, 5), (5, 55)], vec![(5, 10), (10, 15)]], vec![vec![(5, 55)]]));
        // Over two that follow each other, two with a gap between them stay where they lie.
        for (speed, want) in [(0.5, [vec![(0, 200), (200, 300)], vec![(20, 24), (220, 230)]]), (2.0, [vec![(0, 50), (50, 75)], vec![(5, 6), (60, 63)]])] {
            let mut t = make(&[(v, 0, 0, 100, 0), (v, 0, 100, 150, 0), (v, 1, 10, 12, 0), (v, 1, 110, 115, 0)]);
            go(&mut t, &[at(v, 0, 0), at(v, 0, 100), at(v, 1, 10), at(v, 1, 110)], speed, true);
            let p = places(&t, v);
            assert_eq!(p[0], want[0], "{speed}");
            assert!(p[1][1].0 >= p[0][1].0 && p[1][1].1 <= p[0][1].1, "{speed}: {p:?}");
        }
        // Sound that begins before its picture, after one that isn't picked: it's cut and the picture stays.
        let mut t = make(&[(v, 0, 0, 10, 2), (a, 0, 0, 8, 2), (v, 0, 10, 20, 3), (v, 1, 12, 15, 0)]);
        t.place(a, 0, clip(0, 8, 98, 110, 3));
        go(&mut t, &[at(v, 0, 10), at(v, 1, 12)], 0.5, true);
        assert_eq!((t.video[0].clips[1].start, t.audio[0].clips[1].start), (10, 8));
        assert_eq!(t.audio[0].clips[1].src_in + 2, t.video[0].clips[1].src_in);
        // Something else between two linked clips.
        for (speed, want) in [(0.5, vec![(0, 20), (20, 30), (40, 60), (60, 65)]), (2.0, vec![(0, 5), (10, 20), (20, 25), (25, 30)])] {
            let mut t = make(&[(v, 0, 0, 10, 3), (v, 0, 10, 20, 0), (v, 0, 20, 30, 3), (v, 0, 30, 35, 0)]);
            go(&mut t, &[at(v, 0, 0)], speed, true);
            assert_eq!(places(&t, v), [want], "{speed}");
        }
        // Sound that runs over the cut to the next clip, both picked.
        for (speed, want) in [(2.0, [vec![(0, 5), (5, 10), (10, 15)], vec![(0, 6), (6, 10)]]), (0.5, [vec![(0, 20), (20, 40), (40, 45)], vec![(0, 24), (24, 40)]])] {
            let mut t = make(&[(v, 0, 0, 10, 3), (a, 0, 0, 12, 3), (v, 0, 10, 20, 4), (a, 0, 12, 20, 4), (v, 0, 20, 25, 0)]);
            go(&mut t, &[at(v, 0, 0), at(v, 0, 10)], speed, true);
            assert_eq!([places(&t, v)[0].clone(), places(&t, a)[0].clone()], want, "{speed}");
        }
        // Sound that would have to begin before the clip in its way is cut, and still fits its picture.
        let mut t = make(&[(a, 0, 0, 8, 0)]);
        t.place(v, 0, clip(0, 10, 2, 12, 3));
        t.place(a, 0, clip(0, 8, 0, 12, 3));
        go(&mut t, &[at(v, 0, 10)], 0.5, true);
        let (p, s) = (&t.video[0].clips[0], &t.audio[0].clips[1]);
        assert_eq!((s.start, s.end()), (8, 30));
        assert_eq!(s.src_in + p.start - s.start, p.src_in);
        // Without moving the rest nothing lands on what's there.
        let mut t = make(&[(v, 0, 0, 10, 3), (v, 0, 10, 20, 3), (v, 0, 20, 30, 0)]);
        go(&mut t, &[at(v, 0, 0)], 0.5, false);
        assert_eq!(places(&t, v), [[(0, 10), (10, 20), (20, 30)]]);
        let mut t = make(&[(v, 0, 0, 10, 3), (v, 0, 10, 20, 3), (v, 0, 20, 30, 0)]);
        go(&mut t, &[at(v, 0, 0)], 2.0, false);
        assert_eq!(places(&t, v), [[(0, 5), (5, 10), (20, 30)]]);
        // Anything goes, but clips never lie over each other, and locked tracks stay.
        let mut seed = 7u64;
        let mut rnd = |n: u64| { seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407); (seed >> 33) % n };
        for round in 0..3000 {
            let mut t = Timeline::default();
            for track in 0..3 {
                for k in [v, a] {
                    let mut from = 0;
                    for _ in 0..rnd(6) {
                        from += rnd(3) as i64 * 7;
                        let len = 1 + rnd(40) as i64;
                        t.place(k, track, clip(0, from, 200, 200 + len, rnd(6)));
                        from += len;
                    }
                }
            }
            for k in [v, a] {
                for i in t.tracks_mut(k) {
                    (i.locked, i.no_auto) = (rnd(8) == 0, rnd(5) == 0);
                }
            }
            let all: Vec<ClipRef> = [v, a].into_iter().flat_map(|k| t.tracks(k).iter().enumerate().flat_map(move |(i, t)| t.clips.iter().map(move |c| at(k, i, c.start))).collect::<Vec<_>>()).collect();
            let picked: Vec<ClipRef> = all.iter().copied().filter(|_| rnd(3) == 0).collect();
            let before = t.clone();
            go(&mut t, &picked, [0.5, 2.0, -1.0, 0.3][rnd(4) as usize], rnd(4) > 0);
            for k in [v, a] {
                for (was, now) in before.tracks(k).iter().zip(t.tracks(k)) {
                    assert!(now.clips.len() == was.clips.len() && (!was.locked || was == now), "round {round}");
                    assert!(now.clips.iter().all(|c| c.start >= 0 && c.end() > c.start && c.src_in >= 0) && now.clips.windows(2).all(|w| w[0].end() <= w[1].start), "round {round}: {:?}", now.clips.iter().map(|c| (c.start, c.end())).collect::<Vec<_>>());
                }
            }
        }
    }
}
