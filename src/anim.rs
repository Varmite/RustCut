//! Keyframe animation of node values: a curve per animated value, keyed by the clip's source time.

use serde::{Deserialize, Serialize};

/// How a key travels to the next one.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Interp {
    /// Eases in and out, passing smoothly through the keys around it.
    Smooth,
    Linear,
    /// Keeps its value until the next key.
    Hold,
}

impl Interp {
    pub const ALL: [Interp; 3] = [Interp::Smooth, Interp::Linear, Interp::Hold];

    pub fn label(self) -> &'static str {
        match self {
            Interp::Smooth => "Smooth",
            Interp::Linear => "Linear",
            Interp::Hold => "Hold",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
pub struct Key {
    pub t: i64,
    pub v: f32,
    pub interp: Interp,
    /// Handles pulled by hand, before and after the key: how far away (ticks, value). They shape the curve in place of `interp`.
    #[serde(default, skip_serializing_if = "unbent")]
    pub bend: [Option<[f32; 2]>; 2],
}

fn unbent(b: &[Option<[f32; 2]>; 2]) -> bool {
    *b == [None; 2]
}

/// The curve of Bezier points `p` at `s` (0..1), and the points of its halves there: up to `s`, and from there on.
fn split(p: [(f64, f64); 4], s: f64) -> ([(f64, f64); 4], [(f64, f64); 4]) {
    let mid = |a: (f64, f64), b: (f64, f64)| (a.0 + (b.0 - a.0) * s, a.1 + (b.1 - a.1) * s);
    let (a, b, c) = (mid(p[0], p[1]), mid(p[1], p[2]), mid(p[2], p[3]));
    let (d, e) = (mid(a, b), mid(b, c));
    let m = mid(d, e);
    ([p[0], a, d, m], [m, e, c, p[3]])
}

/// Keys sorted by time, at most one per time.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
pub struct Curve {
    pub keys: Vec<Key>,
}

impl Curve {
    pub fn value(&self, t: i64) -> Option<f32> {
        let k = &self.keys;
        let i = k.partition_point(|key| key.t <= t);
        Some(match i {
            0 => k.first()?.v,
            i if i == k.len() => k[i - 1].v,
            i => {
                let (a, b) = (k[i - 1], k[i]);
                if let Some(p) = self.bent(i - 1) {
                    return Some(split(p, Self::when(p, t)).0[3].1 as f32);
                }
                let s = (t - a.t) as f32 / (b.t - a.t) as f32;
                match a.interp {
                    Interp::Hold => a.v,
                    Interp::Linear => a.v + (b.v - a.v) * s,
                    Interp::Smooth => {
                        // Cubic Hermite.
                        let dt = (b.t - a.t) as f32;
                        let (m0, m1) = (self.slope(i - 1) * dt, self.slope(i) * dt);
                        let (s2, s3) = (s * s, s * s * s);
                        (2.0 * s3 - 3.0 * s2 + 1.0) * a.v + (s3 - 2.0 * s2 + s) * m0 + (-2.0 * s3 + 3.0 * s2) * b.v + (s3 - s2) * m1
                    }
                }
            }
        })
    }

    /// How steep a smooth curve passes key `j`: from its neighbours (Catmull-Rom), flat at the ends.
    fn slope(&self, j: usize) -> f32 {
        match (j.checked_sub(1).map(|p| self.keys[p]), self.keys.get(j + 1)) {
            (Some(p), Some(n)) => (n.v - p.v) / (n.t - p.t) as f32,
            _ => 0.0,
        }
    }

    /// How far from key `i` its handle before (`side` 0) or after it (1) is, as the curve goes now, pulled or not. None where there's
    /// nothing to shape: past the ends, and where the value is held.
    pub fn handle(&self, i: usize, side: usize) -> Option<[f32; 2]> {
        let j = if side == 1 { i + 1 } else { i.checked_sub(1)? };
        let (key, other) = (self.keys.get(i)?, self.keys.get(j)?);
        let way = self.keys[i.min(j)].interp;
        if way == Interp::Hold {
            return None;
        }
        let far = (other.t - key.t) as f32;
        Some(match key.bend[side] {
            // Keys that moved closer shorten it, or the curve would run back in time.
            Some([t, v]) => {
                let k = (far.abs() / t.abs().max(1.0)).min(1.0);
                [t * k, v * k]
            }
            None if way == Interp::Linear => [far / 3.0, (other.v - key.v) / 3.0],
            None => [far / 3.0, self.slope(i) * far / 3.0],
        })
    }

    /// The Bezier points from key `i` to the next, if a handle was pulled there.
    fn bent(&self, i: usize) -> Option<[(f64, f64); 4]> {
        let (a, b) = (self.keys[i], self.keys[i + 1]);
        if a.bend[1].is_none() && b.bend[0].is_none() {
            return None;
        }
        let (p, q) = (self.handle(i, 1)?, self.handle(i + 1, 0)?);
        let at = |k: Key, h: [f32; 2]| (k.t as f64 + h[0] as f64, k.v as f64 + h[1] as f64);
        Some([at(a, [0.0; 2]), at(a, p), at(b, q), at(b, [0.0; 2])])
    }

    /// Where on it (0..1) the time is `t`. Handles never reach past the other key, so time only goes forwards.
    fn when(p: [(f64, f64); 4], t: i64) -> f64 {
        let (mut lo, mut hi) = (0.0, 1.0);
        for _ in 0..40 {
            let s = (lo + hi) / 2.0;
            if split(p, s).0[3].0 < t as f64 { lo = s } else { hi = s }
        }
        (lo + hi) / 2.0
    }

    /// Whether the curve passes key `i` without a corner.
    pub fn even(&self, i: usize) -> bool {
        let (Some(a), Some(b)) = (self.handle(i, 0), self.handle(i, 1)) else { return false };
        let turn = |h: [f32; 2]| h[1] / if h[0].abs() < 1.0 { h[0].signum() } else { h[0] };
        let (a, b) = (turn(a), turn(b));
        (a - b).abs() <= 0.02 * a.abs().max(b.abs())
    }

    /// Pull a handle of key `i` to `to` from it (ticks, value). `both`: the one on the other side stays in line with it.
    pub fn pull(&mut self, i: usize, side: usize, to: [f32; 2], both: bool) {
        if self.handle(i, side).is_none() {
            return;
        }
        let far = (self.keys[if side == 1 { i + 1 } else { i - 1 }].t - self.keys[i].t) as f32;
        let t = to[0].clamp(far.min(0.0), far.max(0.0));
        let other = self.handle(i, 1 - side).filter(|_| both && t.abs() > far.abs() / 100.0);
        self.keys[i].bend[side] = Some([t, to[1]]);
        if let Some([o, _]) = other {
            self.keys[i].bend[1 - side] = Some([o, to[1] / t * o]);
        }
    }

    /// How key `i` goes to the next one; handles pulled there are let go.
    pub fn ease(&mut self, i: usize, way: Interp) {
        self.keys[i].interp = way;
        self.keys[i].bend[1] = None;
        if let Some(k) = self.keys.get_mut(i + 1) {
            k.bend[0] = None;
        }
    }

    /// After its times were mirrored: put the keys in order, each part between two still going its own way. `frame`: how long
    /// one is.
    pub fn turn_round(&mut self, frame: i64) {
        self.keys.reverse();
        for k in &mut self.keys {
            k.bend.swap(0, 1);
            k.bend.iter_mut().flatten().for_each(|b| b[0] = -b[0]);
        }
        for i in 0..self.keys.len() {
            self.keys[i].interp = self.keys.get(i + 1).map_or(Interp::Linear, |k| k.interp);
        }
        // A held value came before the jump, now it comes right after it.
        for i in (1..self.keys.len()).rev() {
            let (a, b) = (self.keys[i - 1], self.keys[i]);
            if a.interp == Interp::Hold && a.v != b.v && b.t - a.t > frame {
                self.keys.insert(i, Key { t: a.t + frame, v: b.v, interp: Interp::Hold, bend: [None; 2] });
            }
        }
    }

    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    pub fn find(&self, t: i64) -> Option<usize> {
        self.keys.iter().position(|k| k.t == t)
    }

    /// Set the value at `t`, adding a key there if there isn't one.
    pub fn set(&mut self, t: i64, v: f32) {
        match self.keys.binary_search_by_key(&t, |k| k.t) {
            Ok(i) => self.keys[i].v = v,
            Err(i) => {
                // A new key takes the interpolation of the one before it (smooth on an empty curve).
                let interp = i.checked_sub(1).map_or(Interp::Smooth, |p| self.keys[p].interp);
                // The way there and on stays the same where it was shaped by hand.
                let halves = (i > 0 && i < self.keys.len()).then(|| self.bent(i - 1)).flatten().map(|p| split(p, Self::when(p, t)));
                self.keys.insert(i, Key { t, v, interp, bend: [None; 2] });
                if let Some((a, b)) = halves {
                    let far = |from: (f64, f64), to: (f64, f64)| Some([(to.0 - from.0) as f32, (to.1 - from.1) as f32]);
                    self.keys[i - 1].bend[1] = far(a[0], a[1]);
                    self.keys[i].bend = [far(a[3], a[2]), far(b[0], b[1])];
                    self.keys[i + 1].bend[0] = far(b[3], b[2]);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turned_round_it_goes_the_same_ways() {
        let key = |t, v, interp| Key { t, v, interp, bend: [None; 2] };
        let mut c = Curve { keys: vec![key(0, 0.0, Interp::Linear), key(10, 5.0, Interp::Hold), key(20, 9.0, Interp::Smooth), key(30, 1.0, Interp::Linear)] };
        let was = c.clone();
        c.keys.iter_mut().for_each(|k| k.t = 30 - k.t);
        c.turn_round(1);
        assert!(c.keys.windows(2).all(|k| k[0].t < k[1].t));
        for t in 0..=30 {
            assert!((c.value(30 - t).unwrap() - was.value(t).unwrap()).abs() < 1e-3 || (20..30).contains(&t), "{t}");
        }
    }

    #[test]
    fn handles_shape_the_curve() {
        let mut c = Curve::default();
        [(0, 0.0), (1000, 10.0), (2000, 20.0)].into_iter().for_each(|(t, v)| c.set(t, v));
        c.keys.iter_mut().for_each(|k| k.interp = Interp::Linear);
        assert!(c.even(1) && c.handle(0, 0).is_none() && c.handle(2, 1).is_none());
        // A handle on the line changes nothing; one held flat eases out, and the one across stays in line with it.
        c.pull(1, 1, [300.0, 3.0], true);
        assert!((0..=2000).step_by(50).all(|t| (c.value(t).unwrap() - t as f32 / 100.0).abs() < 1e-3));
        c.pull(1, 1, [500.0, 0.0], true);
        assert!(c.even(1) && c.keys[1].bend[0].unwrap()[1] == 0.0, "{:?}", c.keys[1]);
        assert!(c.value(1200).unwrap() < 11.0 && c.value(800).unwrap() > 8.5, "{:?} {:?}", c.value(1200), c.value(800));
        // By itself it makes a corner. Never past the next key, however far it's pulled.
        c.pull(1, 0, [-9000.0, -40.0], false);
        assert!(!c.even(1) && c.keys[1].bend[0].unwrap()[0] == -1000.0);
        assert!([0, 1000, 2000].map(|t| c.value(t).unwrap()).iter().zip([0.0, 10.0, 20.0]).all(|(a, b)| (a - b).abs() < 1e-3));
        // A key added on it leaves its shape alone, and so does turning it round.
        let (was, mut round) = (c.clone(), c.clone());
        for t in [300, 1400, 1700] {
            let v = c.value(t).unwrap();
            c.set(t, v);
        }
        round.keys.iter_mut().for_each(|k| k.t = 2000 - k.t);
        round.turn_round(1);
        for t in (0..=2000).step_by(10) {
            let v = was.value(t).unwrap();
            assert!((c.value(t).unwrap() - v).abs() < 0.02 && (round.value(2000 - t).unwrap() - v).abs() < 0.02, "{t}: {v} {:?} {:?}", c.value(t), round.value(2000 - t));
        }
        c = was;
        c.ease(1, Interp::Linear);
        assert!((c.value(1500).unwrap() - 15.0).abs() < 1e-3 && c.keys[1].bend[0].is_some());
        // Files from before have none.
        let old: Curve = serde_json::from_str(r#"{"keys":[{"t":1,"v":2.0,"interp":"Linear"}]}"#).unwrap();
        assert!(old.keys[0].bend == [None; 2] && !serde_json::to_string(&old).unwrap().contains("bend"));
    }

    #[test]
    fn curves_interpolate_each_way() {
        let mut c = Curve::default();
        assert_eq!(c.value(5), None);
        c.set(10, 1.0);
        c.set(20, 3.0);
        assert_eq!((c.value(0), c.value(30)), (Some(1.0), Some(3.0)), "flat before the first key and after the last");
        assert_eq!(c.value(15), Some(2.0), "smooth with flat ends is symmetric: half way at the middle");
        assert!(c.value(12).unwrap() < 1.0 + 2.0 * 0.2, "and eases out of the first key");
        c.keys[0].interp = Interp::Linear;
        assert_eq!(c.value(12), Some(1.4));
        c.keys[0].interp = Interp::Hold;
        assert_eq!(c.value(19), Some(1.0));
        c.set(20, 5.0);
        c.set(15, 0.0);
        assert_eq!(c.keys.iter().map(|k| (k.t, k.v)).collect::<Vec<_>>(), vec![(10, 1.0), (15, 0.0), (20, 5.0)]);
        assert_eq!(c.keys[1].interp, Interp::Hold, "a new key copies the one before it");
    }
}
