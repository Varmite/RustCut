//! The HDR wheels: exposure, colour and saturation in linear light, for the whole picture and for six parts of its
//! brightness, counted in stops from mid grey. The node's own curve (Apple Log, Rec.709...) is undone first and put back
//! afterwards, so one stop is twice the light on any footage.

use serde::{Deserialize, Serialize};

use crate::cst::{Gamut, Tf};

/// What a picture's numbers stand for.
pub type Space = (Gamut, Tf);

pub const REC709: Space = (Gamut::Rec709, Tf::Gamma24);

/// The zones, from dark to bright. The first three reach from black up to their `at`, the others from there up, so they
/// overlap.
pub const ZONES: [&str; 6] = ["Black", "Dark", "Shadow", "Light", "Highlight", "Specular"];

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Zone {
    /// A balance in stops for R, G and B, and the exposure.
    pub v: [f32; 4],
    pub sat: f32,
    /// Where it ends, in stops from mid grey.
    pub at: f32,
    /// How gently, 0..1: 0.1 is a stop.
    pub soft: f32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Hdr {
    /// None: found from the colour space nodes around this one (`Grade::space`).
    pub space: Option<Space>,
    pub zones: [Zone; 6],
    /// The whole picture, as `Zone::v` and `Zone::sat`.
    pub all: [f32; 4],
    pub sat: f32,
    /// -1 (cool) .. 1 (warm) and -1 (green) .. 1 (magenta), in stops.
    pub temp: f32,
    pub tint: f32,
    /// Degrees.
    pub hue: f32,
    /// How far tones lie from the pivot, which is in stops from mid grey.
    pub contrast: f32,
    pub pivot: f32,
    /// Light added to everything, which shows in the blacks.
    pub black: f32,
}

impl Default for Hdr {
    fn default() -> Self {
        let zones = [-4.0, -1.5, 1.0, -1.0, 1.5, 4.0].map(|at| Zone { v: [0.0; 4], sat: 1.0, at, soft: 0.2 });
        Self { space: None, zones, all: [0.0; 4], sat: 1.0, temp: 0.0, tint: 0.0, hue: 0.0, contrast: 1.0, pivot: 0.0, black: 0.0 }
    }
}

impl Zone {
    /// How much zone `i` counts at `s` stops from mid grey.
    fn share(&self, i: usize, s: f32) -> f32 {
        let t = ((s - self.at) / (10.0 * self.soft).max(0.1) + 0.5).clamp(0.0, 1.0);
        let over = t * t * (3.0 - 2.0 * t);
        if i < 3 { 1.0 - over } else { over }
    }
}

// Tables by the leading bits of a number: 256 steps for each doubling, from 2^-14 to 2^16.
const LOW: i32 = (127 - 14) << 23;
const SHIFT: u32 = 23 - 8;
const STEPS: usize = 30 << 8;

fn step(x: f32) -> i32 {
    (x.to_bits() as i32 - LOW) >> SHIFT
}

/// The middle of step `i`.
fn level(i: usize) -> f32 {
    f32::from_bits((LOW + ((i as i32) << SHIFT) + (1 << (SHIFT - 1))) as u32)
}

/// Above this coded value, highlights pushed past white bend towards it instead of clipping.
const KNEE: f32 = 0.8;

/// The wheels worked out for one space, ready for pixels.
pub struct Ready {
    tf: Tf,
    weigh: [f32; 3],
    decode: [f32; 256],
    encode: Vec<f32>,
    /// By the brightness that comes in: what R, G and B are multiplied by, and the saturation.
    gains: Vec<[f32; 4]>,
    /// Cosine and sine, over the square root of 3, of the hue's turn. None: it stays.
    turn: Option<(f32, f32)>,
    black: f32,
}

impl Hdr {
    /// Everything is at rest, so nothing changes.
    pub fn rests(&self) -> bool {
        let mut d = Hdr { space: self.space, pivot: self.pivot, ..Hdr::default() };
        d.zones.iter_mut().zip(&self.zones).for_each(|(d, z)| (d.at, d.soft) = (z.at, z.soft));
        *self == d
    }

    pub fn ready(&self, (gamut, tf): Space) -> Ready {
        let weigh = gamut.luma();
        let white = [self.temp, -self.tint, -self.temp];
        let mut last: Option<[f32; 2]> = None;
        let gains: Vec<[f32; 4]> = (0..STEPS).map(|i| {
            // The zones go by the picture as the exposure leaves it.
            let s = (level(i) / 0.18).log2() + self.all[3];
            let k: [f32; 6] = std::array::from_fn(|z| self.zones[z].share(z, s));
            let sum = |c: usize| self.zones.iter().zip(k).map(|(z, k)| z.v[c] * k).sum::<f32>();
            let mut out = s + sum(3);
            // A darker tone never ends up above a brighter one, however far apart two zones are pulled.
            if let Some([s0, o0]) = last {
                out = out.max(o0 + 0.1 * (s - s0));
            }
            last = Some([s, out]);
            let tint: [f32; 3] = std::array::from_fn(|c| (white[c] + self.all[c] + sum(c)).exp2());
            // The balance leaves a grey as bright as it was.
            let keep = (self.pivot + (out - self.pivot) * self.contrast - s + self.all[3]).exp2() / dot(weigh, tint).max(0.01);
            [tint[0] * keep, tint[1] * keep, tint[2] * keep, self.zones.iter().zip(k).fold(self.sat, |a, (z, k)| a * (1.0 + (z.sat - 1.0) * k))]
        }).collect();
        // Where white ends up decides how far the highlights bend: not at all while it stays below white.
        let white = tf.decode(1.0);
        let g = gains[step(white).clamp(0, STEPS as i32 - 1) as usize];
        let top = ((tf.encode(white * g[0].max(g[1]).max(g[2]) + self.black) - KNEE) / (1.0 - KNEE)).max(1.0);
        let bend = |y: f32| {
            let t = (y - KNEE) / (1.0 - KNEE);
            if t <= 0.0 { y } else { KNEE + (1.0 - KNEE) * t * (1.0 + t / (top * top)) / (1.0 + t) }
        };
        Ready {
            tf,
            weigh,
            decode: std::array::from_fn(|i| tf.decode(i as f32 / 255.0)),
            encode: (0..STEPS).map(|i| bend(tf.encode(level(i)))).collect(),
            gains,
            turn: (self.hue != 0.0).then(|| (self.hue.to_radians().cos(), self.hue.to_radians().sin() / 3f32.sqrt())),
            black: self.black,
        }
    }
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

impl Ready {
    pub fn apply(&self, rgb: [u8; 3]) -> [u8; 3] {
        let v = rgb.map(|c| self.decode[c as usize]);
        let [r, g, b, sat] = self.gains[step(dot(self.weigh, v).max(0.0)).clamp(0, STEPS as i32 - 1) as usize];
        let mut v = [v[0] * r, v[1] * g, v[2] * b];
        if sat != 1.0 {
            let l = dot(self.weigh, v);
            v = v.map(|x| l + (x - l) * sat);
        }
        if let Some((c, s)) = self.turn {
            // Round the grey axis, as bright as it was.
            let m = (v[0] + v[1] + v[2]) / 3.0 * (1.0 - c);
            let o: [f32; 3] = std::array::from_fn(|i| v[i] * c + m + (v[(i + 2) % 3] - v[(i + 1) % 3]) * s);
            let d = dot(self.weigh, v) - dot(self.weigh, o);
            v = o.map(|x| x + d);
        }
        v.map(|x| x + self.black).map(|x| {
            // Almost no light, or less than none, which camera noise is in log footage.
            let y = if x < level(0) { self.tf.encode(x) } else { self.encode[(step(x) as usize).min(STEPS - 1)] };
            (y.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cst::PRESETS;

    const APPLE: Space = (Gamut::Rec2020, Tf::AppleLog);

    fn exposed(ev: f32) -> Hdr {
        Hdr { all: [0.0, 0.0, 0.0, ev], ..Default::default() }
    }

    fn ramp(h: &Hdr, s: Space) -> Vec<u8> {
        let r = h.ready(s);
        (0..=255).map(|v| r.apply([v; 3])).inspect(|p| assert!(p[0].abs_diff(p[1]) <= 1 && p[1].abs_diff(p[2]) <= 1, "grey stays grey: {p:?}")).map(|p| p[1]).collect()
    }

    #[test]
    fn a_stop_is_twice_the_light_on_any_footage() {
        for &(name, g, tf) in PRESETS {
            for ev in [-2.0f32, -1.0, 0.5, 1.0, 2.0] {
                let out = ramp(&exposed(ev), (g, tf));
                for (v, &o) in out.iter().enumerate() {
                    let want = tf.encode(tf.decode(v as f32 / 255.0) * ev.exp2());
                    // Above the knee the highlights bend.
                    if (0.0..KNEE).contains(&want) {
                        assert!((o as f32 - want * 255.0).abs() <= 1.0, "{name} {ev} at {v}: {o}, not {}", want * 255.0);
                    }
                }
                assert!(out.windows(2).all(|w| w[0] <= w[1]), "{name} {ev}");
            }
        }
    }

    #[test]
    fn apple_log_keeps_its_black_and_its_highlights() {
        let code = |x: f32| (Tf::AppleLog.encode(x) * 255.0).round() as u8;
        let up = ramp(&exposed(1.0), APPLE);
        assert!(up[code(0.0) as usize].abs_diff(code(0.0)) <= 1, "black stays black instead of being lifted");
        assert!(up[code(0.18) as usize].abs_diff(code(0.36)) <= 2);
        assert!(up[255] >= 254 && up[235] < up[245] && up[245] < up[255], "nothing is cut off at the top: {:?}", &up[230..]);
    }

    #[test]
    fn zones_work_on_their_own_part_and_keep_the_order() {
        for s in [APPLE, REC709] {
            let code = |stops: f32| (s.1.encode(0.18 * stops.exp2()) * 255.0).round() as usize;
            let one = |z: usize, ev: f32| { let mut h = Hdr::default(); h.zones[z].v[3] = ev; ramp(&h, s) };
            let (dark, high) = (one(1, 1.0), one(4, -1.0));
            assert!(dark[code(-3.0)] > code(-3.0) as u8 && (code(-0.4)..256).all(|v| dark[v] == v as u8), "{s:?}");
            assert!((high[code(2.45)] as usize) < code(2.45) && (0..code(0.4)).all(|v| high[v] == v as u8), "{s:?}");
            for i in 0..729 {
                let mut h = Hdr::default();
                for (z, k) in [243, 81, 27, 9, 3, 1].into_iter().enumerate() {
                    (h.zones[z].v[3], h.zones[z].soft) = ((i / k % 3) as f32 * 4.0 - 4.0, 0.02);
                }
                // A level less is the tables' rounding, where a zone squeezes many tones into one.
                let out = ramp(&h, s);
                assert!((1..256).all(|v| out[..v].iter().all(|o| *o <= out[v].saturating_add(1))), "{s:?} {h:?}");
            }
        }
    }

    #[test]
    fn colour_controls_keep_the_brightness() {
        let c = crate::grade::balance(0.0, 0.8);
        let light = |p: [u8; 3]| dot(APPLE.0.luma(), p.map(|v| APPLE.1.decode(v as f32 / 255.0)));
        let same = |a: [u8; 3], b: [u8; 3]| (light(a) / light(b) - 1.0).abs() < 0.05;
        let on = |h: Hdr, p: [u8; 3]| h.ready(APPLE).apply(p);
        for h in [Hdr { all: [c[0], c[1], c[2], 0.0], ..Default::default() }, Hdr { temp: 0.5, ..Default::default() }] {
            let warm = on(h, [125; 3]);
            assert!(warm[0] > warm[2] + 5 && same(warm, [125; 3]), "{warm:?}");
        }
        let pink = on(Hdr { tint: 0.5, ..Default::default() }, [125; 3]);
        assert!(pink[0] > pink[1] + 5 && pink[2] > pink[1] + 5 && same(pink, [125; 3]), "{pink:?}");
        let colour = [150, 120, 100];
        let grey = on(Hdr { sat: 0.0, ..Default::default() }, colour);
        assert!(grey[0].abs_diff(grey[2]) <= 1 && same(grey, colour), "{grey:?}");
        let turned = on(Hdr { hue: 120.0, ..Default::default() }, colour);
        assert!(turned[1] > turned[0] && turned[1] > turned[2] && same(turned, colour), "red goes to green: {turned:?}");
    }

    #[test]
    fn contrast_turns_about_the_pivot_and_the_offset_lifts_black() {
        let code = |x: f32| (Tf::AppleLog.encode(x) * 255.0).round() as u8;
        let out = ramp(&Hdr { contrast: 1.5, ..Default::default() }, APPLE);
        assert!(out[code(0.18) as usize].abs_diff(code(0.18)) <= 1 && out[code(0.36) as usize].abs_diff(code(0.18 * 1.5f32.exp2())) <= 2, "{out:?}");
        let out = ramp(&Hdr { black: 0.02, ..Default::default() }, APPLE);
        assert!(out[code(0.0) as usize].abs_diff(code(0.02)) <= 1 && out[code(2.0) as usize].abs_diff(code(2.0)) <= 1);
        let mut moved = Hdr { space: Some(APPLE), pivot: 1.0, ..Default::default() };
        moved.zones[1].at = -3.0;
        assert!(moved.rests() && !exposed(0.1).rests());
    }

    #[test]
    fn nothing_breaks_at_the_limits() {
        for &(_, g, tf) in PRESETS {
            for k in [-1.0f32, 1.0] {
                let zones = Hdr::default().zones.map(|z| Zone { v: [k, -k, k, 4.0 * k], sat: 2.0, soft: 0.0, ..z });
                let h = Hdr { all: [k, -k, k, 6.0 * k], zones, sat: 2.0, temp: k, tint: k, hue: 180.0 * k, contrast: 1.0 + k, pivot: 4.0 * k, black: 0.1 * k, ..Default::default() };
                let r = h.ready((g, tf));
                assert!(r.gains.iter().flatten().chain(&r.encode).all(|v| v.is_finite()));
                for p in [[0; 3], [255; 3], [255, 0, 0], [0, 0, 255]] {
                    r.apply(p);
                }
            }
        }
    }

    /// `cargo test --release hdr_speed -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn hdr_speed() {
        let mut px: Vec<u8> = (0..1920 * 1080 * 4).map(|i| (i * 7 % 251) as u8).collect();
        let g = crate::grade::Grade { hdr: Hdr { space: Some(APPLE), ..exposed(0.7) }, ..Default::default() };
        let t = std::time::Instant::now();
        (0..20).for_each(|_| g.apply_rgba(&mut px, 1920, 0));
        println!("HDR wheels at 1080p: {:.1} ms", t.elapsed().as_secs_f64() * 50.0);
    }
}
