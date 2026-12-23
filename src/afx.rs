//! Sound effects on a clip: the `Group::Audio` rows of `fx::SPECS`, run on 48 kHz stereo floats.

use std::f32::consts::{PI, TAU};

use serde::{Deserialize, Serialize};

use crate::fx::Fx;
use crate::mf::RATE;

const SR: f32 = RATE as f32;

/// A second-order filter (the usual audio EQ cookbook formulas), one memory per channel. In f64: low
/// frequencies need the precision.
#[derive(Clone, Default)]
pub struct Biquad {
    k: [f64; 5],
    z: [[f64; 2]; 2],
}

impl Biquad {
    fn new(b: [f64; 3], a: [f64; 3]) -> Self {
        Self { k: [b[0] / a[0], b[1] / a[0], b[2] / a[0], a[1] / a[0], a[2] / a[0]], z: Default::default() }
    }

    fn parts(f: f32, q: f32) -> (f64, f64) {
        let w = (TAU * f.clamp(10.0, SR * 0.45) / SR) as f64;
        (w.cos(), w.sin() / (2.0 * q as f64))
    }

    fn low_pass(f: f32, q: f32) -> Self {
        let (c, a) = Self::parts(f, q);
        Self::new([(1.0 - c) / 2.0, 1.0 - c, (1.0 - c) / 2.0], [1.0 + a, -2.0 * c, 1.0 - a])
    }

    fn high_pass(f: f32, q: f32) -> Self {
        let (c, a) = Self::parts(f, q);
        Self::new([(1.0 + c) / 2.0, -(1.0 + c), (1.0 + c) / 2.0], [1.0 + a, -2.0 * c, 1.0 - a])
    }

    fn notch(f: f32, q: f32) -> Self {
        let (c, a) = Self::parts(f, q);
        Self::new([1.0, -2.0 * c, 1.0], [1.0 + a, -2.0 * c, 1.0 - a])
    }

    fn peak(f: f32, q: f32, db: f32) -> Self {
        let ((c, a), g) = (Self::parts(f, q), 10f64.powf(db as f64 / 40.0));
        Self::new([1.0 + a * g, -2.0 * c, 1.0 - a * g], [1.0 + a / g, -2.0 * c, 1.0 - a / g])
    }

    /// Everything below (or above) `f` louder or softer.
    fn shelf(f: f32, db: f32, high: bool) -> Self {
        let ((c, a), g) = (Self::parts(f, 0.707), 10f64.powf(db as f64 / 40.0));
        let (c, s) = (if high { -c } else { c }, 2.0 * g.sqrt() * a);
        let sign = if high { -1.0 } else { 1.0 };
        Self::new(
            [g * ((g + 1.0) - (g - 1.0) * c + s), sign * 2.0 * g * ((g - 1.0) - (g + 1.0) * c), g * ((g + 1.0) - (g - 1.0) * c - s)],
            [(g + 1.0) + (g - 1.0) * c + s, sign * -2.0 * ((g - 1.0) + (g + 1.0) * c), (g + 1.0) + (g - 1.0) * c - s],
        )
    }

    fn run(&mut self, ch: usize, x: f32) -> f32 {
        let (k, z) = (self.k, &mut self.z[ch]);
        let x = x as f64;
        let y = k[0] * x + z[0];
        z[0] = k[1] * x - k[3] * y + z[1];
        z[1] = k[2] * x - k[4] * y;
        y as f32
    }

    /// How much louder (dB) it makes a tone of `f` Hz.
    fn gain_at(&self, f: f32) -> f32 {
        let (w, k) = ((TAU * f / SR) as f64, self.k);
        let size = |a: f64, b: f64, c: f64| (a + b * w.cos() + c * (2.0 * w).cos()).powi(2) + (b * w.sin() + c * (2.0 * w).sin()).powi(2);
        (10.0 * (size(k[0], k[1], k[2]).max(1e-30) / size(1.0, k[3], k[4]).max(1e-30)).log10()) as f32
    }
}

