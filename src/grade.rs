//! A clip's colour grade: offset/lift/gamma/gain wheels (colour balance plus master), contrast and pivot,
//! saturation, hue, temperature, tint, and custom curves (master, R, G, B). Applied after the composition,
//! in playback and in export.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::comp::{Blend, Comp, Img, Op, Shape, Spot};
use crate::hdr::{Hdr, REC709, Space};
use crate::track::{IDENTITY, Mat3, apply, invert};

/// Which colours a node works on: a band each of hue, saturation and luma, with soft edges.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Qualifier {
    /// Middle and full width of the hue band, in degrees (width 360: every hue).
    pub hue: f32,
    pub width: f32,
    pub sat: [f32; 2],
    pub lum: [f32; 2],
    /// How gently every band ends, unless `softs` has a value for each.
    pub soft: f32,
    pub softs: Option<[f32; 3]>,
    pub invert: bool,
    /// Finishing touches: how much of the dark greys goes to black and of the light ones to white, 0..1.
    pub clean: [f32; 2],
    /// In pixels at 1080p.
    pub blur: f32,
    /// -1..1: the soft edge lies inside the selection's edge, on it (0), or outside.
    pub ratio: f32,
}

impl Default for Qualifier {
    fn default() -> Self {
        Self { hue: 0.0, width: 360.0, sat: [0.0, 1.0], lum: [0.0, 1.0], soft: 0.1, softs: None, invert: false, clean: [0.0; 2], blur: 0.0, ratio: 0.0 }
    }
}

/// Hue (degrees), saturation and luma of a colour.
pub fn hsl([r, g, b]: [f32; 3]) -> [f32; 3] {
    let (hi, lo) = (r.max(g).max(b), r.min(g).min(b));
    let d = hi - lo;
    let h = match d {
        d if d <= 0.0 => 0.0,
        d if hi == r => ((g - b) / d).rem_euclid(6.0),
        d if hi == g => (b - r) / d + 2.0,
        d => (r - g) / d + 4.0,
    };
    [h * 60.0, if hi > 0.0 { d / hi } else { 0.0 }, 0.2126 * r + 0.7152 * g + 0.0722 * b]
}

/// Degrees from hue `from` to `h`, the short way round.
fn turn(h: f32, from: f32) -> f32 {
    (h - from + 180.0).rem_euclid(360.0) - 180.0
}

/// The lowest and highest, leaving out the odd stray at either end.
fn extent(v: impl Iterator<Item = f32>) -> [f32; 2] {
    let mut v: Vec<f32> = v.collect();
    v.sort_by(f32::total_cmp);
    let n = v.len().max(1) - 1;
    let odd = n / 50;
    [odd, n - odd].map(|i| v.get(i).copied().unwrap_or(0.0))
}

fn spread(v: impl Iterator<Item = f32>, room: f32) -> [f32; 2] {
    let [lo, hi] = extent(v);
    [(lo - room).max(0.0), (hi + room).min(1.0)]
}

impl Qualifier {
    /// Bands around a picked colour, wide enough for its light and shade.
    pub fn around(rgb: [f32; 3]) -> Self {
        let [h, s, l] = hsl(rgb);
        let grey = s < 0.08; // no hue to speak of
        Self {
            hue: h.round(),
            width: if grey { 360.0 } else { 40.0 },
            sat: if grey { [0.0, 0.15] } else { [(s - 0.3).max(0.05), (s + 0.3).min(1.0)] },
            lum: [(l - 0.25).max(0.0), (l + 0.25).min(1.0)],
            ..Self::default()
        }
    }

    /// Bands that just hold the colours dragged over.
    pub fn over(colours: &[[f32; 3]]) -> Self {
        let Some(first) = colours.iter().map(|c| hsl(*c)).find(|c| c[1] >= 0.08) else {
            return Self { lum: spread(colours.iter().map(|c| hsl(*c)[2]), 0.03), ..Self::around([0.5; 3]) };
        };
        // Hues from the first one, either way round the circle; greys have none.
        let turns = colours.iter().map(|c| hsl(*c)).filter(|c| c[1] >= 0.08).map(|c| turn(c[0], first[0]) / 180.0);
        let [lo, hi] = extent(turns).map(|v| v * 180.0);
        Self {
            hue: (first[0] + (lo + hi) / 2.0).rem_euclid(360.0),
            width: (hi - lo + 8.0).min(360.0),
            sat: spread(colours.iter().map(|c| hsl(*c)[1]), 0.03),
            lum: spread(colours.iter().map(|c| hsl(*c)[2]), 0.03),
            ..Self::default()
        }
    }

    /// Hue (as half turns from the middle), saturation and luma of the band's ends.
    fn bands(&self) -> [[f32; 2]; 3] {
        [[-self.width / 360.0, self.width / 360.0], self.sat, self.lum]
    }

    fn set_bands(&mut self, [[a, b], sat, lum]: [[f32; 2]; 3]) {
        self.hue = (self.hue + (a + b) * 90.0).rem_euclid(360.0);
        self.width = ((b - a) * 180.0).clamp(0.0, 360.0);
        (self.sat, self.lum) = (sat, lum);
    }

    /// How far colours go in each band.
    fn extents(&self, colours: &[[f32; 3]]) -> [[f32; 2]; 3] {
        let all = |f: &dyn Fn([f32; 3]) -> f32| extent(colours.iter().map(|c| f(hsl(*c))));
        [all(&|c| turn(c[0], self.hue) / 180.0), all(&|c| c[1]), all(&|c| c[2])]
    }

    /// Widen the bands to take these colours in.
    pub fn include(&mut self, colours: &[[f32; 3]]) {
        let (mut bands, more) = (self.bands(), self.extents(colours));
        for (b, m) in bands.iter_mut().zip(more) {
            *b = [b[0].min(m[0]), b[1].max(m[1])];
        }
        self.set_bands(bands);
    }

    /// Leave these colours out, by moving the one end of a band that gives up least. False: nothing would be left.
    pub fn exclude(&mut self, colours: &[[f32; 3]]) -> bool {
        let (bands, less, softs) = (self.bands(), self.extents(colours), self.softness());
        let mut best = (1.0, bands);
        for i in 0..3 {
            let [lo, hi] = bands[i];
            // Past them by the soft edge, or they'd stay half in.
            for (at, cut) in [([(less[i][1] + softs[i]).max(lo), hi]), ([lo, (less[i][0] - softs[i]).min(hi)])].map(|to| (to, (to[0] - lo + hi - to[1]) / (hi - lo).max(0.001))) {
                if cut < best.0 {
                    best = (cut, bands);
                    best.1[i] = at;
                }
            }
        }
        self.set_bands(best.1);
        best.0 < 1.0
    }

    /// Hue, saturation and luma: how gently the band ends.
    pub fn softness(&self) -> [f32; 3] {
        self.softs.unwrap_or([self.soft; 3])
    }

    /// Make the soft edges reach these colours, or stop short of them.
    pub fn soften(&mut self, colours: &[[f32; 3]], more: bool) {
        let (bands, at, mut softs) = (self.bands(), self.extents(colours), self.softness());
        let out: [f32; 3] = std::array::from_fn(|i| (bands[i][0] - at[i][0]).max(at[i][1] - bands[i][1]).max(0.0));
        let near: [f32; 3] = std::array::from_fn(|i| (bands[i][0] - at[i][1]).max(at[i][0] - bands[i][1]).max(0.0));
        if more {
            (0..3).for_each(|i| softs[i] = softs[i].max(out[i] * 1.5).min(0.5));
        } else if let Some(i) = (0..3).filter(|&i| near[i] > 0.0).max_by(|&a, &b| near[a].total_cmp(&near[b])) {
            softs[i] = softs[i].min(near[i]); // one band is enough to drop them
        }
        self.softs = Some(softs);
    }

    pub fn matte(&self, rgb: [f32; 3]) -> f32 {
        let [h, s, l] = hsl(rgb);
        let soft = self.softness();
        // 1 inside the band, falling to 0 over `soft` outside it.
        let band = |v: f32, [lo, hi]: [f32; 2], soft: f32| (1.0 - (lo - v).max(v - hi).max(0.0) / soft.max(0.001)).clamp(0.0, 1.0);
        let k = band(turn(h, self.hue).abs() / 180.0, [0.0, self.width / 360.0], soft[0]) * band(s, self.sat, soft[1]) * band(l, self.lum, soft[2]);
        if self.invert { 1.0 - k } else { k }
    }

    /// The matte of a whole picture with its finishing touches, by pixel. None: it has none.
    /// `tall`: the height of the clip's frame, which the blur goes by.
    fn finished(&self, rgba: &[u8], w: usize, h: usize, tall: usize) -> Option<impl Fn(usize, usize) -> f32 + Sync + use<>> {
        if self.clean == [0.0; 2] && self.blur <= 0.0 && self.ratio == 0.0 || w == 0 || h == 0 {
            return None;
        }
        let (lo, hi) = (self.clean[0], 1.0 - self.clean[1]);
        let soft = Soft::of(rgba, w, h, self.blur * tall as f32 / 1080.0, |c| ((self.matte(c) - lo) / (hi - lo).max(0.001)).clamp(0.0, 1.0));
        let shift = self.ratio.clamp(-1.0, 1.0);
        Some(move |x: usize, y: usize| (soft.at(x, y) * (1.0 + shift.abs()) + shift.min(0.0)).clamp(0.0, 1.0))
    }
}

/// One value for each pixel of a picture, blurred.
struct Soft {
    small: Img,
    n: usize,
}

impl Soft {
    /// `r`: how far it's blurred, in pixels.
    fn of(rgba: &[u8], w: usize, h: usize, r: f32, value: impl Fn([f32; 3]) -> f32 + Sync) -> Self {
        // A wide blur looks the same made on a smaller picture, and costs far less.
        let n = (r / 6.0).ceil().clamp(1.0, 16.0) as usize;
        let mut small = Img::new(w.div_ceil(n), h.div_ceil(n));
        let sw = small.w;
        crate::comp::par_rows(&mut small.px, sw, |y, row| {
            for (x, o) in row.iter_mut().enumerate() {
                let (mut sum, mut count) = (0.0, 0.0f32);
                for y in y * n..(y * n + n).min(h) {
                    for p in rgba[(y * w + x * n) * 4..(y * w + (x * n + n).min(w)) * 4].chunks_exact(4) {
                        sum += value([p[0], p[1], p[2]].map(|v| v as f32 / 255.0));
                        count += 1.0;
                    }
                }
                *o = [sum / count; 4];
            }
        });
        let r = (r / n as f32).round() as usize;
        Self { small: if r > 0 { crate::comp::blur(&small, r, r) } else { small }, n }
    }

    fn at(&self, x: usize, y: usize) -> f32 {
        let at = |v: usize, max: usize| ((v as f32 + 0.5) / self.n as f32 - 0.5).clamp(0.0, (max - 1) as f32);
        self.small.sample(at(x, self.small.w), at(y, self.small.h))[0]
    }
}

/// Where in the picture a node works: a soft-edged shape.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Window {
    pub shape: Shape,
    pub ellipse: bool,
    /// Once tracked: how the picture under it moved, by source time (normalised coordinates).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub track: BTreeMap<i64, Mat3>,
}

impl Window {
    pub fn new(ellipse: bool) -> Self {
        Self { shape: Shape { softness: 0.1, squircle: true, ..Shape::default() }, ellipse, track: Default::default() }
    }

    /// Where the shape has moved to at `t`.
    pub fn at(&self, t: i64) -> Mat3 {
        crate::comp::tween(&self.track, t).unwrap_or(IDENTITY)
    }

    /// Its corners before any movement.
    pub fn corners(&self, aspect: f32) -> [[f32; 2]; 4] {
        let (s, (sin, cos)) = (&self.shape, (-self.shape.angle.to_radians()).sin_cos());
        [[-1.0, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]].map(|[x, y]: [f32; 2]| {
            let (u, v) = (x * s.size[0] / 2.0, y * s.size[1] / 2.0);
            [s.center[0] + (u * cos - v * sin) / aspect, s.center[1] + u * sin + v * cos]
        })
    }
}

/// How a colour node goes with the ones before it. Those that aren't serial form a group with the serial node they
/// follow: all of them work on what reaches that one.
// shortcut: a branch is one node; chains inside branches need a real graph instead of `Grade.more`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum Join {
    #[default]
    Serial,
    /// What each one changes is added up.
    Parallel,
    /// Lies over the ones before it, where its key says so.
    Layer(Blend),
}

