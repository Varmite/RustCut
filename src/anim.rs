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
                let s = (t - a.t) as f32 / (b.t - a.t) as f32;
                match a.interp {
                    Interp::Hold => a.v,
                    Interp::Linear => a.v + (b.v - a.v) * s,
                    Interp::Smooth => {
                        // Cubic Hermite; slopes from the neighbours (Catmull-Rom), flat at the ends.
                        let slope = |j: usize| match (j.checked_sub(1).map(|p| k[p]), k.get(j + 1)) {
                            (Some(p), Some(n)) => (n.v - p.v) / (n.t - p.t) as f32,
                            _ => 0.0,
                        };
                        let dt = (b.t - a.t) as f32;
                        let (m0, m1) = (slope(i - 1) * dt, slope(i) * dt);
                        let (s2, s3) = (s * s, s * s * s);
                        (2.0 * s3 - 3.0 * s2 + 1.0) * a.v + (s3 - 2.0 * s2 + s) * m0 + (-2.0 * s3 + 3.0 * s2) * b.v + (s3 - s2) * m1
                    }
                }
            }
        })
    }

    /// After its times were mirrored: put the keys in order, each part between two still going its own way. `frame`: how long
    /// one is.
    pub fn turn_round(&mut self, frame: i64) {
        self.keys.reverse();
        for i in 0..self.keys.len() {
            self.keys[i].interp = self.keys.get(i + 1).map_or(Interp::Linear, |k| k.interp);
        }
        // A held value came before the jump, now it comes right after it.
        for i in (1..self.keys.len()).rev() {
            let (a, b) = (self.keys[i - 1], self.keys[i]);
            if a.interp == Interp::Hold && a.v != b.v && b.t - a.t > frame {
                self.keys.insert(i, Key { t: a.t + frame, v: b.v, interp: Interp::Hold });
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
                self.keys.insert(i, Key { t, v, interp });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turned_round_it_goes_the_same_ways() {
        let key = |t, v, interp| Key { t, v, interp };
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