/// What a band of the clip equalizer does around its frequency.
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
pub enum Shape {
    HighPass,
    LowShelf,
    Bell,
    Notch,
    HighShelf,
    LowPass,
}

impl Shape {
    pub const ALL: [(Shape, &str); 6] = [(Shape::HighPass, "High Pass"), (Shape::LowShelf, "Low Shelf"), (Shape::Bell, "Bell"), (Shape::Notch, "Notch"), (Shape::HighShelf, "High Shelf"), (Shape::LowPass, "Low Pass")];

    pub fn has_gain(self) -> bool {
        matches!(self, Shape::LowShelf | Shape::Bell | Shape::HighShelf)
    }

    pub fn has_q(self) -> bool {
        matches!(self, Shape::Bell | Shape::Notch)
    }
}

#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
pub struct Band {
    pub on: bool,
    pub shape: Shape,
    /// Hz.
    pub freq: f32,
    /// dB.
    pub gain: f32,
    /// How narrow it is.
    pub q: f32,
}

/// A clip's equalizer. The first and last band can also be passes.
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
pub struct Eq {
    pub on: bool,
    pub bands: [Band; 6],
}

impl Default for Eq {
    fn default() -> Self {
        let band = |on, shape, freq| Band { on, shape, freq, gain: 0.0, q: 1.0 };
        Self {
            on: true,
            bands: [
                band(false, Shape::HighPass, 80.0),
                band(true, Shape::LowShelf, 120.0),
                band(true, Shape::Bell, 400.0),
                band(true, Shape::Bell, 2000.0),
                band(true, Shape::HighShelf, 6000.0),
                band(false, Shape::LowPass, 14_000.0),
            ],
        }
    }
}

impl Eq {
    /// One per band; those that are off or flat let everything through.
    fn filters(&self) -> [Biquad; 6] {
        self.bands.map(|b| match b.shape {
            _ if !self.on || !b.on || b.shape.has_gain() && b.gain == 0.0 => Biquad::new([1.0, 0.0, 0.0], [1.0, 0.0, 0.0]),
            Shape::HighPass => Biquad::high_pass(b.freq, 0.707),
            Shape::LowPass => Biquad::low_pass(b.freq, 0.707),
            Shape::LowShelf => Biquad::shelf(b.freq, b.gain, false),
            Shape::HighShelf => Biquad::shelf(b.freq, b.gain, true),
            Shape::Bell => Biquad::peak(b.freq, b.q, b.gain),
            Shape::Notch => Biquad::notch(b.freq, b.q * 4.0),
        })
    }

    /// The gain (dB) at each of `at` (Hz).
    pub fn curve(&self, at: impl Iterator<Item = f32>) -> Vec<f32> {
        let f = self.filters();
        at.map(|hz| f.iter().map(|b| b.gain_at(hz)).sum()).collect()
    }
}

/// A clip's equalizer as it runs. New settings keep the filters' memory, so turning a knob doesn't click.
#[derive(Default)]
pub struct Equalizer {
    set: Option<Eq>,
    filters: Vec<Biquad>,
    /// Both sides' gains so far: a fader moved while it plays goes on from them (`audio::level`).
    pub gains: Option<[f32; 2]>,
}

impl Equalizer {
    pub fn set(&mut self, eq: Option<Eq>) {
        if eq != self.set {
            let new = eq.map_or_else(Vec::new, |e| e.filters().to_vec());
            self.filters = (new.into_iter().enumerate()).map(|(i, n)| Biquad { z: self.filters.get(i).map_or_else(Default::default, |f| f.z), ..n }).collect();
            self.set = eq;
        }
    }

    pub fn run(&mut self, ch: usize, x: f32) -> f32 {
        self.filters.iter_mut().fold(x, |x, f| f.run(ch, x))
    }
}

/// One effect with its memory.
struct Unit {
    fx: Fx,
    filters: Vec<Biquad>,
    /// Past samples per channel (a ring), and where the next one goes.
    line: [Vec<f32>; 2],
    at: usize,
    /// Reverb: the loops' rings and their damping memory.
    loops: Vec<(Vec<f32>, usize, f32)>,
    env: f32,
    phase: f32,
    held: [f32; 2],
    count: f32,
}