/// An effect on a node: a Compose node that keeps the picture whole.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Effect {
    pub op: Op,
    #[serde(default)]
    pub off: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Grade {
    /// Each wheel: an R, G, B balance shift (zero-luma) and a master value, last.
    pub lift: [f32; 4],
    pub gamma: [f32; 4],
    pub gain: [f32; 4],
    pub offset: [f32; 4],
    /// Lift, gamma and gain of the brightness alone: the colours keep their distance from grey.
    pub luma: [f32; 3],
    /// Wheels that each work on one part of the brightness: the dark, the middle and the bright one (as `lift`).
    pub log_shadow: [f32; 4],
    pub log_mid: [f32; 4],
    pub log_high: [f32; 4],
    /// Where the dark part meets the middle one, and that the bright one.
    pub log_range: [f32; 2],
    /// Exposure, colour and saturation in linear light, before all the other wheels.
    #[serde(skip_serializing_if = "no_hdr")]
    pub hdr: Hdr,
    pub contrast: f32,
    /// More contrast bends towards black and white instead of clipping. None, in files from before this: a
    /// straight line there (`settle`).
    #[serde(default = "no_s_curve")]
    pub s_curve: Option<bool>,
    pub pivot: f32,
    pub saturation: f32,
    /// Degrees.
    pub hue: f32,
    /// -1 (cool) .. 1 (warm).
    pub temperature: f32,
    /// -1 (green) .. 1 (magenta).
    pub tint: f32,
    /// Master, red, green, blue control points (x, y in 0..1), sorted by x. Empty: straight.
    pub curves: [Vec<[f32; 2]>; 4],
    /// How much of each curve applies, 0..1.
    pub curve_mix: [f32; 4],
    /// `HUE_CURVES`: how much a property changes (y: 0.5 leaves it) for each hue, brightness or saturation (x).
    #[serde(default, skip_serializing_if = "no_curves")]
    pub hue_curves: [Vec<[f32; 2]>; 5],
    /// How much of each input channel goes into each output channel. None: every channel keeps to itself.
    pub mixer: Option<Mixer>,
    /// Soft clip, 0..1 each: how far the low end is cut off, how gently, and the same for the high end.
    pub soft_clip: [f32; 4],
    /// -1..1: darken or open up the dark parts, the bright parts, and the paler colours.
    pub shadows: f32,
    pub highlights: f32,
    pub boost: f32,
    /// -1..1: soften or bring out the detail in the middle tones.
    pub detail: f32,
    /// Colour nodes: this grade is node 1; `more` holds nodes 2.. applied after it in order (their own
    /// `more` stays empty). A node that is `off` is skipped. `label` is shown in the node strip.
    #[serde(default)]
    pub off: bool,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub more: Vec<Grade>,
    pub join: Join,
    /// Where the node sits in the Nodes panel (None: in a row after the previous one).
    #[serde(default)]
    pub pos: Option<[f32; 2]>,
    /// A colour space transform node: applied before this node's other settings.
    #[serde(default)]
    pub cst: Option<crate::cst::Cst>,
    /// Limits this node to some colours and to part of the picture (both: where they overlap).
    #[serde(default)]
    pub qualifier: Option<Qualifier>,
    #[serde(default)]
    pub window: Option<Window>,
    /// And to a person or thing.
    #[serde(default)]
    pub smart: Option<crate::smart::SmartMask>,
    /// How much of the node shows (Key Output Gain): 0 none, 1 all, above 1 the grey parts of its key too.
    pub key_gain: f32,
    /// The key turned round: the node works everywhere else.
    pub key_invert: bool,
    /// The key is also the clip's transparency: the tracks below show where it's empty. One node at most.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub alpha: bool,
    /// A 3D LUT (its name in `lut::dir`), applied after the node's other settings.
    #[serde(default)]
    pub lut: Option<String>,
    /// Effects, one after the other, after all that.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub fx: Vec<Effect>,
    /// Color page only, never saved: show what this node is limited to, the rest in grey.
    #[serde(skip)]
    pub highlight: bool,
    /// ...as white on black instead.
    #[serde(skip)]
    pub highlight_matte: bool,
}

/// `Grade::log_range` at rest.
pub const LOG_RANGE: [f32; 2] = [0.333, 0.55];

impl Default for Grade {
    fn default() -> Self {
        Self {
            lift: [0.0; 4],
            gamma: [0.0; 4],
            gain: [0.0; 4],
            offset: [0.0; 4],
            luma: [0.0; 3],
            log_shadow: [0.0; 4],
            log_mid: [0.0; 4],
            log_high: [0.0; 4],
            log_range: LOG_RANGE,
            hdr: Hdr::default(),
            contrast: 1.0,
            s_curve: Some(true),
            pivot: 0.435,
            saturation: 1.0,
            hue: 0.0,
            temperature: 0.0,
            tint: 0.0,
            curves: Default::default(),
            curve_mix: [1.0; 4],
            hue_curves: Default::default(),
            mixer: None,
            soft_clip: [0.0; 4],
            shadows: 0.0,
            highlights: 0.0,
            boost: 0.0,
            detail: 0.0,
            off: false,
            label: String::new(),
            more: Vec::new(),
            join: Join::Serial,
            pos: None,
            cst: None,
            qualifier: None,
            window: None,
            smart: None,
            key_gain: 1.0,
            key_invert: false,
            alpha: false,
            lut: None,
            fx: Vec::new(),
            highlight: false,
            highlight_matte: false,
        }
    }
}

/// The RGB mixer: -2..2 of each input (inner) in each output (outer).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Mixer {
    pub rows: [[f32; 3]; 3],
    /// Greys stay as bright as they are.
    pub preserve: bool,
    /// Black and white, mixed by `grey` instead.
    pub mono: bool,
    pub grey: [f32; 3],
}

impl Default for Mixer {
    fn default() -> Self {
        Self { rows: IDENTITY_ROWS, preserve: true, mono: false, grey: [0.21, 0.72, 0.07] }
    }
}

const IDENTITY_ROWS: [[f32; 3]; 3] = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

impl Mixer {
    fn matrix(&self) -> [[f32; 3]; 3] {
        let rows = if self.mono { [self.grey; 3] } else { self.rows };
        rows.map(|r| {
            let sum = r.iter().sum::<f32>();
            // A mix that adds up to nothing or less has no grey to preserve.
            if self.preserve && sum > 0.05 { r.map(|v| v / sum) } else { r }
        })
    }
}

/// Take node `i` out. If its group stood behind it, the next one in there takes its place.
fn pull(all: &mut Vec<Grade>, i: usize) -> Grade {
    let n = all.remove(i);
    if let Some(next) = all.get_mut(i).filter(|_| n.join == Join::Serial) {
        next.join = Join::Serial;
    }
    Grade { join: Join::Serial, ..n }
}

/// The R, G, B shift (summing to no change in luma) for a wheel puck at (x right, y up) in the unit disc.
pub fn balance(x: f32, y: f32) -> [f32; 3] {
    let (r, b) = (1.5748 * y, 1.8556 * x);
    [r, -(0.2126 * r + 0.0722 * b) / 0.7152, b].map(|v| v * 0.5)
}

/// Where the puck sits for a stored balance (the inverse of `balance`).
pub fn puck(rgb: [f32; 3]) -> [f32; 2] {
    [rgb[2] * 2.0 / 1.8556, rgb[0] * 2.0 / 1.5748]
}

fn luma(c: [f32; 3]) -> f32 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}

/// Some 8000 of the colours of a picture `w` wide for `auto` and `matched`, without the black bars round it and what's
/// cut out of it.
pub fn colours(rgba: &[u8], w: usize) -> Vec<[f32; 3]> {
    let lit = |x: usize, y: usize| { let p = &rgba[(y * w + x) * 4..][..4]; p[3] > 25 && p[..3].iter().any(|v| *v > 2) };
    let h = rgba.len() / 4 / w.max(1);
    let ends = |mut on: Vec<usize>| { let last = on.pop().unwrap_or(0); on.first().copied().unwrap_or(last)..last + 1 };
    let ys = ends((0..h).filter(|&y| (0..w).any(|x| lit(x, y))).collect());
    let xs = ends((0..w).filter(|&x| (0..h).any(|y| lit(x, y))).collect());
    // An odd step, so it doesn't keep hitting the same columns.
    let step = (xs.len() * ys.len()).div_ceil(8000) | 1;
    ys.flat_map(|y| xs.clone().map(move |x| (y * w + x) * 4)).step_by(step).filter_map(|i| rgba.get(i..i + 4)).filter(|p| p[3] > 25).map(|p| [p[0], p[1], p[2]].map(|v| v as f32 / 255.0)).collect()
}

/// The values at these shares of `v` in order. It mustn't be empty.
fn quantiles<const N: usize>(mut v: Vec<f32>, at: [f32; N]) -> [f32; N] {
    v.sort_unstable_by(f32::total_cmp);
    at.map(|q| v[((v.len() - 1) as f32 * q) as usize])
}

/// How far the colours spread round their mean, brightness aside.
fn variety(px: &[[f32; 3]]) -> f32 {
    let off: Vec<[f32; 3]> = px.iter().map(|c| c.map(|v| v - luma(*c))).collect();
    let n = off.len() as f32;
    let mid: [f32; 3] = std::array::from_fn(|i| off.iter().map(|c| c[i]).sum::<f32>() / n);
    (off.iter().map(|c| (0..3).map(|i| (c[i] - mid[i]).powi(2)).sum::<f32>()).sum::<f32>() / n).sqrt()
}

/// A wheel for these R, G, B values: the colour within its disc (`range` at the rim), the master within `lim`.
fn wheel_for(v: [f32; 3], range: f32, lim: f32) -> [f32; 4] {
    let all = luma(v);
    let d = v.map(|x| x - all);
    let [x, y] = puck(d);
    let k = (range / x.hypot(y)).min(1.0); // without colour that's infinite: 1
    [d[0] * k, d[1] * k, d[2] * k, all.clamp(-lim, lim)]
}

fn no_s_curve() -> Option<bool> {
    None
}

fn no_hdr(h: &Hdr) -> bool {
    *h == Hdr::default()
}

fn no_curves(c: &[Vec<[f32; 2]>; 5]) -> bool {
    c.iter().all(|c| c.is_empty())
}

/// What each of `Grade::hue_curves` does; the first three go round the hues.
pub const HUE_CURVES: [&str; 5] = ["Hue vs Hue", "Hue vs Sat", "Hue vs Lum", "Lum vs Sat", "Sat vs Sat"];

/// Hue curve `kind` at `x`; 0.5 where it has no points. A curve over hues joins up at red.
pub fn hue_curve(kind: usize, pts: &[[f32; 2]], x: f32) -> f32 {
    let (Some(first), Some(last)) = (pts.first(), pts.last()) else { return 0.5 };
    if kind > 2 {
        return curve(pts, x);
    }
    let round: Vec<[f32; 2]> = [[last[0] - 1.0, last[1]]].into_iter().chain(pts.iter().copied()).chain([[first[0] + 1.0, first[1]]]).collect();
    curve(&round, x)
}

/// The stretch of hue curve `kind` that `colours` cover. None: they're all too grey to have a hue. A stretch
/// over red goes below 0 or above 1.
pub fn hue_range(kind: usize, colours: &[[f32; 3]]) -> Option<[f32; 2]> {
    let mut first = None;
    let xs = colours.iter().map(|c| hsl(*c)).filter_map(|[h, s, l]| match kind {
        3 => Some(l),
        4 => Some(s),
        _ if s < 0.08 => None,
        // Counted from the first one, either way round the circle.
        _ => {
            let from = *first.get_or_insert(h);
            Some((from + turn(h, from)) / 360.0)
        }
    });
    xs.fold(None, |r, x| Some(r.map_or([x, x], |[lo, hi]: [f32; 2]| [lo.min(x), hi.max(x)])))
}

/// Put three points on hue curve `kind` round `range`, where the curve is now: the middle one is there to be dragged.
pub fn add_hue_points(kind: usize, pts: &mut Vec<[f32; 2]>, [lo, hi]: [f32; 2]) {
    let half = ((hi - lo) / 2.0).clamp(0.04, 0.45);
    let mid = (lo + hi) / 2.0;
    let mid = if kind > 2 { mid.clamp(half, 1.0 - half) } else { mid };
    let place = |x: f32| if kind > 2 { x.clamp(0.0, 1.0) } else { x.rem_euclid(1.0) };
    let new = [mid - half, mid, mid + half].map(place).map(|x| [x, hue_curve(kind, pts, x).clamp(0.0, 1.0)]);
    pts.retain(|p| {
        let d = (p[0] - mid).abs();
        (if kind > 2 { d } else { d.min(1.0 - d) }) > half + 0.01
    });
    pts.extend(new);
    pts.sort_by(|a, b| a[0].total_cmp(&b[0]));
}

/// The hue curves worked out in steps, for speed.
struct HueCurves([Option<[f32; 257]>; 5]);

impl HueCurves {
    /// None: they change nothing.
    fn of(g: &Grade) -> Option<Self> {
        let lut = |k: usize| (!g.hue_curves[k].is_empty()).then(|| std::array::from_fn(|i| hue_curve(k, &g.hue_curves[k], i as f32 / 256.0).clamp(0.0, 1.0)));
        (!no_curves(&g.hue_curves)).then(|| Self(std::array::from_fn(lut)))
    }