fn db(v: f32) -> f32 {
    10f32.powf(v / 20.0)
}

/// How far an envelope moves per sample for a time in ms.
fn speed(ms: f32) -> f32 {
    1.0 - (-1.0 / (ms.max(0.05) / 1000.0 * SR)).exp()
}

impl Unit {
    fn new(fx: &Fx) -> Self {
        let p = |i: usize| fx.p(i);
        let filters = match fx.name.as_str() {
            "Equalizer" => vec![Biquad::shelf(150.0, p(0), false), Biquad::peak(p(2), 0.9, p(1)), Biquad::shelf(5000.0, p(3), true)],
            "High Pass" => vec![Biquad::high_pass(p(0), 0.541), Biquad::high_pass(p(0), 1.307)],
            "Low Pass" => vec![Biquad::low_pass(p(0), 0.541), Biquad::low_pass(p(0), 1.307)],
            "Telephone" => vec![Biquad::high_pass(400.0, 0.9), Biquad::high_pass(400.0, 0.7), Biquad::low_pass(3000.0, 0.9), Biquad::low_pass(3000.0, 0.7)],
            "De-Esser" => vec![Biquad::high_pass(p(0), 0.707)],
            "Hum Remover" => (1..=6).map(|k| Biquad::notch(p(0) * k as f32, 20.0)).collect(),
            _ => Vec::new(),
        };
        let long = match fx.name.as_str() {
            "Echo" => SR as usize * 2 + 8,
            "Chorus" | "Flanger" | "Vibrato" | "Pitch" => SR as usize / 5,
            _ => 0,
        };
        // Loop lengths that share no factors, a little longer on the right for width.
        let loops = if fx.name == "Reverb" {
            [1557, 1617, 1491, 1422, 1277, 1356].iter().flat_map(|&n| [n, n + 23]).map(|n| (vec![0.0; n], 0, 0.0)).collect()
        } else {
            Vec::new()
        };
        Self { fx: fx.clone(), filters, line: [vec![0.0; long], vec![0.0; long]], at: 0, loops, env: 0.0, phase: 0.0, held: [0.0; 2], count: 0.0 }
    }

    /// The sample `d` samples ago (between samples too).
    fn past(&self, ch: usize, d: f32) -> f32 {
        let l = &self.line[ch];
        let d = d.clamp(1.0, l.len() as f32 - 2.0);
        let (i, f) = (d as usize, d.fract());
        let g = |i: usize| l[(self.at + l.len() - i) % l.len()];
        g(i) * (1.0 - f) + g(i + 1) * f
    }

    fn push(&mut self, s: [f32; 2]) {
        for ch in 0..2 {
            self.line[ch][self.at] = s[ch];
        }
        self.at = (self.at + 1) % self.line[0].len();
    }

    /// Advance the slow wave and return its position in 0..1.
    fn turn(&mut self, hz: f32) -> f32 {
        self.phase = (self.phase + hz / SR).fract();
        self.phase
    }

    /// Follow the loudness: quick up, slow down.
    fn follow(&mut self, level: f32, up: f32, down: f32) -> f32 {
        self.env += (level - self.env) * if level > self.env { up } else { down };
        self.env
    }

    fn filter(&mut self, s: [f32; 2]) -> [f32; 2] {
        let mut s = s;
        for f in &mut self.filters {
            s = [f.run(0, s[0]), f.run(1, s[1])];
        }
        s
    }