    /// Curve `k` at `x`, as -1..1.
    fn at(&self, k: usize, x: f32) -> f32 {
        self.0[k].as_ref().map_or(0.0, |l| {
            let x = x.clamp(0.0, 1.0) * 256.0;
            let i = (x as usize).min(255);
            (l[i] + (l[i + 1] - l[i]) * (x - i as f32)) * 2.0 - 1.0
        })
    }

    fn apply(&self, c: [f32; 3]) -> [f32; 3] {
        let luma = |c: [f32; 3]| 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
        let mut c = c.map(|v| v.clamp(0.0, 1.0));
        let [h, s, l] = hsl(c);
        let hue = h / 360.0;
        // Up to a quarter turn each way, at the same brightness.
        let turn = self.at(0, hue) * 90.0;
        if turn != 0.0 && s > 0.0 {
            let (hi, lo) = (c[0].max(c[1]).max(c[2]), c[0].min(c[1]).min(c[2]));
            let to = (h + turn).rem_euclid(360.0) / 60.0;
            let ramp = |n: f32| lo + (hi - lo) * (2.0 - ((to + n).rem_euclid(6.0) - 3.0).abs()).clamp(0.0, 1.0);
            c = [ramp(3.0), ramp(1.0), ramp(5.0)];
            let d = l - luma(c);
            c = c.map(|v| v + d);
        }
        let sat = (1.0 + self.at(1, hue)) * (1.0 + self.at(3, l)) * (1.0 + self.at(4, s));
        // Greys have no hue to go by, so they keep their brightness.
        let lum = 1.0 + self.at(2, hue) * s;
        c.map(|v| (l + (v - l) * sat) * lum)
    }
}

/// Monotone cubic (Fritsch–Carlson) through the points: smooth, and never overshoots.
pub fn curve(pts: &[[f32; 2]], x: f32) -> f32 {
    match pts.len() {
        0 => return x,
        1 => return pts[0][1],
        _ => {}
    }
    let n = pts.len();
    if x <= pts[0][0] {
        return pts[0][1];
    }
    if x >= pts[n - 1][0] {
        return pts[n - 1][1];
    }
    let d: Vec<f32> = pts.windows(2).map(|w| (w[1][1] - w[0][1]) / (w[1][0] - w[0][0]).max(1e-6)).collect();
    let mut m: Vec<f32> = (0..n)
        .map(|i| match i {
            0 => d[0],
            i if i == n - 1 => d[n - 2],
            i if d[i - 1] * d[i] <= 0.0 => 0.0,
            i => (d[i - 1] + d[i]) / 2.0,
        })
        .collect();
    for i in 0..n - 1 {
        if d[i] == 0.0 {
            m[i] = 0.0;
            m[i + 1] = 0.0;
        } else {
            let (a, b) = (m[i] / d[i], m[i + 1] / d[i]);
            let s = a * a + b * b;
            if s > 9.0 {
                let t = 3.0 / s.sqrt();
                m[i] = t * a * d[i];
                m[i + 1] = t * b * d[i];
            }
        }
    }
    let i = pts.windows(2).position(|w| x < w[1][0]).unwrap_or(n - 2);
    let (p0, p1) = (pts[i], pts[i + 1]);
    let h = (p1[0] - p0[0]).max(1e-6);
    let t = (x - p0[0]) / h;
    let (t2, t3) = (t * t, t * t * t);
    (2.0 * t3 - 3.0 * t2 + 1.0) * p0[1] + (t3 - 2.0 * t2 + t) * h * m[i] + (-2.0 * t3 + 3.0 * t2) * p1[1] + (t3 - t2) * h * m[i + 1]
}

impl Grade {
    /// Decide what a file from an older version left open, so the grade looks as it did there.
    pub fn settle(&mut self) {
        for i in 0..=self.more.len() {
            let n = self.node_mut(i);
            n.s_curve.get_or_insert(n.contrast <= 1.0);
        }
    }

    /// Changes nothing: every node is off or at its defaults.
    pub fn is_identity(&self) -> bool {
        self.own_identity() && self.more.iter().all(|n| n.own_identity())
    }

    /// This node alone changes nothing.
    fn own_identity(&self) -> bool {
        self.off || self.settings() == Grade::default() && matches!(self.join, Join::Serial | Join::Parallel | Join::Layer(Blend::Normal))
    }

    /// Just this node's colour settings (no name, state, place or other nodes).
    pub fn settings(&self) -> Grade {
        Grade { off: false, label: String::new(), more: Vec::new(), join: Join::Serial, pos: None, ..self.clone() }
    }

    /// The grade for other footage: without what was followed or cut out in the picture it was made on.
    pub fn portable(mut self) -> Grade {
        for i in 0..=self.more.len() {
            let n = self.node_mut(i);
            n.alpha &= n.smart.take().is_none(); // without it there may be nothing left to cut out
            n.window.iter_mut().for_each(|w| w.track.clear());
        }
        self
    }

    /// Parts of the picture are cut out.
    pub fn cuts(&self) -> bool {
        self.nodes().any(|n| n.alpha && !n.off && n.limited())
    }

    /// Cut the clip out by the key of node `i`, or (None) leave it whole.
    pub fn cut_by(&mut self, i: Option<usize>) {
        (0..=self.more.len()).for_each(|k| self.node_mut(k).alpha = i == Some(k));
    }

    /// Node `i` (0 is this grade itself).
    pub fn node_mut(&mut self, i: usize) -> &mut Grade {
        if i == 0 { self } else { &mut self.more[i - 1] }
    }

    pub fn nodes(&self) -> impl Iterator<Item = &Grade> {
        std::iter::once(self).chain(&self.more)
    }

    /// Put node `i`'s settings back to defaults (and on), keeping its place, name and the nodes after it.
    pub fn reset_node(&mut self, i: usize) {
        let n = self.node_mut(i);
        let (label, more, join, pos) = (std::mem::take(&mut n.label), std::mem::take(&mut n.more), n.join, n.pos);
        let cst = n.cst.map(|_| crate::cst::Cst::default()); // a CST node stays one
        *n = Grade { label, more, join, pos, cst, ..Grade::default() }; // back on, too
    }

    /// Swap the settings of nodes `a` and `b` (node 1 keeps holding the rest of the chain).
    pub fn swap_nodes(&mut self, a: usize, b: usize) {
        if a == b {
            return;
        }
        // The contents swap; the tiles and their wires stay where they were, so the chain still reads in order.
        self.edit(|all| {
            let (pa, pb) = ((all[a].pos, all[a].join), (all[b].pos, all[b].join));
            all.swap(a, b);
            ((all[a].pos, all[a].join), (all[b].pos, all[b].join)) = (pa, pb);
        });
    }

    /// Work on the nodes as one list, which mustn't end up empty.
    fn edit(&mut self, f: impl FnOnce(&mut Vec<Grade>)) {
        let more = std::mem::take(&mut self.more);
        let mut all: Vec<Grade> = std::iter::once(self.clone()).chain(more).collect();
        f(&mut all);
        *self = all.remove(0);
        self.more = all;
    }

    /// The nodes that share their input with node `i`, itself included.
    pub fn group(&self, i: usize) -> std::ops::Range<usize> {
        let serial = |k: &usize| *k == 0 || self.more[*k - 1].join == Join::Serial;
        let count = self.more.len() + 1;
        (0..=i).rev().find(serial).unwrap_or(0)..(i + 1..count).find(serial).unwrap_or(count)
    }

    pub fn insert_node(&mut self, at: usize, node: Grade) {
        self.edit(|all| all.insert(at, node));
    }

    /// Take node `from` out of the chain, or out of its group, and put it back in as serial node number `to`, tile
    /// and all.
    pub fn move_node(&mut self, from: usize, to: usize) {
        self.edit(|all| {
            let n = pull(all, from);
            all.insert(to, n);
        });
    }

    /// Remove node `i`; the last node left is reset instead.
    pub fn remove_node(&mut self, i: usize) {
        if self.more.is_empty() {
            return self.reset_node(0);
        }
        self.edit(|all| _ = pull(all, i));
    }

    /// Temperature and tint as what each channel is multiplied by.
    fn white(&self) -> [f32; 3] {
        [1.0 + 0.3 * self.temperature, 1.0 - 0.3 * self.tint, 1.0 - 0.3 * self.temperature]
    }

    /// The nodes before node `i`: what it receives has been through these. None: it's among the first. (The nodes of a
    /// group all receive the same.)
    pub fn before(&self, i: usize) -> Option<Grade> {
        let first = self.group(i).start;
        let g = self.spaced();
        (first > 0).then(|| Grade { more: g.more[..first - 1].to_vec(), ..g })
    }

    /// The colour space node `i` works in, unless its HDR wheels name one: what the colour space node before it makes, or
    /// what the next one after it expects.
    pub fn space(&self, i: usize) -> Space {
        let (all, group): (Vec<&Grade>, _) = (self.nodes().collect(), self.group(i));
        let before = all[..group.start].iter().rev().find_map(|n| n.cst.map(|c| if n.off { (c.in_gamut, c.in_curve) } else { (c.out_gamut, c.out_curve) }));
        before.or_else(|| all[group.end..].iter().find_map(|n| n.cst.map(|c| (c.in_gamut, c.in_curve)))).unwrap_or(REC709)
    }

    /// The same grade with every node's space written down, so its nodes can be used without each other.
    pub fn spaced(&self) -> Grade {
        let mut g = self.clone();
        for i in (0..=self.more.len()).filter(|&i| self.nodes().nth(i).is_some_and(|n| !n.hdr.rests())) {
            g.node_mut(i).hdr.space.get_or_insert(self.space(i));
        }
        g
    }

    /// This node with its wheels, contrast, temperature, tint, shadows and highlights at rest.
    pub fn level(&self) -> Grade {
        let d = Grade::default();
        Grade { lift: d.lift, gamma: d.gamma, gain: d.gain, offset: d.offset, luma: d.luma, log_shadow: d.log_shadow, log_mid: d.log_mid, log_high: d.log_high, log_range: d.log_range, hdr: d.hdr, contrast: d.contrast, s_curve: d.s_curve, pivot: d.pivot, temperature: 0.0, tint: 0.0, shadows: 0.0, highlights: 0.0, ..self.clone() }
    }

    /// Balance the picture whose colours, as this node receives them, are `px`: grey is grey, the darkest and the
    /// brightest parts are nearly black and white, the middle isn't too dark. Replaces the wheels, contrast,
    /// temperature and tint. False: there's too little in the picture.
    // shortcut: goes by the whole picture, also where the node has a window or key; weigh by its key if people miss that.
    pub fn auto(&mut self, px: &[[f32; 3]]) -> bool {
        if px.len() < 100 {
            return false;
        }
        let mut g = self.level();
        // Clipped and nearly black pixels say nothing about the light.
        let mut lit: Vec<[f32; 3]> = px.iter().copied().filter(|c| c.iter().all(|v| *v < 0.98) && luma(*c) > 0.06).collect();
        if lit.len() >= 100 {
            let mean = |v: &[[f32; 3]]| -> [f32; 3] { std::array::from_fn(|c| v.iter().map(|p| p[c]).sum::<f32>() / v.len() as f32) };
            // Again and again: what looks greyest under the balance so far is made grey.
            let mut from = mean(&lit);
            for _ in 0..6 {
                g.neutral_at(from);
                (g.temperature, g.tint) = (g.temperature.clamp(-0.6, 0.6), g.tint.clamp(-0.6, 0.6));
                let wb = g.white();
                let colourful = |c: &[f32; 3]| hsl(std::array::from_fn(|i| c[i] * wb[i]))[1];
                let n = lit.len() / 4;
                lit.select_nth_unstable_by(n, |a, b| colourful(a).total_cmp(&colourful(b)));
                from = mean(&lit[..n]);
            }
        }
        let wb = g.white();
        let ends: [[f32; 2]; 3] = std::array::from_fn(|c| quantiles(px.iter().map(|p| p[c] * wb[c]).collect(), [0.005, 0.995]));
        let low = ends.iter().map(|e| e[0]).fold(1.0, f32::min);
        let high = ends.iter().map(|e| e[1]).fold(0.0, f32::max);
        if high - low < 0.05 {
            return false; // one flat colour
        }
        let low = low.min(0.16);
        // White is one level for all channels, or it would spoil the balance; black may take a little cast out.
        let black = ends.map(|e| e[0].min(low + 0.04));
        let white = high.max(black.iter().copied().fold(0.0, f32::max) + 0.5);
        g.end_at(std::array::from_fn(|c| black[c] / wb[c]), false);
        g.end_at(std::array::from_fn(|c| white / wb[c]), true);
        let [mid] = quantiles(px.iter().map(|p| luma(std::array::from_fn(|c| g.primary(c, p[c])))).collect(), [0.5]);
        g.gamma[3] = ((mid.clamp(0.02, 0.98).ln() / 0.42f32.ln()).log2() * 0.5).clamp(-0.5, 0.5);
        *self = g;
        true
    }

    /// A node that gives a picture with the colours `from` the look of one with the colours `to`, within the reach of the
    /// Color page's wheels.
    // shortcut: goes by one frame and how often each level occurs, so very different scenes match only roughly.
    pub fn matched(from: &[[f32; 3]], to: &[[f32; 3]]) -> Option<Grade> {
        if from.len() < 100 || to.len() < 100 {
            return None;
        }
        const AT: [f32; 7] = [0.02, 0.1, 0.25, 0.5, 0.75, 0.9, 0.98];
        let channel = |px: &[[f32; 3]], c: usize| quantiles(px.iter().map(|p| p[c]).collect(), AT);
        let all = |px: &[[f32; 3]]| [channel(px, 0), channel(px, 1), channel(px, 2), quantiles(px.iter().map(|p| luma(*p)).collect(), AT)];
        // Lift, gamma and gain that bring the levels `x` closest to `y`.
        let fit = |x: [f32; 7], y: [f32; 7]| -> [f32; 3] {
            let mean = |v: [f32; 7]| v.iter().sum::<f32>() / 7.0;
            let mx = mean(x);
            let var = x.iter().map(|v| (v - mx).powi(2)).sum::<f32>();
            let one = |i: i32| {
                let gamma = i as f32 * 0.05;
                let u = y.map(|v| v.max(0.0).powf(2f32.powf(gamma)));
                let mu = mean(u);
                let b = if var < 1e-4 { 1.0 } else { ((0..7).map(|i| (x[i] - mx) * (u[i] - mu)).sum::<f32>() / var).clamp(0.4, 2.2) };
                let a = mu - b * mx;
                let off = (0..7).map(|i| ((a + b * x[i]).max(0.0).powf(2f32.powf(-gamma)) - y[i]).powi(2)).sum::<f32>();
                (off + 1e-3 * gamma * gamma, [a, gamma, a + b - 1.0])
            };
            (-12..=12).map(one).min_by(|a, b| a.0.total_cmp(&b.0)).unwrap().1
        };
        let (levels, goal, wide) = ([0, 1, 2].map(|c| channel(from, c)), all(to), variety(to));
        // Saturation widens all channels as gain does each: try some, fit the rest, and see which comes closest.
        let tries = std::iter::once(0.0).chain((4..=20).map(|i| i as f32 / 10.0)).map(|k| {
            let plain: Vec<[f32; 3]> = to.iter().map(|c| { let l = luma(*c); c.map(|v| l + (v - l) / k.max(0.4)) }).collect();
            let f: [[f32; 3]; 3] = std::array::from_fn(|c| fit(levels[c], channel(&plain, c)));
            let part = |i: usize| [f[0][i], f[1][i], f[2][i]];
            let g = Grade { lift: wheel_for(part(0), 0.25, 0.5), gamma: wheel_for(part(1), 0.5, 1.0), gain: wheel_for(part(2), 0.5, 1.0), saturation: k, ..Grade::default() };
            let m = g.matrix();
            let made: Vec<[f32; 3]> = from.iter().map(|p| {
                let v: [f32; 3] = std::array::from_fn(|c| g.primary(c, p[c]));
                std::array::from_fn(|c| (0..3).map(|n| m[c][n] * v[n]).sum::<f32>().clamp(0.0, 1.0))
            }).collect();
            let off = all(&made).iter().flatten().zip(goal.iter().flatten()).map(|(a, b)| (a - b).powi(2)).sum::<f32>() / 28.0;
            (off + 2.0 * (variety(&made) - wide).powi(2) + 2e-4 * (k - 1.0).powi(2), g)
        });
        tries.min_by(|a, b| a.0.total_cmp(&b.0)).map(|t| t.1)
    }

    /// The per-channel part (temperature/tint, offset, lift/gain, gamma, contrast) for input `x`.
    fn primary(&self, c: usize, x: f32) -> f32 {
        let wb = self.white()[c];
        let mut v = x * wb + self.offset[3] + self.offset[c];
        let (lift, gain) = (self.lift[3] + self.lift[c], 1.0 + self.gain[3] + self.gain[c]);
        v = lift + v * (gain - lift);
        v = v.max(0.0).powf(2f32.powf(-(self.gamma[3] + self.gamma[c])));
        v = self.log_wheels(c, v);
        let k = self.contrast;
        if k > 1.0 && self.s_curve == Some(true) {
            // The same slope at the pivot as the straight line, flattening out towards 0 and 1.
            let p = self.pivot.clamp(0.001, 0.999);
            let bend = |v: f32, room: f32| room * (v.max(0.0) / room).powf(k);
            v = if v < p { bend(v, p) } else { v.max(1.0) - bend(1.0 - v, 1.0 - p) };
        } else {
            v = (v - self.pivot) * k + self.pivot;
        }
        // Black and white stay put; the pull is strongest a third in from its own end.
        let x = v.clamp(0.0, 1.0);
        v + 0.9 * x * (1.0 - x) * (self.shadows * (1.0 - x) + self.highlights * x)
    }

    /// The log wheels: a curve whose dark, middle and bright part are moved. Its points never fall, so tones keep their order.
    fn log_wheels(&self, c: usize, v: f32) -> f32 {
        if [self.log_shadow, self.log_mid, self.log_high] == [[0.0; 4]; 3] {
            return v;
        }
        let [s, m, h] = [self.log_shadow, self.log_mid, self.log_high].map(|w| w[3] + w[c]);
        let low = self.log_range[0].clamp(0.02, 0.9);
        let high = self.log_range[1].clamp(low + 0.04, 0.96);
        // Where two parts meet both wheels count half, so all three together are an offset.
        let mid = (low + high) / 2.0;
        let mut pts = [[0.0, s], [low, low + (s + m) / 2.0], [mid, mid + m], [high, high + (m + h) / 2.0], [1.0, 1.0 + h]];
        for i in 1..5 {
            pts[i][1] = pts[i][1].max(pts[i - 1][1]);
        }
        let x = v.clamp(0.0, 1.0);
        v - x + curve(&pts, x) // past black and white it goes straight on
    }

    /// Temperature and tint that make `rgb` grey.
    pub fn neutral_at(&mut self, rgb: [f32; 3]) {
        let [r, g, b] = rgb.map(|v| v.max(0.004));
        self.temperature = ((b - r) / (b + r) / 0.3).clamp(-1.0, 1.0);
        let both = (r * (1.0 + 0.3 * self.temperature) + b * (1.0 - 0.3 * self.temperature)) / 2.0;
        self.tint = ((1.0 - both / g) / 0.3).clamp(-1.0, 1.0);
    }

    /// The lift and gain that make `rgb` black, or (`white`) white, and leave the other end where it is. Within
    /// the wheels' reach.
    pub fn end_at(&mut self, rgb: [f32; 3], white: bool) {
        // As lift and gain receive it.
        let wb = self.white();
        let at: [f32; 3] = std::array::from_fn(|c| rgb[c] * wb[c] + self.offset[3] + self.offset[c]);
        let need: [[f32; 2]; 3] = std::array::from_fn(|c| {
            let (lift, gain) = (self.lift[3] + self.lift[c], 1.0 + self.gain[3] + self.gain[c]);
            // The inputs that come out as 0 and 1.
            let slope = (gain - lift).max(0.05);
            let (black, bright) = if white { (-lift / slope, at[c]) } else { (at[c], (1.0 - lift) / slope) };
            let slope = 1.0 / (bright - black).max(0.05);
            [(-black * slope).clamp(-0.75, 0.75), ((1.0 - black) * slope - 1.0).clamp(-0.9, 1.5)]
        });
        for (i, wheel) in [&mut self.lift, &mut self.gain].into_iter().enumerate() {
            let master = 0.2126 * need[0][i] + 0.7152 * need[1][i] + 0.0722 * need[2][i];
            *wheel = [need[0][i] - master, need[1][i] - master, need[2][i] - master, master];
        }
        (self.luma[0], self.luma[2]) = (0.0, 0.0);
        (self.log_shadow, self.log_high) = ([0.0; 4], [0.0; 4]);
    }

    /// How much `luma` changes a brightness of `x`.
    fn luma_shift(&self, x: f32) -> f32 {
        let [lift, gamma, gain] = self.luma;
        (lift + x * (1.0 + gain - lift)).max(0.0).powf(2f32.powf(-gamma)) - x
    }

    /// Channel `c`'s curves and the soft clip.
    fn tone(&self, c: usize, x: f32) -> f32 {
        let bend = |i: usize, x: f32| x + (curve(&self.curves[i], x) - x) * self.curve_mix[i];
        let v = bend(c + 1, bend(0, x));
        // Up to a knee nothing changes; past it values close in on the limit.
        let squeeze = |v: f32, cut: f32, soft: f32| {
            let (limit, w) = (1.0 - cut * 0.5, soft * 0.5);
            let over = v - (limit - w);
            if over <= 0.0 || cut + soft == 0.0 { v } else if w == 0.0 { limit } else { limit - w * (-over / w).exp() }
        };
        let [low, low_soft, high, high_soft] = self.soft_clip;
        1.0 - squeeze(1.0 - squeeze(v, high, high_soft), low, low_soft)
    }

    /// The mixer, then hue rotation and saturation about the luma axis (the usual colour-matrix forms).
    fn matrix(&self) -> [[f32; 3]; 3] {
        let (r, g, b) = (0.2126f32, 0.7152f32, 0.0722f32);
        let (c, s) = (self.hue.to_radians().cos(), self.hue.to_radians().sin());
        let hue = [
            [r + c * (1.0 - r) - s * r, g - c * g - s * g, b - c * b + s * (1.0 - b)],
            [r - c * r + s * 0.143, g + c * (1.0 - g) + s * 0.140, b - c * b - s * 0.283],
            [r - c * r - s * (1.0 - r), g - c * g + s * g, b + c * (1.0 - b) + s * b],
        ];
        let k = self.saturation;
        let sat = [[r + (1.0 - r) * k, g - g * k, b - b * k], [r - r * k, g + (1.0 - g) * k, b - b * k], [r - r * k, g - g * k, b + (1.0 - b) * k]];
        let times = |a: [[f32; 3]; 3], b: [[f32; 3]; 3]| std::array::from_fn(|i| std::array::from_fn(|j| (0..3).map(|n| a[i][n] * b[n][j]).sum()));
        let m = times(sat, hue);
        self.mixer.as_ref().map_or(m, |x| times(m, x.matrix()))
    }

    /// Grade the RGBA bytes of a picture `w` pixels wide, shown at source time `t`, in place: every node in order.
    /// Black where it's cut out.
    pub fn apply_rgba(&self, rgba: &mut [u8], w: usize, t: i64) {
        self.apply_cut(rgba, w, Spot::all(w, rgba.len() / 4 / w.max(1)), t);
        if self.cuts() {
            crate::comp::par_chunks(rgba, w.max(1) * 4, |_, row| {
                for p in row.chunks_exact_mut(4) {
                    let a = p[3] as u32;
                    (0..3).for_each(|c| p[c] = ((p[c] as u32 * a + 127) / 255) as u8);
                    p[3] = 255;
                }
            });
        }
    }

    /// The same for an opaque picture, with how much of it is left in its alpha; the colours aren't multiplied by that.
    /// `spot`: the clip's own frame in the picture, which is bigger when the clip was scaled past it.
    pub fn apply_cut(&self, rgba: &mut [u8], w: usize, spot: Spot, t: i64) {
        let all: Vec<&Grade> = self.nodes().collect();
        let mut next = 0;
        for group in all.chunk_by(|_, n| n.join != Join::Serial) {
            let space = self.space(next); // the same for the whole group
            next += group.len();
            if let Some(n) = group.iter().find(|n| n.highlight) {
                n.limit(&rgba.to_vec(), None, rgba, w, spot, t);
                return; // the nodes after it would only hide what's selected
            }
            let [n] = group else {
                join(group, rgba, w, spot, t, space);
                continue;
            };
            if !n.own_identity() {
                let before = n.limited().then(|| rgba.to_vec());
                n.run(rgba, w, spot, t, space);
                if let Some(before) = before {
                    n.limit(&before, None, rgba, w, spot, t);
                }
            }
        }
    }

    /// It has a key: it doesn't work on the whole picture.
    pub fn limited(&self) -> bool {
        self.qualifier.is_some() || self.window.is_some() || self.smart.is_some() || self.key_gain != 1.0 || self.key_invert
    }