    fn run(&mut self, pcm: &mut [[f32; 2]]) {
        let v: [f32; 5] = std::array::from_fn(|i| self.fx.p(i));
        let loud = |s: [f32; 2]| s[0].abs().max(s[1].abs());
        let mixed = |dry: [f32; 2], wet: [f32; 2], k: f32| [dry[0] + (wet[0] - dry[0]) * k, dry[1] + (wet[1] - dry[1]) * k];
        let name = self.fx.name.clone();
        for out in pcm {
            let s = *out;
            *out = match name.as_str() {
                "Equalizer" | "High Pass" | "Low Pass" | "Hum Remover" => self.filter(s),
                "Telephone" => {
                    let f = self.filter(s).map(|x| (x * 2.5).tanh() * 0.7);
                    mixed(s, f, v[0])
                }
                "Compressor" => {
                    let e = self.follow(loud(s), speed(v[2]), speed(v[3])).max(1e-6);
                    let over = 20.0 * e.log10() - v[0];
                    let g = db(v[4] - over.max(0.0) * (1.0 - 1.0 / v[1]));
                    s.map(|x| x * g)
                }
                "Limiter" => {
                    let (s, top) = (s.map(|x| x * db(v[1])), db(v[0]));
                    let e = self.follow(loud(s), 1.0, speed(80.0));
                    let g = if e > top { top / e } else { 1.0 };
                    s.map(|x| (x * g).clamp(-top, top))
                }
                "Noise Gate" => {
                    self.follow(loud(s), speed(1.0), speed(30.0));
                    let open = if self.env > db(v[0]) { 1.0 } else { 0.0 };
                    self.count += (open - self.count) * if open > self.count { speed(2.0) } else { speed(v[1]) };
                    s.map(|x| x * self.count)
                }
                "De-Esser" => {
                    let hiss = self.filter(s);
                    let e = self.follow(loud(hiss), speed(1.0), speed(60.0));
                    let cut = if e > db(v[1]) { 1.0 - db(v[1]) / e } else { 0.0 };
                    [s[0] - hiss[0] * cut, s[1] - hiss[1] * cut]
                }
                "Reverb" => {
                    let input = (s[0] + s[1]) * 0.06;
                    let (keep, damp) = (0.7 + 0.28 * v[0], v[1] * 0.6);
                    let mut wet = [0.0; 2];
                    for (i, (ring, at, low)) in self.loops.iter_mut().enumerate() {
                        let y = ring[*at];
                        *low = y * (1.0 - damp) + *low * damp;
                        ring[*at] = input + *low * keep;
                        *at = (*at + 1) % ring.len();
                        // Alternate signs keep the loops from adding up to a hollow tone.
                        wet[i % 2] += if i / 2 % 2 == 0 { y } else { -y };
                    }
                    [s[0] * (1.0 - v[2] * 0.6) + wet[0] * v[2] * 2.0, s[1] * (1.0 - v[2] * 0.6) + wet[1] * v[2] * 2.0]
                }
                "Echo" => {
                    let d = v[0] / 1000.0 * SR;
                    let e = [self.past(0, d), self.past(1, d)];
                    self.push([s[0] + e[0] * v[1], s[1] + e[1] * v[1]]);
                    [s[0] + e[0] * v[2], s[1] + e[1] * v[2]]
                }
                "Stereo Width" => {
                    let (m, d) = ((s[0] + s[1]) / 2.0, (s[0] - s[1]) / 2.0 * v[0]);
                    [m + d, m - d]
                }
                "Auto Pan" => {
                    let k = (self.turn(v[0]) * TAU).sin() * v[1];
                    [s[0] * (1.0 - k.max(0.0)), s[1] * (1.0 + k.min(0.0))]
                }
                "Mono" => [(s[0] + s[1]) / 2.0; 2],
                "Center Cut" => {
                    let m = (s[0] + s[1]) / 2.0 * v[0];
                    [s[0] - m, s[1] - m]
                }
                "Chorus" => {
                    self.push(s);
                    let ph = self.turn(v[0]);
                    let d = |o: f32| (0.018 + 0.008 * v[1] * ((ph + o) * TAU).sin()) * SR;
                    let wet = [(self.past(0, d(0.0)) + self.past(0, d(0.33))) * 0.7, (self.past(1, d(0.25)) + self.past(1, d(0.58))) * 0.7];
                    mixed(s, wet, v[2])
                }
                "Flanger" => {
                    let ph = self.turn(v[0]);
                    let d = (0.0008 + 0.005 * v[1] * (0.5 + 0.5 * (ph * TAU).sin())) * SR;
                    let e = [self.past(0, d), self.past(1, d)];
                    self.push([s[0] + e[0] * v[2], s[1] + e[1] * v[2]]);
                    [(s[0] + e[0]) * 0.7, (s[1] + e[1]) * 0.7]
                }
                "Phaser" => {
                    // Four all-pass steps swept together (their memory lives in the filters' slots).
                    let f = 300.0 * (1.0 + 12.0 * v[1] * (0.5 + 0.5 * (self.turn(v[0]) * TAU).sin()));
                    let t = (PI * f / SR).tan();
                    let k = (t - 1.0) / (t + 1.0);
                    self.filters.resize_with(4, Biquad::default);
                    let mut wet = s;
                    for b in &mut self.filters {
                        for ch in 0..2 {
                            let y = k * wet[ch] + b.z[ch][0] as f32;
                            b.z[ch][0] = (wet[ch] - k * y) as f64;
                            wet[ch] = y;
                        }
                    }
                    mixed(s, [(s[0] + wet[0]) * 0.8, (s[1] + wet[1]) * 0.8], v[2] * 2.0f32.min(1.0 / v[2].max(0.5)))
                }
                "Tremolo" => {
                    let k = 1.0 - v[1] * (0.5 + 0.5 * (self.turn(v[0]) * TAU).sin());
                    s.map(|x| x * k)
                }
                "Vibrato" => {
                    self.push(s);
                    let d = (0.004 + 0.0035 * v[1] * (self.turn(v[0]) * TAU).sin()) * SR;
                    [self.past(0, d), self.past(1, d)]
                }
                "Pitch" => {
                    // Two read points drifting through the last 60 ms, cross-faded as they wrap round.
                    self.push(s);
                    let (ratio, len) = ((v[0] / 12.0).exp2(), 0.06 * SR);
                    self.phase = (self.phase + (1.0 - ratio) / len).rem_euclid(1.0);
                    let (a, b) = (self.phase, (self.phase + 0.5).fract());
                    let (ga, gb) = ((a * PI).sin().powi(2), (b * PI).sin().powi(2));
                    std::array::from_fn(|ch| self.past(ch, a * len + 1.0) * ga + self.past(ch, b * len + 1.0) * gb)
                }
                "Distortion" => mixed(s, s.map(|x| (x * v[0]).tanh() * 0.7), v[1]),
                "Bit Crusher" => {
                    self.count += 1.0;
                    if self.count >= v[1] {
                        self.count = 0.0;
                        let n = (v[0] - 1.0).exp2();
                        self.held = s.map(|x| (x * n).round() / n);
                    }
                    self.held
                }
                "Robot" => {
                    let k = (self.turn(v[0]) * TAU).sin();
                    mixed(s, s.map(|x| x * k * 1.4), v[1])
                }
                _ => s,
            };
        }
    }
}

/// A clip's sound effects in order, with their memory (echo tails and so on).
pub struct Chain {
    units: Vec<Unit>,
}

impl Chain {
    pub fn new(fx: &[Fx]) -> Self {
        Self { units: fx.iter().filter(|f| !f.off).map(Unit::new).collect() }
    }

    /// Run over interleaved s16 stereo in place.
    pub fn run(&mut self, pcm: &mut [u8]) {
        let mut s: Vec<[f32; 2]> = pcm.chunks_exact(4).map(|f| [i16::from_le_bytes([f[0], f[1]]), i16::from_le_bytes([f[2], f[3]])].map(|v| v as f32 / 32768.0)).collect();
        self.units.iter_mut().for_each(|u| u.run(&mut s));
        for (f, s) in pcm.chunks_exact_mut(4).zip(s) {
            for (o, v) in f.chunks_exact_mut(2).zip(s) {
                o.copy_from_slice(&((v * 32767.0).clamp(-32768.0, 32767.0) as i16).to_le_bytes());
            }
        }
    }
}

/// How loud the outgoing and incoming clip are at `k` (0..1) of an audio transition.
pub fn cross_fade(name: &str, k: f32) -> [f32; 2] {
    let k = k.clamp(0.0, 1.0);
    match name {
        "Linear Fade" => [1.0 - k, k],
        "Smooth Fade" => {
            let s = k * k * (3.0 - 2.0 * k);
            [1.0 - s, s]
        }
        _ => [(k * PI / 2.0).cos(), (k * PI / 2.0).sin()],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fx::{Group, SPECS};

    fn tone(hz: f32, amp: f32, n: usize) -> Vec<u8> {
        (0..n).flat_map(|i| { let v = ((i as f32 / SR * hz * TAU).sin() * amp * 32767.0) as i16; [v.to_le_bytes(), v.to_le_bytes()].concat() }).collect()
    }

    /// Loudness of the left channel in the second half (past the start-up).
    fn rms(pcm: &[u8]) -> f32 {
        let v: Vec<f32> = pcm[pcm.len() / 8 * 4..].chunks_exact(4).map(|f| i16::from_le_bytes([f[0], f[1]]) as f32 / 32767.0).collect();
        (v.iter().map(|v| v * v).sum::<f32>() / v.len() as f32).sqrt()
    }

    fn run(name: &str, v: &[f32], mut pcm: Vec<u8>) -> Vec<u8> {
        let mut fx = Fx::named(name);
        fx.v[..v.len()].copy_from_slice(v);
        let mut c = Chain::new(&[fx]);
        // In uneven pieces, as the player asks for them.
        for part in pcm.chunks_mut(4 * 1237) {
            c.run(part);
        }
        pcm
    }

    #[test]
    fn filters_and_dynamics_do_what_they_say() {
        let n = 24_000;
        let ratio = |name, v: &[f32], hz| rms(&run(name, v, tone(hz, 0.5, n))) / rms(&tone(hz, 0.5, n));
        assert!(ratio("Low Pass", &[1000.0], 200.0) > 0.95 && ratio("Low Pass", &[1000.0], 8000.0) < 0.02);
        assert!(ratio("High Pass", &[1000.0], 200.0) < 0.02 && ratio("High Pass", &[1000.0], 8000.0) > 0.95);
        // +6 dB doubles, in the band asked for only.
        assert!((ratio("Equalizer", &[6.0, 0.0, 1000.0, 0.0], 40.0) - 2.0).abs() < 0.1 && (ratio("Equalizer", &[6.0, 0.0, 1000.0, 0.0], 9000.0) - 1.0).abs() < 0.05);
        assert!((ratio("Equalizer", &[0.0, 0.0, 1000.0, -6.0], 15000.0) - 0.5).abs() < 0.05 && (ratio("Equalizer", &[0.0, -6.0, 1000.0, 0.0], 1000.0) - 0.5).abs() < 0.03);
        assert!(ratio("Hum Remover", &[50.0], 50.0) < 0.1 && ratio("Hum Remover", &[50.0], 1000.0) > 0.95);
        assert!(ratio("Limiter", &[-12.0, 0.0], 440.0) < 0.52);
        assert!(rms(&run("Noise Gate", &[-20.0, 50.0], tone(440.0, 0.01, n))) < 0.0005, "quiet noise is shut out");
        assert!(ratio("Noise Gate", &[-20.0, 50.0], 440.0) > 0.98);
        assert!(ratio("Center Cut", &[1.0], 440.0) < 0.001);
    }

    /// The curve drawn is what's heard, for every shape, down to the lowest frequency.
    #[test]
    fn the_equalizer_does_what_its_curve_shows() {
        for (shape, _) in Shape::ALL {
            for freq in [20.0, 60.0, 1000.0, 9000.0] {
                let mut eq = Eq::default();
                eq.bands[2] = Band { on: true, shape, freq, gain: 9.0, q: 2.0 };
                for hz in [freq, freq * 2.0] {
                    let mut e = Equalizer::default();
                    e.set(Some(eq));
                    let n = 96_000;
                    let power = |v: &[f32]| v[n / 2..].iter().map(|v| v * v).sum::<f32>();
                    let dry: Vec<f32> = (0..n).map(|i| (i as f64 * hz as f64 / RATE as f64 * std::f64::consts::TAU).sin() as f32 * 0.1).collect();
                    let wet: Vec<f32> = dry.iter().map(|x| e.run(0, *x)).collect();
                    let (heard, drawn) = (10.0 * (power(&wet) / power(&dry)).log10(), eq.curve([hz].into_iter())[0]);
                    assert!((heard - drawn).abs() < 0.2 || heard.max(drawn) < -30.0, "{shape:?} {freq} at {hz}: {heard} dB, drawn {drawn}");
                }
            }
        }
        // Flat is untouched, to the bit.
        let mut e = Equalizer::default();
        e.set(Some(Eq::default()));
        assert!([0.1f32, -0.7, 0.33].iter().all(|x| e.run(0, *x) == *x));
    }

    #[test]
    fn echo_repeats_and_pitch_moves() {
        let mut click = vec![0u8; 4 * 48_000];
        click[..4].copy_from_slice(&[0, 64, 0, 64]);
        let o = run("Echo", &[250.0, 0.5, 1.0], click);
        let loud: Vec<usize> = o.chunks_exact(4).enumerate().filter(|(_, f)| i16::from_le_bytes([f[0], f[1]]).abs() > 1500).map(|(i, _)| i).collect();
        assert_eq!(loud, [0, 12_000, 24_000, 36_000]);
        // An octave up: twice as many zero crossings.
        let turns = |p: &[u8]| p[p.len() / 2..].chunks_exact(4).map(|f| i16::from_le_bytes([f[0], f[1]]) > 0).collect::<Vec<_>>().windows(2).filter(|w| w[0] != w[1]).count() as f32;
        let (a, b) = (turns(&tone(440.0, 0.5, 48_000)), turns(&run("Pitch", &[12.0], tone(440.0, 0.5, 48_000))));
        assert!((b / a - 2.0).abs() < 0.12, "{a} -> {b}");
    }

    /// Every sound effect changes the sound, and stays stable at its limits.
    #[test]
    fn every_sound_effect_runs_at_its_limits() {
        // Different left and right, with highs, lows and a loud and a quiet half.
        let src: Vec<u8> = (0..48_000).flat_map(|i| {
            let t = i as f32 / SR;
            let a = if i < 24_000 { 0.8 } else { 0.02 };
            let l = ((t * 220.0 * TAU).sin() * 0.6 + (t * 7000.0 * TAU).sin() * 0.3) * a;
            let r = (t * 330.0 * TAU).sin() * 0.5 * a;
            [((l * 32767.0) as i16).to_le_bytes(), ((r * 32767.0) as i16).to_le_bytes()].concat()
        }).collect();
        for s in SPECS.iter().filter(|s| s.group == Group::Audio) {
            for pick in 0..3 {
                let v: Vec<f32> = s.params.iter().map(|p| [p.3, p.1, p.2][pick]).collect();
                let mut fx = Fx::new(s);
                fx.v = v;
                if s.name == "Equalizer" && pick == 0 {
                    fx.v[0] = 6.0;
                }
                if s.name == "Limiter" && pick == 0 {
                    fx.v[0] = -12.0; // the sound is under the usual -1 dB
                }
                let mut u = Unit::new(&fx);
                let mut pcm: Vec<[f32; 2]> = src.chunks_exact(4).map(|f| [i16::from_le_bytes([f[0], f[1]]), i16::from_le_bytes([f[2], f[3]])].map(|v| v as f32 / 32768.0)).collect();
                let before = pcm.clone();
                u.run(&mut pcm);
                assert!(pcm.iter().flatten().all(|v| v.is_finite() && v.abs() < 60.0), "{} blew up (setting {pick})", s.name);
                assert!(pick != 0 || pcm.iter().zip(&before).any(|(a, b)| (a[0] - b[0]).abs() > 0.001 || (a[1] - b[1]).abs() > 0.001), "{} did nothing", s.name);
            }
        }
        for name in ["Equal Power Fade", "Linear Fade", "Smooth Fade"] {
            assert!(cross_fade(name, 0.0)[1].abs() < 1e-6 && cross_fade(name, 1.0)[0].abs() < 1e-6);
        }
    }
}