    /// This node on the whole picture, whatever it's limited to. `space`: what the HDR wheels work in by themselves.
    fn run(&self, rgba: &mut [u8], w: usize, spot: Spot, t: i64, space: Space) {
        if let Some(c) = &self.cst {
            let c = c.prepare();
            per_pixel(rgba, |rgb| c.apply(rgb));
        }
        if !self.hdr.rests() {
            let h = self.hdr.ready(self.hdr.space.unwrap_or(space));
            crate::comp::par_chunks(rgba, w.max(1) * 4, |_, row| row.chunks_exact_mut(4).for_each(|p| {
                let o = h.apply([p[0], p[1], p[2]]);
                p[..3].copy_from_slice(&o);
            }));
        }
        if (Grade { hdr: Hdr::default(), cst: None, qualifier: None, window: None, smart: None, lut: None, key_gain: 1.0, key_invert: false, alpha: false, detail: 0.0, fx: Vec::new(), ..self.settings() }) != Grade::default() {
            self.apply_own(rgba);
        }
        if self.detail != 0.0 {
            self.midtone_detail(rgba, w, spot.h);
        }
        if let Some(l) = self.lut.as_deref().and_then(crate::lut::get) {
            per_pixel(rgba, |rgb| l.apply(rgb));
        }
        if self.fx.iter().any(|f| !f.off) && w > 0 {
            let mut c = Comp::new();
            self.fx.iter().filter(|f| !f.off).for_each(|f| _ = c.add_effect(f.op.clone()));
            // shortcut: on a clip scaled past its own frame their sizes and centres go by the timeline's; give `fx` a Spot if that's seen.
            // They work on the whole picture, also where a node before this one cut some of it out.
            let mut img = Img::from_rgba(rgba, w, rgba.len() / 4 / w);
            crate::comp::par_chunks(&mut img.px, w, |_, row| row.iter_mut().for_each(|p| p[3] = 1.0));
            let out = c.render(img, t, None).to_rgba();
            crate::comp::par_chunks(rgba, w * 4, |y, row| row.chunks_exact_mut(4).zip(out[y * w * 4..].chunks_exact(4)).for_each(|(p, o)| p[..3].copy_from_slice(&o[..3])));
        }
    }

    /// Bring out or soften the detail of the middle tones. The colours keep their distance from grey.
    /// `tall`: the height of the clip's frame, which its reach goes by.
    fn midtone_detail(&self, rgba: &mut [u8], w: usize, tall: usize) {
        let h = rgba.len() / 4 / w.max(1);
        if w == 0 || h == 0 {
            return;
        }
        let soft = Soft::of(rgba, w, h, 24.0 * tall as f32 / 1080.0, luma);
        let k = self.detail.clamp(-1.0, 1.0) * if self.detail > 0.0 { 2.0 } else { 1.0 };
        crate::comp::par_chunks(rgba, w * 4, |y, row| {
            for (x, p) in row.chunks_exact_mut(4).enumerate() {
                let l = luma([p[0], p[1], p[2]].map(|v| v as f32 / 255.0));
                let d = l - soft.at(x, y);
                // Nothing at black and white, and less across hard edges, which would get a halo.
                let add = k * d / (1.0 + (d / 0.15).powi(2)) * 4.0 * l * (1.0 - l) * 255.0;
                (0..3).for_each(|c| p[c] = (p[c] as f32 + add).round().clamp(0.0, 255.0) as u8);
            }
        });
    }

    /// Keep the node's result only where its qualifier, window and smart mask say so (highlighting: grey elsewhere).
    /// `under`: what shows there, and how the result mixes with it; else `before`, which the node worked on.
    fn limit(&self, before: &[u8], under: Option<(&[u8], Blend)>, rgba: &mut [u8], w: usize, spot: Spot, t: i64) {
        let h = before.len() / 4 / w.max(1);
        let (left, top) = (spot.x as f32, spot.y as f32);
        let window = self.window.as_ref().map(|k| {
            let cover = k.shape.cover(spot.w, spot.h, k.ellipse);
            // A tracked window: look up where each pixel was before the picture moved.
            let back = (!k.track.is_empty()).then(|| invert(&crate::track::norm_to_px(&k.at(t), spot.w, spot.h))).flatten();
            move |x: usize, y: usize| match &back {
                None => cover(x as f32 - left + 0.5, y as f32 - top + 0.5),
                Some(m) => {
                    let q = apply(m, [(x as f32 - left) as f64, (y as f32 - top) as f64]);
                    cover(q[0] as f32 + 0.5, q[1] as f32 + 0.5)
                }
            }
        });
        let smart = self.smart.as_ref().and_then(|m| {
            let k = m.coverage(t, spot.w, spot.h, |i| {
                let i = (i / spot.w + spot.y) * w + i % spot.w + spot.x;
                (0.2126 * before[i * 4] as f32 + 0.7152 * before[i * 4 + 1] as f32 + 0.0722 * before[i * 4 + 2] as f32) / 255.0
            })?;
            // Past the clip's frame it goes on as it ends there.
            let inside = |v: usize, from: usize, len: usize| v.saturating_sub(from).min(len - 1);
            Some(move |x: usize, y: usize| k[inside(y, spot.y, spot.h) * spot.w + inside(x, spot.x, spot.w)])
        });
        let matte = self.qualifier.as_ref().and_then(|q| q.finished(before, w, h, spot.h));
        let rows = h.div_ceil(threads()).max(1) * w.max(1) * 4;
        std::thread::scope(|s| {
            let (cut, (below, blend)) = (self.alpha && !self.highlight, under.unwrap_or((before, Blend::Normal)));
            for (part, ((out, src), below)) in rgba.chunks_mut(rows).zip(before.chunks(rows)).zip(below.chunks(rows)).enumerate() {
                let (window, smart, matte) = (&window, &smart, &matte);
                s.spawn(move || {
                    for (i, ((o, b), u)) in out.chunks_exact_mut(4).zip(src.chunks_exact(4)).zip(below.chunks_exact(4)).enumerate() {
                        let i = part * rows / 4 + i;
                        let rgb = [b[0], b[1], b[2]].map(|v| v as f32 / 255.0);
                        let mut k = window.as_ref().map_or(1.0, |c| c(i % w, i / w));
                        k *= smart.as_ref().map_or(1.0, |m| m(i % w, i / w));
                        if let Some(q) = self.qualifier.as_ref().filter(|_| k > 0.0) {
                            k *= matte.as_ref().map_or_else(|| q.matte(rgb), |m| m(i % w, i / w));
                        }
                        k = (if self.key_invert { 1.0 - k } else { k } * self.key_gain).clamp(0.0, 1.0);
                        o[3] = if cut { (k * 255.0 + 0.5) as u8 } else { u[3] };
                        let grey = (0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2]) * 0.35 + 0.2;
                        for c in 0..3 {
                            let (off, on) = if self.highlight && self.highlight_matte { (0.0, 255.0) } else if self.highlight { (grey * 255.0, b[c] as f32) } else if blend == Blend::Normal { (u[c] as f32, o[c] as f32) } else { (u[c] as f32, blend.solid(u[c] as f32 / 255.0, o[c] as f32 / 255.0) * 255.0) };
                            o[c] = (off + (on - off) * k + 0.5) as u8;
                        }
                    }
                });
            }
        });
    }

    fn apply_own(&self, rgba: &mut [u8]) {
        const N: usize = 1024;
        let prim: [[f32; 256]; 3] = std::array::from_fn(|c| std::array::from_fn(|x| self.primary(c, x as f32 / 255.0)));
        let curves: [[u8; N + 1]; 3] = std::array::from_fn(|c| {
            std::array::from_fn(|i| {
                let x = i as f32 / N as f32;
                (self.tone(c, x).clamp(0.0, 1.0) * 255.0 + 0.5) as u8
            })
        });
        let (m, boost, hues) = (self.matrix(), self.boost, HueCurves::of(self));
        let luma: Option<[f32; N + 1]> = (self.luma != [0.0; 3]).then(|| std::array::from_fn(|i| self.luma_shift(i as f32 / N as f32)));
        let per = (rgba.len() / 4).div_ceil(threads()).max(1) * 4;
        std::thread::scope(|s| {
            for chunk in rgba.chunks_mut(per) {
                let (prim, curves, m, hues, luma) = (&prim, &curves, &m, &hues, &luma);
                s.spawn(move || {
                    for p in chunk.chunks_exact_mut(4) {
                        let v = [prim[0][p[0] as usize], prim[1][p[1] as usize], prim[2][p[2] as usize]];
                        let mut o: [f32; 3] = std::array::from_fn(|c| m[c][0] * v[0] + m[c][1] * v[1] + m[c][2] * v[2]);
                        if let Some(t) = luma {
                            let l = 0.2126 * o[0] + 0.7152 * o[1] + 0.0722 * o[2];
                            let d = t[(l.clamp(0.0, 1.0) * N as f32 + 0.5) as usize];
                            o = o.map(|x| x + d);
                        }
                        if boost != 0.0 {
                            let l = 0.2126 * o[0] + 0.7152 * o[1] + 0.0722 * o[2];
                            let k = 1.0 + boost * (1.0 - (o[0].max(o[1]).max(o[2]) - o[0].min(o[1]).min(o[2]))).max(0.0);
                            o = o.map(|x| l + (x - l) * k);
                        }
                        if let Some(h) = hues {
                            o = h.apply(o);
                        }
                        for c in 0..3 {
                            p[c] = curves[c][(o[c].clamp(0.0, 1.0) * N as f32 + 0.5) as usize];
                        }
                    }
                });
            }
        });
    }
}

/// The nodes of a group, each on the same picture, put together again.
fn join(group: &[&Grade], rgba: &mut [u8], w: usize, spot: Spot, t: i64, space: Space) {
    let (input, row) = (rgba.to_vec(), w.max(1) * 4);
    // What the parallel ones change, added up before it's cut off at black and white: their order doesn't matter.
    let mut sum: Vec<i16> = Vec::new();
    for (i, n) in group.iter().enumerate().filter(|(i, n)| !n.off && (!n.own_identity() || *i > 0 && n.join != Join::Parallel)) {
        let mut out = input.clone();
        n.run(&mut out, w, spot, t, space);
        match n.join {
            Join::Layer(blend) if i > 0 => {
                n.limit(&input, Some((rgba, blend)), &mut out, w, spot, t);
                rgba.copy_from_slice(&out);
            }
            _ => {
                if n.limited() {
                    n.limit(&input, None, &mut out, w, spot, t);
                }
                if group[1].join != Join::Parallel {
                    rgba.copy_from_slice(&out);
                    continue;
                }
                sum.resize(input.len(), 0);
                crate::comp::par_chunks(&mut sum, row, |y, sum| {
                    sum.iter_mut().zip(&out[y * row..]).zip(&input[y * row..]).for_each(|((s, o), b)| *s += *o as i16 - *b as i16);
                });
            }
        }
    }
    if !sum.is_empty() {
        crate::comp::par_chunks(rgba, row, |y, px| px.iter_mut().zip(&sum[y * row..]).for_each(|(o, s)| *o = (*o as i16 + s).clamp(0, 255) as u8));
    }
}

fn threads() -> usize {
    crate::comp::threads()
}

/// Run `f` over the colours of 8-bit pixels, split across threads.
fn per_pixel(rgba: &mut [u8], f: impl Fn([f32; 3]) -> [f32; 3] + Sync) {
    let per = (rgba.len() / 4).div_ceil(threads()).max(1) * 4;
    std::thread::scope(|s| {
        for chunk in rgba.chunks_mut(per) {
            let f = &f;
            s.spawn(move || {
                for p in chunk.chunks_exact_mut(4) {
                    let o = f([p[0], p[1], p[2]].map(|v| v as f32 / 255.0));
                    for i in 0..3 {
                        p[i] = (o[i].clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                    }
                }
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn graded(g: &Grade, rgb: [u8; 3]) -> [u8; 3] {
        let mut px = [rgb[0], rgb[1], rgb[2], 255];
        g.apply_rgba(&mut px, 1, 0);
        [px[0], px[1], px[2]]
    }

    #[test]
    fn log_wheels_work_on_their_own_part() {
        let ramp = |g: &Grade| {
            let mut px: Vec<u8> = (0..=255u8).flat_map(|v| [v, v, v, 255]).collect();
            g.apply_rgba(&mut px, 256, 0);
            px.chunks_exact(4).map(|p| [p[0], p[1], p[2]]).collect::<Vec<_>>()
        };
        let all = [-0.5f32, 0.0, 0.5];
        for (a, b, c) in (0..27).map(|i| (all[i / 9], all[i / 3 % 3], all[i % 3])) {
            let r = ramp(&Grade { log_shadow: [0.0, 0.0, 0.0, a], log_mid: [0.0, 0.0, 0.0, b], log_high: [0.0, 0.0, 0.0, c], ..Default::default() });
            assert!(r.windows(2).all(|w| w[0][0] <= w[1][0]), "{a} {b} {c}");
        }
        let up = [0.0, 0.0, 0.0, 0.1];
        let dark = ramp(&Grade { log_shadow: up, ..Default::default() });
        assert!((25..=26).contains(&dark[0][0]) && dark[255][0] == 255 && dark[200][0] == 200, "{:?}", dark[0]);
        let bright = ramp(&Grade { log_high: [0.0, 0.0, 0.0, -0.1], ..Default::default() });
        assert!(bright[0][0] == 0 && bright[40][0] == 40 && (229..=230).contains(&bright[255][0]), "{:?}", bright[255]);
        let (three, offset) = (ramp(&Grade { log_shadow: up, log_mid: up, log_high: up, ..Default::default() }), ramp(&Grade { offset: up, ..Default::default() }));
        assert!(three.iter().zip(&offset).all(|(a, b)| a[0].abs_diff(b[0]) <= 1));
        let c = balance(0.3, 0.6);
        let tinted = ramp(&Grade { log_mid: [c[0], c[1], c[2], 0.0], ..Default::default() });
        assert!(tinted[112][0].abs_diff(tinted[112][2]) > 20 && tinted[0] == [0; 3] && tinted[255] == [255; 3]);
        ramp(&Grade { log_mid: up, log_range: [0.9, 0.1], ..Default::default() });
        let mut g = Grade { log_shadow: up, log_high: up, ..Default::default() };
        g.end_at([0.2; 3], false);
        assert_eq!(ramp(&g)[51], [0; 3], "the black point is black");
        assert_eq!(Grade { log_mid: up, ..Default::default() }.level(), Grade::default());
    }

    /// The HDR wheels find the footage's curve in the nodes around them, also when the nodes are used apart.
    #[test]
    fn hdr_wheels_follow_the_colour_space_nodes() {
        use crate::cst::{Cst, Gamut, Tf};
        let hdr = |space| Grade { hdr: Hdr { space, all: [0.0, 0.0, 0.0, 1.0], ..Default::default() }, ..Default::default() };
        let apple = (Gamut::Rec2020, Tf::AppleLog);
        let cst = Grade { cst: Some(Cst { in_gamut: apple.0, in_curve: apple.1, ..Default::default() }), ..Default::default() };
        assert_eq!(hdr(None).space(0), REC709);
        let first = Grade { more: vec![cst.clone(), hdr(None)], ..hdr(None) };
        assert_eq!((first.space(0), first.space(2)), (apple, REC709), "before and after the transform");
        let mut off = first.clone();
        off.more[0].off = true;
        assert_eq!(off.space(2), apple, "switched off, the picture is still in log");
        assert_eq!(graded(&first.before(1).unwrap(), [100, 110, 120]), graded(&hdr(Some(apple)), [100, 110, 120]));
        assert_ne!(graded(&hdr(None), [100; 3]), graded(&hdr(Some(apple)), [100; 3]));
        // The same exposure before or after turning log into another log is the same light.
        let into = Cst { in_gamut: apple.0, in_curve: apple.1, out_gamut: Gamut::DissolveWide, out_curve: Tf::DissolveLog, tone_map: false };
        let a = Grade { more: vec![Grade { cst: Some(into), ..Default::default() }], ..hdr(None) };
        let b = Grade { cst: Some(into), more: vec![hdr(None)], ..Default::default() };
        for v in [70, 100, 130, 160] {
            assert!(graded(&a, [v; 3])[1].abs_diff(graded(&b, [v; 3])[1]) <= 2, "{v}");
        }
        let side = Grade { more: vec![Grade { join: Join::Parallel, ..hdr(None) }, cst], ..Default::default() };
        assert_eq!(side.space(1), apple);
        assert_eq!(graded(&side, [110; 3]), graded(&Grade { more: vec![side.more[1].clone()], ..hdr(None) }, [110; 3]));
        assert!(!hdr(None).is_identity() && Grade::default().is_identity());
        assert_eq!(hdr(None).level(), Grade::default());
    }

    /// Where a flat picture ends there's nothing to bring out.
    #[test]
    fn detail_draws_no_outline_round_a_small_picture() {
        let mut img = Img::new(400, 270);
        for y in 60..200 {
            (100..300).for_each(|x| img.px[y * 400 + x] = [0.5, 0.5, 0.5, 1.0]);
        }
        for detail in [1.0, -1.0] {
            let out = img.clone().graded(&Grade { detail, ..Grade::default() }, Spot::all(img.w, img.h), 0);
            assert!(out.px.iter().zip(&img.px).all(|(a, b)| a.iter().zip(b).all(|(a, b)| (a - b).abs() < 0.02)));
        }
    }

    #[test]
    fn detail_changes_only_the_middle_tones() {
        let (w, h) = (128, 72);
        // Fine stripes between two greys, with a colour cast.
        let made = |a: u8, b: u8, detail: f32| {
            let mut px: Vec<u8> = (0..w * h).flat_map(|i| { let v = if i % w / 2 % 2 == 0 { a } else { b }; [v, v, v.saturating_add(10), 255] }).collect();
            let was = px.clone();
            Grade { detail, ..Default::default() }.apply_rgba(&mut px, w, 0);
            let row = &px[h / 2 * w * 4..][..w * 4];
            let spread = row.chunks_exact(4).map(|p| p[0]).max().unwrap() - row.chunks_exact(4).map(|p| p[0]).min().unwrap();
            assert!(px.chunks_exact(4).all(|p| (p[2] as i32 - p[0] as i32 - 10).abs() <= 1), "the colours stay");
            (spread, was.iter().zip(&px).map(|(a, b)| a.abs_diff(*b)).max().unwrap())
        };
        assert!(made(110, 140, 1.0).0 > 45 && made(110, 140, -1.0).0 < 15, "{:?} {:?}", made(110, 140, 1.0), made(110, 140, -1.0));
        assert!(made(0, 4, 1.0).1 <= 1 && made(120, 120, 1.0).1 == 0);
    }

    #[test]
    fn grade_controls_do_what_they_say() {
        let id = Grade::default();
        for v in [[0, 0, 0], [12, 128, 250], [255, 255, 255]] {
            assert_eq!(graded(&id, v), v, "default is a no-op");
        }
        let gain = Grade { gain: [0.0, 0.0, 0.0, 1.0], ..Grade::default() };
        assert_eq!(graded(&gain, [50, 60, 70]), [100, 120, 140]);
        let lift = Grade { lift: [0.0, 0.0, 0.0, 0.2], ..Grade::default() };
        assert_eq!(graded(&lift, [0, 0, 0])[0], 51, "lift raises black");
        assert_eq!(graded(&lift, [255, 255, 255])[0], 255, "lift keeps white");
        let gray = Grade { saturation: 0.0, ..Grade::default() };
        let g = graded(&gray, [200, 40, 40]);
        assert!(g[0] == g[1] && g[1] == g[2], "{g:?}");
        let warm = Grade { temperature: 0.5, ..Grade::default() };
        let w = graded(&warm, [100, 100, 100]);
        assert!(w[0] > 100 && w[2] < 100);
        let bright = Grade { gamma: [0.0, 0.0, 0.0, 0.5], ..Grade::default() };
        assert!(graded(&bright, [64, 64, 64])[0] > 64);
        let hue = Grade { hue: 180.0, ..Grade::default() };
        let h = graded(&hue, [200, 60, 60]);
        assert!(h[0] < h[1] && h[0] < h[2], "red turns cyan: {h:?}");
        // Gain on the brightness alone: twice as bright, the channels as far apart as they were.
        let luma = Grade { luma: [0.0, 0.0, 1.0], ..Grade::default() };
        assert_eq!((graded(&luma, [60, 60, 60]), graded(&luma, [0, 0, 0])), ([120; 3], [0; 3]));
        let c = graded(&luma, [90, 60, 50]);
        assert!((c[0] - c[1]).abs_diff(30) <= 1 && (c[1] - c[2]).abs_diff(10) <= 1 && c[1] > 115, "{c:?}");
        // A wheel balance shifts colour but not luma.
        let b = balance(0.3, 0.6);
        assert!((0.2126 * b[0] + 0.7152 * b[1] + 0.0722 * b[2]).abs() < 1e-6);
        let p = puck(b);
        assert!((p[0] - 0.3).abs() < 1e-5 && (p[1] - 0.6).abs() < 1e-5);
    }

    #[test]
    fn a_nodes_key_cuts_the_picture_out() {
        // Two pixels, the first bright. The first node keeps bright parts and is the alpha output; the second darkens all.
        let px = [200, 200, 200, 255, 40, 40, 40, 255];
        let key = Qualifier { width: 360.0, lum: [0.5, 1.0], soft: 0.0, ..Default::default() };
        let half = Grade { gain: [0.0, 0.0, 0.0, -0.5], ..Grade::default() };
        let mut g = Grade { qualifier: Some(key.clone()), more: vec![half.clone()], ..Grade::default() };
        assert!(!g.cuts());
        g.cut_by(Some(0));
        let cut = |g: &Grade| {
            let mut p = px;
            let h = p.len() / 8;
            g.apply_cut(&mut p, 2, Spot::all(2, h), 0);
            [p[0], p[3], p[4], p[7]]
        };
        assert!(g.cuts());
        assert_eq!(cut(&g), [100, 255, 20, 0]);
        let mut flat = px;
        g.apply_rgba(&mut flat, 2, 0);
        assert_eq!(flat, [100, 100, 100, 255, 0, 0, 0, 255], "alone it's over black");
        g.key_invert = true;
        assert_eq!(cut(&g), [100, 0, 20, 255]);
        // In a group too, whichever node of it has the key.
        for join in [Join::Parallel, Join::Layer(Blend::Normal)] {
            let mut g = Grade { more: vec![Grade { join, qualifier: Some(key.clone()), ..half.clone() }], ..Grade::default() };
            g.cut_by(Some(1));
            assert_eq!(cut(&g), [100, 255, 40, 0], "{join:?}");
            g.swap_nodes(0, 1);
            // A layer covers what the nodes above it did to the colours, not the cut.
            assert_eq!((g.alpha, cut(&g)), (true, [if join == Join::Parallel { 100 } else { 200 }, 255, 40, 0]), "{join:?}");
        }
        g.off = true;
        assert!(!g.cuts());
        // On other footage it would cut out nothing, or everything.
        let g = Grade { smart: Some(Default::default()), alpha: true, ..Grade::default() };
        assert!(!g.portable().alpha);
    }

    #[test]
    fn effects_run_after_the_nodes_colours_and_inside_its_key() {
        let shot: Vec<u8> = (0..64 * 36).flat_map(|i| if i % 64 < 32 { [220, 120, 60, 255] } else { [30, 30, 30, 255] }).collect();
        let invert = Effect { op: Op::Invert, off: false };
        let run = |g: &Grade| {
            let mut p = shot.clone();
            g.apply_rgba(&mut p, 64, 0);
            ([p[0], p[1], p[2]], [p[63 * 4], p[63 * 4 + 1], p[63 * 4 + 2]])
        };
        let g = Grade { fx: vec![invert.clone()], ..Grade::default() };
        assert!(!g.is_identity());
        assert_eq!(run(&g), ([35, 135, 195], [225, 225, 225]));
        let g = Grade { gain: [0.0, 0.0, 0.0, -0.5], qualifier: Some(Qualifier { width: 360.0, lum: [0.4, 1.0], soft: 0.0, ..Default::default() }), ..g };
        assert_eq!(run(&g), ([145, 195, 225], [30, 30, 30]));
        let g = Grade { fx: vec![invert.clone(), Effect { off: true, ..invert }], ..Grade::default() };
        assert_eq!(run(&g).0, [35, 135, 195], "one that's off does nothing");
        assert_eq!(serde_json::from_str::<Grade>(&serde_json::to_string(&g).unwrap()).unwrap(), g);
    }

    #[test]
    fn contrast_bends_and_old_grades_stay_straight() {
        let g = Grade { contrast: 2.0, ..Grade::default() };
        let ramp: Vec<u8> = (0..=255).map(|v| graded(&g, [v; 3])[0]).collect();
        assert!((ramp[0], ramp[255]) == (0, 255) && ramp.windows(2).all(|w| w[0] <= w[1]));
        assert!(ramp[30] > 0 && ramp[225] < 255, "nothing is cut off");
        let mid = (0.435 * 255.0) as usize;
        assert!((ramp[mid + 5] as i32 - ramp[mid - 5] as i32 - 20).abs() <= 1, "twice as steep at the pivot");
        // A file from before the setting: the raised node keeps its straight line, untouched ones stay untouched.
        let mut saved = serde_json::to_value(Grade { contrast: 1.5, more: vec![Grade::default()], ..Grade::default() }).unwrap();
        assert!(saved.as_object_mut().unwrap().remove("s_curve").is_some() && saved["more"][0].as_object_mut().unwrap().remove("s_curve").is_some());
        let mut old: Grade = serde_json::from_value(saved).unwrap();
        old.settle();
        assert_eq!((old.s_curve, &old.more[0]), (Some(false), &Grade::default()));
        assert_eq!([20, 111, 230].map(|v| graded(&old, [v; 3])[0]), [0, 111, 255]);
    }

    #[test]
    fn tone_controls_keep_black_white_and_order() {
        for (shadows, highlights) in [(1.0, 1.0), (-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0)] {
            let g = Grade { shadows, highlights, ..Grade::default() };
            let ramp: Vec<u8> = (0..=255).map(|v| graded(&g, [v; 3])[0]).collect();
            assert!((ramp[0], ramp[255]) == (0, 255) && ramp.windows(2).all(|w| w[0] <= w[1]), "{shadows} {highlights}");
            assert_eq!((ramp[60] > 60, ramp[200] > 200), (shadows > 0.0, highlights > 0.0));
        }
        let clip = Grade { soft_clip: [0.2, 0.0, 0.2, 0.3], ..Grade::default() };
        let ends = [0, 255].map(|v| graded(&clip, [v; 3])[0]);
        assert!(ends[0] == 26 && (200..=230).contains(&ends[1]), "{ends:?}");
        let boost = |c| graded(&Grade { boost: 1.0, ..Grade::default() }, c);
        assert_eq!(boost([90, 90, 90]), [90, 90, 90]);
        let pale = boost([140, 120, 110]);
        assert!(pale[0] - pale[2] > 45, "{pale:?}");
        // Half a curve's strength bends the picture half as far.
        let mut g = Grade { curves: [vec![[0.0, 0.0], [0.5, 0.9], [1.0, 1.0]], vec![], vec![], vec![]], ..Grade::default() };
        let full = graded(&g, [128; 3])[0];
        g.curve_mix[0] = 0.5;
        assert!((graded(&g, [128; 3])[0] as i32 - (128 + full as i32) / 2).abs() <= 1);
    }

    #[test]
    fn qualifiers_and_windows_limit_a_node() {
        let dark = Grade { gain: [0.0, 0.0, 0.0, -1.0], ..Grade::default() }; // to black
        let red = Grade { qualifier: Some(Qualifier::around([0.8, 0.2, 0.2])), ..dark.clone() };
        assert_eq!(graded(&red, [204, 51, 51]), [0, 0, 0]);
        assert_eq!(graded(&red, [210, 50, 70]), [0, 0, 0], "a nearby red, hue just below 360");
        for other in [[51, 204, 51], [51, 51, 204], [128, 128, 128]] {
            assert_eq!(graded(&red, other), other);
        }
        let mut not_red = red.clone();
        not_red.qualifier.as_mut().unwrap().invert = true;
        assert_eq!((graded(&not_red, [204, 51, 51]), graded(&not_red, [51, 204, 51])), ([204, 51, 51], [0, 0, 0]));
        // A window over the middle of a 40×20 picture (more rows than threads or fewer, same result).
        let shape = Shape { center: [0.5, 0.5], size: [0.5, 0.5], ..Shape::default() };
        let win = Grade { window: Some(Window { shape, ellipse: false, track: Default::default() }), ..dark };
        let mut px = vec![200u8; 40 * 20 * 4];
        win.apply_rgba(&mut px, 40, 0);
        let at = |x: usize, y: usize| px[(y * 40 + x) * 4];
        assert_eq!((at(20, 10), at(16, 6), at(20, 2), at(3, 10), at(39, 19)), (0, 0, 200, 200, 200));
        // Tracked, it goes where the picture went: here a quarter of the width to the right after a second.
        let mut moved = win.clone();
        moved.window.as_mut().unwrap().track = [(0, IDENTITY), (crate::timeline::SEC, [1.0, 0.0, 0.25, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0])].into();
        let mut px = vec![200u8; 40 * 20 * 4];
        moved.apply_rgba(&mut px, 40, crate::timeline::SEC);
        let at = |x: usize, y: usize| px[(y * 40 + x) * 4];
        assert_eq!((at(30, 10), at(26, 6), at(16, 10), at(38, 10)), (0, 0, 200, 200));
        // Highlight shows the selection in colour and the rest grey, and is never saved.
        let show = Grade { highlight: true, ..red };
        assert_eq!(graded(&show, [204, 51, 51]), [204, 51, 51]);
        let g = graded(&show, [51, 204, 51]);
        assert!(g[0] == g[1] && g[1] == g[2]);
        assert!(!serde_json::to_string(&show).unwrap().contains("\"highlight\""));
    }

    #[test]
    fn qualifiers_grow_and_shrink_by_colours() {
        // Reds on both sides of 0 degrees, dragged over.
        let reds = [[0.7, 0.2, 0.25], [0.8, 0.25, 0.2], [0.75, 0.3, 0.3]];
        let mut q = Qualifier::over(&reds);
        assert!(reds.iter().all(|c| q.matte(*c) == 1.0) && q.width < 30.0, "{q:?}");
        let (orange, green, dark) = ([0.8, 0.5, 0.2], [0.2, 0.8, 0.2], [0.3, 0.1, 0.1]);
        assert!([orange, green, dark].iter().all(|c| q.matte(*c) < 0.5), "{q:?}");
        q.include(&[orange]);
        assert!(q.matte(orange) == 1.0 && reds.iter().all(|c| q.matte(*c) > 0.99) && q.matte(green) < 0.1, "{q:?}");
        // Taken out again it leaves the reds be.
        assert!(q.exclude(&[orange]));
        assert!(q.matte(orange) < 0.01 && q.matte(reds[0]) > 0.9, "{q:?}");
        // Softer until it reaches the orange, harder until it doesn't.
        q.soften(&[orange], true);
        assert!(q.matte(orange) > 0.2 && q.matte(orange) < 1.0, "{q:?}");
        q.soften(&[orange], false);
        assert!(q.matte(orange) < 0.01, "{q:?}");
        let mut all = Qualifier::over(&reds);
        assert!(!all.exclude(&[[0.0; 3], [1.0; 3], [1.0, 0.0, 0.7], [0.0, 1.0, 0.0]]) && all == Qualifier::over(&reds), "nothing would be left");
        // The key as white on black.
        let show = Grade { qualifier: Some(Qualifier::over(&reds)), highlight: true, highlight_matte: true, ..Grade::default() };
        let px = |c: [f32; 3]| graded(&show, c.map(|v| (v * 255.0) as u8));
        assert_eq!((px(reds[1]), px(green)), ([255; 3], [0; 3]));
    }

    #[test]
    fn picked_points_turn_grey_black_and_white() {
        let mut g = Grade::default();
        g.neutral_at([0.6, 0.5, 0.42]);
        let o = graded(&g, [153, 128, 107]);
        assert!(o.iter().max().unwrap() - o.iter().min().unwrap() <= 2, "{o:?}");
        // Black, then white: neither spoils the other, nor the grey.
        g.end_at([0.12, 0.1, 0.08], false);
        g.end_at([0.8, 0.7, 0.55], true);
        let (black, white) = (graded(&g, [31, 26, 20]), graded(&g, [204, 179, 140]));
        assert!(black.iter().all(|v| *v <= 3) && white.iter().all(|v| *v >= 252), "{black:?} {white:?}");
        // Hopeless picks stay within the wheels' reach.
        g.end_at([1.0; 3], false);
        g.end_at([0.0; 3], true);
        g.neutral_at([0.0, 0.0, 1.0]);
        assert!(g.lift.iter().chain(&g.gain).all(|v| v.is_finite() && v.abs() <= 1.6) && g.temperature == 1.0);
    }

    /// Half greys, half colours, the same every time.
    fn some_colours() -> Vec<[f32; 3]> {
        let mut seed = 7u32;
        let mut rnd = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as f32 / (1 << 24) as f32
        };
        (0..4000).map(|i| if i % 2 == 0 { [0.1 + 0.7 * i as f32 / 4000.0; 3] } else { [0.1 + 0.7 * rnd(), 0.1 + 0.7 * rnd(), 0.1 + 0.7 * rnd()] }).collect()
    }

    /// What a node makes of these colours, through the 8-bit path everything uses.
    fn through(g: &Grade, px: &[[f32; 3]]) -> Vec<[f32; 3]> {
        px.iter().map(|c| graded(g, c.map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8)).map(|v| v as f32 / 255.0)).collect()
    }

    #[test]
    fn auto_color_takes_out_a_cast_and_fills_the_range() {
        let cast: Vec<[f32; 3]> = some_colours().iter().map(|c| [(c[0] * 0.8 + 0.1) * 1.1, c[1] * 0.8 + 0.1, (c[2] * 0.8 + 0.1) * 0.88]).collect();
        let mut g = Grade { saturation: 1.3, label: "Mine".into(), ..Grade::default() };
        assert!(g.auto(&cast));
        assert_eq!((g.saturation, g.label.as_str()), (1.3, "Mine"));
        assert!(g.temperature < -0.2, "{}", g.temperature);
        let greys: Vec<_> = cast.iter().step_by(2).copied().collect();
        for c in through(&g, &greys) {
            let (hi, lo) = (c.iter().copied().fold(0.0, f32::max), c.iter().copied().fold(1.0, f32::min));
            assert!(hi - lo < 0.04, "{c:?}");
        }
        let [lo, hi] = quantiles(through(&g, &cast).into_iter().map(luma).collect(), [0.01, 0.99]);
        assert!(lo < 0.07 && hi > 0.9, "{lo} {hi}");
        let once = g.clone();
        assert!(g.auto(&cast) && g == once, "from the node's input: twice is once");
        assert!(!g.auto(&[[0.5; 3]; 500]) && !g.auto(&cast[..50]) && g == once);
    }

    #[test]
    fn shots_are_matched_within_the_wheels_reach() {
        let px = some_colours();
        let look = Grade { lift: [0.02, 0.0, -0.04, 0.04], gamma: [0.0, 0.0, 0.0, 0.2], gain: [0.05, 0.0, -0.1, -0.1], saturation: 0.7, ..Grade::default() };
        let off = |a: &[[f32; 3]], b: &[[f32; 3]]| {
            let q = |v: &[[f32; 3]], c: usize| quantiles(v.iter().map(|p| p[c]).collect(), [0.02, 0.1, 0.3, 0.5, 0.7, 0.9, 0.98]);
            (0..3).flat_map(|c| { let (a, b) = (q(a, c), q(b, c)); (0..7).map(move |i| (a[i] - b[i]).abs()) }).fold(0.0, f32::max)
        };
        let want = through(&look, &px);
        let g = Grade::matched(&px, &want).unwrap();
        let made = through(&g, &px);
        assert!(off(&px, &want) > 0.1 && off(&made, &want) < 0.03 && (variety(&made) - variety(&want)).abs() < 0.02, "{} {}: {g:?}", off(&made, &want), variety(&made) - variety(&want));
        assert!(off(&through(&Grade::matched(&px, &px).unwrap(), &px), &px) < 0.02, "like itself: nothing to do");
        // Whatever the pictures, the wheels can show and change it.
        let grey = |a: f32, b: f32| (0..500).map(|i| [a + (b - a) * i as f32 / 500.0; 3]).collect::<Vec<_>>();
        let red = vec![[1.0, 0.0, 0.0]; 500];
        for (a, b) in [(&px, &grey(0.0, 1.0)), (&grey(0.0, 0.1), &grey(0.7, 1.0)), (&red, &px), (&px, &red), (&grey(1.0, 1.0), &grey(0.0, 0.0))] {
            let g = Grade::matched(a, b).unwrap();
            for (w, rim, lim) in [(g.lift, 0.25, 0.5), (g.gamma, 0.5, 1.0), (g.gain, 0.5, 1.0)] {
                let [x, y] = puck([w[0], w[1], w[2]]);
                assert!(w.iter().all(|v| v.is_finite()) && x.hypot(y) <= rim + 1e-3 && w[3].abs() <= lim, "{w:?}");
            }
            assert!((0.0..=2.0).contains(&g.saturation));
        }
        assert_eq!(Grade::matched(&px, &grey(0.0, 1.0)).unwrap().saturation, 0.0, "a black and white example");
        // Bars don't count; what's black in the picture does.
        let bars: Vec<u8> = (0..60 * 40).flat_map(|i| { let (x, y) = (i % 60, i / 60); if (10..30).contains(&y) && x >= 20 { [200, 100, 50, 255] } else { [0, 0, 0, 255] } }).collect();
        let seen = colours(&bars, 60);
        assert!(seen.len() == 800 && seen.iter().all(|c| c[0] > 0.7) && colours(&[0; 400], 10).len() < 5);
        // Nor what's cut out, wherever it is.
        let cut: Vec<u8> = (0..60 * 40).flat_map(|i| if i % 3 == 0 { [200, 100, 50, 255] } else { [90, 90, 90, 0] }).collect();
        let seen = colours(&cut, 60);
        assert!(seen.len() == 800 && seen.iter().all(|c| c[0] > 0.7));
        // What a node receives: the ones before it, or before its group.
        let mut chain = Grade { more: vec![Grade::default(), Grade { join: Join::Parallel, ..Grade::default() }, Grade::default()], ..Grade::default() };
        chain.saturation = 0.5;
        assert_eq!([0, 1, 2, 3].map(|i| chain.before(i).map(|g| g.more.len())), [None, Some(0), Some(0), Some(2)]);
    }

    #[test]
    fn the_mixer_mixes_channels() {
        let mix = |m: Mixer, rgb| graded(&Grade { mixer: Some(m), ..Grade::default() }, rgb);
        let near = |a: [u8; 3], b: [u8; 3]| (0..3).all(|i| a[i].abs_diff(b[i]) <= 1);
        assert_eq!(mix(Mixer::default(), [10, 120, 240]), [10, 120, 240]);
        // Red made of half the green too: as bright a grey as before, or brighter without that.
        let rows = [[1.0, 0.5, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        assert!(near(mix(Mixer { rows, ..Default::default() }, [100, 100, 100]), [100; 3]));
        assert!(near(mix(Mixer { rows, preserve: false, ..Default::default() }, [100, 100, 40]), [150, 100, 40]));
        let mono = Mixer { mono: true, grey: [1.0, 0.0, 0.0], ..Default::default() };
        assert!(near(mix(mono.clone(), [90, 200, 10]), [90; 3]));
        assert!(near(mix(Mixer { grey: [0.0; 3], ..mono }, [90, 200, 10]), [0; 3]));
    }

    #[test]
    fn parallel_nodes_add_up_and_layers_cover() {
        let node = |gain: f32, join: Join| Grade { gain: [0.0, 0.0, 0.0, gain], join, ..Grade::default() };
        let after = Grade { offset: [0.0, 0.0, 0.0, 0.1], ..Grade::default() };
        let grey = |g: &Grade| graded(g, [100; 3])[0];
        // +50 and +20 on the same 100, then a serial node after them both.
        let mut g = Grade { more: vec![node(0.2, Join::Parallel), after.clone()], ..node(0.5, Join::Serial) };
        assert!(grey(&g).abs_diff(170 + 26) <= 1, "{}", grey(&g));
        // Added up before it's cut off: past white and back.
        let up = Grade { more: vec![node(1.0, Join::Parallel), node(-0.9, Join::Parallel)], ..node(1.0, Join::Serial) };
        assert!(grey(&up).abs_diff(210) <= 1, "{}", grey(&up));
        // A layer hides what's before it, as far as its key lets it.
        let set = |g: &mut Grade, join| g.more[0].join = join;
        set(&mut g, Join::Layer(Blend::Normal));
        assert!(grey(&g).abs_diff(120 + 26) <= 1);
        g.more[0].key_gain = 0.5;
        assert!(grey(&g).abs_diff(135 + 26) <= 1);
        g.more[0].key_gain = 1.0;
        set(&mut g, Join::Layer(Blend::Multiply));
        assert!(grey(&g).abs_diff((150.0 * 120.0 / 255.0) as u8 + 26) <= 1);
        g.more[0].off = true;
        assert!(grey(&g).abs_diff(150 + 26) <= 1, "switched off it isn't there");
        g.more[0].off = false;
        // An untouched layer still covers; untouched parallel nodes do nothing.
        assert_eq!(grey(&Grade { more: vec![node(0.0, Join::Layer(Blend::Normal))], ..node(0.5, Join::Serial) }), 100);
        assert_eq!(grey(&Grade { more: vec![node(0.0, Join::Parallel)], ..node(0.5, Join::Serial) }), 150);
        // Highlighting one shows the group's input, not what came before it in the list.
        let mut h = g.clone();
        h.more[0].highlight = true;
        assert_eq!(grey(&h), 100);

        // Groups, and what becomes of them when nodes go.
        assert_eq!((g.group(0), g.group(1), g.group(2)), (0..2, 0..2, 2..3));
        let mut gone = g.clone();
        gone.remove_node(0);
        assert_eq!((gone.join, gone.gain[3], gone.more.len()), (Join::Serial, 0.2, 1));
        let mut out = g.clone();
        out.move_node(1, 2);
        assert_eq!((out.more[1].join, out.more[1].gain[3], out.group(0)), (Join::Serial, 0.2, 0..1));
        g.swap_nodes(0, 1);
        assert_eq!((g.gain[3], g.join, g.more[0].join), (0.2, Join::Serial, Join::Layer(Blend::Multiply)));
    }

    #[test]
    fn keys_fade_a_node_and_mattes_are_cleaned_and_blurred() {
        let dark = Grade { gain: [0.0, 0.0, 0.0, -1.0], ..Grade::default() };
        for (key_gain, key_invert, want) in [(1.0, false, 0), (0.5, false, 100), (0.0, false, 200), (1.0, true, 200)] {
            assert!(graded(&Grade { key_gain, key_invert, ..dark.clone() }, [200; 3])[0].abs_diff(want) <= 1, "{key_gain} {key_invert}");
        }
        // Half red, half blue, with one reddish speck in the blue.
        let (w, h) = (120, 60);
        let speck = |x: usize, y: usize| (x, y) == (100, 30);
        let picture: Vec<u8> = (0..w * h).flat_map(|i| if i % w < 60 { [204, 51, 51, 255] } else if speck(i % w, i / w) { [230, 170, 170, 255] } else { [51, 51, 204, 255] }).collect();
        let run = |edit: &dyn Fn(&mut Qualifier)| {
            let mut q = Qualifier { sat: [0.5, 1.0], soft: 0.5, ..Qualifier::around([0.8, 0.2, 0.2]) };
            edit(&mut q);
            let mut px = picture.clone();
            Grade { qualifier: Some(q), ..dark.clone() }.apply_rgba(&mut px, w, 0);
            px
        };
        let at = |px: &[u8], x: usize, y: usize| px[(y * w + x) * 4];
        let plain = run(&|_| {});
        assert!(at(&plain, 100, 30) < 200 && at(&plain, 10, 10) == 0);
        let clean = run(&|q| q.clean = [0.9, 0.0]);
        assert_eq!((at(&clean, 100, 30), at(&clean, 10, 10)), (230, 0), "the speck is dropped, the rest stays");
        // Blur softens the edge; the ratio puts the soft part inside or outside it.
        let soft = |ratio: f32| run(&|q| (q.blur, q.clean, q.ratio) = (180.0, [0.9, 0.0], ratio));
        let [inside, on, outside] = [-1.0, 0.0, 1.0].map(soft);
        assert!((60..150).contains(&at(&on, 59, 10)) && at(&on, 2, 10) < 15, "{} {}", at(&on, 59, 10), at(&on, 2, 10));
        assert!(at(&inside, 59, 10) > 180 && at(&outside, 59, 10) < 20, "{} {}", at(&inside, 59, 10), at(&outside, 59, 10));
        // However many threads share the work.
        crate::comp::set_threads(3);
        assert!(soft(0.0) == on);
        crate::comp::set_threads(0);
    }

    #[test]
    fn hue_curves_change_only_what_they_point_at() {
        let with = |kind: usize, pts: Vec<[f32; 2]>| {
            let mut g = Grade::default();
            g.hue_curves[kind] = pts;
            g
        };
        let around = |x: f32, y: f32| vec![[x - 0.1, 0.5], [x, y], [x + 0.1, 0.5]];
        let (red, green, blue, grey) = ([200u8, 60, 60], [60u8, 200, 60], [60u8, 60, 200], [120u8, 120, 120]);
        let luma = |c: [u8; 3]| 0.2126 * c[0] as f32 + 0.7152 * c[1] as f32 + 0.0722 * c[2] as f32;
        let spread = |c: [u8; 3]| c.iter().max().unwrap() - c.iter().min().unwrap();
        let near = |a: [u8; 3], b: [u8; 3]| a.iter().zip(b).all(|(a, b)| a.abs_diff(b) <= 1);
        // Neutral points do nothing.
        for k in 0..5 {
            let flat = with(k, vec![[0.2, 0.5], [0.7, 0.5]]);
            assert!([red, green, blue, grey].iter().all(|c| near(graded(&flat, *c), *c)), "{}", HUE_CURVES[k]);
        }
        // Greens turned towards yellow or cyan, at the same brightness; other hues and greys stay.
        let turned = graded(&with(0, around(1.0 / 3.0, 0.7)), green);
        assert!(turned[2] > 80 && turned[1] > turned[2] && (luma(turned) - luma(green)).abs() < 2.0, "{turned:?}");
        // Saturation of the greens to nothing.
        let dull = with(1, around(1.0 / 3.0, 0.0));
        assert!(spread(graded(&dull, green)) <= 1 && (luma(graded(&dull, green)) - luma(green)).abs() < 1.5);
        let darker = with(2, around(1.0 / 3.0, 0.2));
        assert!(luma(graded(&darker, green)) < luma(green) * 0.8);
        for g in [&dull, &darker] {
            assert!([red, blue, grey].iter().all(|c| near(graded(g, *c), *c)));
        }
        // Red sits at both ends: a curve with its points near 0 and 1 joins up there.
        let reds = with(1, vec![[0.05, 0.0], [0.15, 0.5], [0.85, 0.5], [0.95, 0.0]]);
        assert!(spread(graded(&reds, red)) <= 1 && near(graded(&reds, green), green), "{:?}", graded(&reds, red));
        // Points for a sampled range: red at both ends of the scale, greys have no hue.
        let range = hue_range(1, &[[0.8, 0.1, 0.2], [0.8, 0.2, 0.1], [0.5, 0.5, 0.5]]).unwrap();
        assert!(range[0] < 1.0 && range[1] > 1.0 && range[1] - range[0] < 0.1 && hue_range(0, &[[0.5; 3]]).is_none(), "{range:?}");
        let mut pts = vec![[0.3, 0.8], [0.6, 0.2]];
        let was = pts.clone();
        add_hue_points(1, &mut pts, range);
        assert!(pts.len() == 5 && pts.windows(2).all(|p| p[1][0] - p[0][0] > 0.01) && pts[0][0] < 0.1 && pts[4][0] > 0.9, "{pts:?}");
        assert!(pts.iter().all(|p| (p[1] - hue_curve(1, &was, p[0])).abs() < 1e-4), "they lie on the curve as it was");
        let mut pts = vec![];
        add_hue_points(4, &mut pts, [0.0, 0.0]);
        assert_eq!(pts.iter().map(|p| p[1]).collect::<Vec<_>>(), [0.5; 3]);
        assert!(pts[0][0] == 0.0 && pts[2][0] < 0.1);
        // By brightness, and by saturation.
        let shadows = with(3, vec![[0.0, 0.0], [0.2, 0.0], [0.4, 0.5], [1.0, 0.5]]);
        assert!(spread(graded(&shadows, [40, 20, 20])) <= 1 && near(graded(&shadows, green), green));
        let strong = with(4, vec![[0.0, 0.5], [0.3, 0.5], [0.5, 0.25], [1.0, 0.25]]);
        assert!(spread(graded(&strong, red)) < 80 && near(graded(&strong, [130, 120, 120]), [130, 120, 120]));
        // Kept with the project; old ones load without.
        assert_eq!(serde_json::from_str::<Grade>(&serde_json::to_string(&dull).unwrap()).unwrap(), dull);
        assert!(!serde_json::to_string(&Grade::default()).unwrap().contains("hue_curves"));
    }

    #[test]
    fn nodes_apply_in_order_and_can_be_switched_off() {
        let gain = Grade { gain: [0.0, 0.0, 0.0, 1.0], ..Grade::default() }; // x2
        let lift = Grade { lift: [0.0, 0.0, 0.0, 0.2], ..Grade::default() };
        let mut g = Grade { more: vec![lift.clone()], ..gain.clone() };
        let a = graded(&g, [50, 50, 50])[0];
        g.swap_nodes(0, 1);
        let b = graded(&g, [50, 50, 50])[0];
        assert!(a != b, "order matters: gain then lift {a}, lift then gain {b}");
        assert_eq!((g.lift[3], g.more[0].gain[3]), (0.2, 1.0), "swapped");
        g.more[0].off = true;
        assert_eq!(graded(&g, [50, 50, 50]), graded(&lift, [50, 50, 50]), "an off node is skipped");
        g.remove_node(0); // node 2 (the off gain) becomes node 1
        assert_eq!((g.gain[3], g.off, g.more.len()), (1.0, true, 0));
        g.remove_node(0); // the last node is reset, not removed
        assert_eq!(g, Grade::default());
        // Old projects (one grade, no node fields) still load.
        let old: Grade = serde_json::from_str(r#"{"lift":[0,0,0,0],"gamma":[0,0,0,0],"gain":[0,0,0,0.5],"offset":[0,0,0,0],"contrast":1,"pivot":0.435,"saturation":1,"hue":0,"temperature":0,"tint":0,"curves":[[],[],[],[]]}"#).unwrap();
        assert_eq!((old.gain[3], old.more.len()), (0.5, 0));
    }

    #[test]
    fn curves_pass_through_points_without_overshoot() {
        let pts = [[0.0, 0.0], [0.25, 0.4], [0.5, 0.5], [1.0, 1.0]];
        for p in pts {
            assert!((curve(&pts, p[0]) - p[1]).abs() < 1e-6);
        }
        let mut last = 0.0;
        for i in 0..=100 {
            let v = curve(&pts, i as f32 / 100.0);
            assert!(v >= last - 1e-6 && v <= 1.0, "monotone and bounded");
            last = v;
        }
        let g = Grade { curves: [pts.to_vec(), vec![], vec![], vec![]], ..Grade::default() };
        assert_eq!(graded(&g, [64, 64, 64]), [102, 102, 102]);
    }
}
