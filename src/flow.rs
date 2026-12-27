//! Pictures between two frames, for slow motion and Smooth Cut. The movement between both is found for the whole picture at
//! once, as one smooth field (`dense`), then carried to the moment wanted, where both frames are moved to it and mixed. What
//! only one of them shows, because something moved over it, comes from that one. What has no match at all goes along with
//! what's around it and fades: where it goes wrong the picture gets soft, not torn.

use crate::carry::{Plane, Planes};
use crate::comp::{Img, par_chunks, par_rows};
use crate::player::Frame;
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex, OnceLock};

/// What fills the time between two frames.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum Fill {
    /// Nothing: frames repeat.
    Nearest,
    /// Both frames, one fading into the other.
    Blend,
    #[default]
    Flow,
    /// By a network (`enhance.rs`); optical flow while that isn't here.
    Ai,
}

/// A picture to look at: worked on already, or as it was decoded (which saves turning it into numbers first).
pub trait Look: Sync {
    fn size(&self) -> (usize, usize);
    fn px(&self, i: usize) -> [f32; 4];
}

impl Look for Img {
    fn size(&self) -> (usize, usize) {
        (self.w, self.h)
    }

    #[inline(always)]
    fn px(&self, i: usize) -> [f32; 4] {
        self.px[i]
    }
}

impl Look for Frame {
    fn size(&self) -> (usize, usize) {
        (self.width, self.height)
    }

    #[inline(always)]
    fn px(&self, i: usize) -> [f32; 4] {
        let p: &[u8; 4] = self.rgba[i * 4..][..4].try_into().unwrap();
        p.map(|v| v as f32 * (1.0 / 255.0))
    }
}

type V = [f32; 2];

/// Movement is known for squares of this many pixels.
const D: usize = 2;
/// Badly matched: brightness this far off, a pixel.
const BAD: f32 = crate::carry::BAD;

/// How two frames relate. It holds for every moment between them.
struct Flow {
    /// For each square of the first where it goes, and of the second where it came from.
    ways: [Way; 2],
    /// Two different scenes.
    cut: bool,
    /// It was found on pictures this many times smaller.
    small: usize,
}

/// One frame's movement to the other, in squares of `D`.
struct Way {
    to: Vec<V>,
    /// How much each counts where several arrive: what's hidden in the other frame has no match there.
    sure: Vec<f32>,
}

/// The picture `k` (0..1) of the way from `a` to `b`, which are the same size.
pub fn between<T: Look>(a: &T, b: &T, k: f32, fill: Fill) -> Img {
    match fill {
        Fill::Nearest => return mix(a, b, k.round()),
        Fill::Blend => return mix(a, b, k),
        Fill::Flow | Fill::Ai => {}
    }
    let flow = find(a, b, 1);
    if flow.cut {
        return between(a, b, k, Fill::Nearest);
    }
    (fill == Fill::Ai).then(|| crate::enhance::between(a, b, k)).flatten().unwrap_or_else(|| flow.at(a, b, k, None))
}

/// The picture `k` of the way from the end of one shot to the start of another (Smooth Cut): what's in both moves from its
/// place in the one to that in the other, the rest fades: quickly around the middle, or something that's elsewhere after the
/// cut is seen twice all the while. `fast`: the movement is looked for on pictures half as big.
pub fn morph(a: &Img, b: &Img, k: f32, fast: bool) -> Img {
    let t = ((k - 0.3) / 0.4).clamp(0.0, 1.0);
    // A little of both all along, for what only one of them shows.
    let much = 0.03 * k + 0.97 * t * t * (3.0 - 2.0 * t);
    find(a, b, if fast { 2 } else { 1 }).at(a, b, k, Some(much))
}

fn mix<T: Look>(a: &T, b: &T, k: f32) -> Img {
    let (w, h) = a.size();
    let mut out = Img::new(w, h);
    par_rows(&mut out.px, w, |y, row| {
        row.iter_mut().enumerate().for_each(|(x, o)| {
            let (p, q) = (a.px(y * w + x), b.px(y * w + x));
            *o = std::array::from_fn(|c| p[c] * (1.0 - k) + q[c] * k);
        });
    });
    out
}

/// The flow between two pictures: made once, however many moments between them are asked for, by however many threads.
fn find<T: Look>(a: &T, b: &T, small: usize) -> Arc<Flow> {
    let (fw, fh) = a.size();
    let (w, h) = (fw.div_ceil(small), fh.div_ceil(small));
    type Kept = Vec<(u64, Arc<OnceLock<Arc<Flow>>>)>;
    static KEPT: Mutex<Kept> = Mutex::new(Vec::new());
    // Not as the eye weighs them: in blue light or under water there would be next to nothing to go by.
    let [la, lb] = [a, b].map(|i| {
        let mut out = vec![0u8; w * h];
        par_chunks(&mut out, w, |y, row| row.iter_mut().enumerate().for_each(|(x, o)| {
            let mut sum = 0.0;
            for n in 0..small * small {
                let p = i.px((y * small + n / small).min(fh - 1) * fw + (x * small + n % small).min(fw - 1));
                sum += 0.35 * p[0] + 0.35 * p[1] + 0.3 * p[2];
            }
            *o = ((sum / (small * small) as f32).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
        }));
        out
    });
    let key = [&la, &lb].iter().fold((w * 4 + small) as u64, |h, l| l.chunks(8).fold(h, |h, c| (h.rotate_left(5) ^ c.iter().fold(0, |v, b| v << 8 | *b as u64)).wrapping_mul(0x517C_C1B7_2722_0A95)));
    let slot = {
        let mut kept = KEPT.lock().unwrap_or_else(|p| p.into_inner());
        let slot = kept.iter().position(|e| e.0 == key).map_or_else(Default::default, |i| kept.remove(i).1);
        kept.insert(0, (key, slot));
        kept.truncate(6);
        kept[0].1.clone()
    };
    slot.get_or_init(|| Arc::new(Flow { small, ..Flow::new(la, lb, w, h) })).clone()
}

impl Flow {
    fn new(a: Vec<u8>, b: Vec<u8>, w: usize, h: usize) -> Flow {
        let (a, b) = (Planes::from_luma(a, w, h), Planes::from_luma(b, w, h));
        let to = {
            let (a, b) = (Level::all(&a.0[0]), Level::all(&b.0[0]));
            [dense(&a, &b), dense(&b, &a)]
        };
        let (dw, dh) = (w.div_ceil(D), h.div_ceil(D));
        let sure = [(&a, &b, 0), (&b, &a, 1)].map(|(p, q, i)| {
            let (p, q, to, back) = (&p.0[0], &q.0[0], &to[i], &to[1 - i]);
            let mut out = vec![(0f32, 0f32); dw * dh];
            par_chunks(&mut out, dw, |y, row| {
                for (x, o) in row.iter_mut().enumerate() {
                    let v = to[y * dw + x];
                    let at = [(x * D) as f32 + 0.5, (y * D) as f32 + 0.5];
                    let off = [[-1.5, 0.0], [1.5, 0.0], [0.0, -1.5], [0.0, 1.5]].iter().map(|d| (p.at(at[0] + d[0], at[1] + d[1]) - q.at(at[0] + d[0] + v[0], at[1] + d[1] + v[1])).abs()).sum::<f32>() / 4.0;
                    // The way back should lead here again.
                    let (tx, ty) = (((at[0] + v[0]) / D as f32).clamp(0.0, dw as f32 - 1.0) as usize, ((at[1] + v[1]) / D as f32).clamp(0.0, dh as f32 - 1.0) as usize);
                    let u = back[ty * dw + tx];
                    let astray = (v[0] + u[0]).hypot(v[1] + u[1]) / (1.0 + 0.05 * v[0].hypot(v[1]));
                    *o = ((-(off / 10.0) - (astray / 3.0).min(3.0)).exp().max(1e-3), off);
                }
            });
            let off = mean(&out.iter().map(|o| o.1).collect::<Vec<_>>(), dw, dh, 2);
            let bad = off.iter().filter(|o| **o > BAD).count();
            let mut out: Vec<f32> = out.into_iter().map(|o| o.0).collect();
            // One square that happens to match among many that don't is no more sure than they are.
            let near = mean(&out, dw, dh, 6);
            out.iter_mut().zip(near).for_each(|(o, n)| *o = (*o * n * n).max(1e-4));
            (out, bad)
        });
        let [ta, tb] = [0, 1].map(|i| calm(&to[i], &sure[i].0, dw, dh));
        let [(sa, bad), (sb, worse)] = sure;
        let cut = (bad + worse) * 5 > 2 * dw * dh * 3;
        Flow { ways: [Way { to: ta, sure: sa }, Way { to: tb, sure: sb }], cut, small: 1 }
    }

    /// `k` of the way. `fade`: how much of the second picture there is where both have something to show, if not as much,
    /// and then softly, since a lot more has no match.
    fn at<T: Look>(&self, a: &T, b: &T, k: f32, fade: Option<f32>) -> Img {
        let (w, h) = a.size();
        let (dw, dh) = (w.div_ceil(self.small).div_ceil(D), h.div_ceil(self.small).div_ceil(D));
        let (scale, side) = (self.small as f32, (self.small * D) as f32);
        let (first, second) = std::thread::scope(|s| {
            let first = s.spawn(|| self.ways[0].carry(k, dw, dh));
            let second = self.ways[1].carry(1.0 - k, dw, dh);
            (first.join().unwrap(), second)
        });
        let mut out = Img::new(w, h);
        par_rows(&mut out.px, w, |y, row| {
            for (x, o) in row.iter_mut().enumerate() {
                let (px, py) = (x as f32, y as f32);
                let (gx, gy) = ((px + 0.5) / side - 0.5, (py + 0.5) / side - 0.5);
                let (p, q) = (look(&first, dw, dh, gx, gy), look(&second, dw, dh, gx, gy));
                let (ka, kb) = fade.map_or(((1.0 - k) * p[2], k * q[2]), |k| ((1.0 - k) * p[2].sqrt(), k * q[2].sqrt()));
                let kb = kb / (ka + kb).max(1e-9);
                let from = |img: &T, v: [f32; 3], k: f32| sharp(img, px - k * scale * v[0], py - k * scale * v[1]);
                *o = if kb < 0.004 {
                    from(a, p, k)
                } else if kb > 0.996 {
                    from(b, q, 1.0 - k)
                } else {
                    let (p, q) = (from(a, p, k), from(b, q, 1.0 - k));
                    std::array::from_fn(|c| p[c] + (q[c] - p[c]) * kb)
                };
                *o = o.map(|v| v.max(0.0));
                o[3] = if o[3] > 0.999 { 1.0 } else { o[3] };
            }
        });
        out
    }
}

/// Between the squares: the movement, and how much this frame has to say there.
fn look(f: &[[f32; 3]], w: usize, h: usize, x: f32, y: f32) -> [f32; 3] {
    let (x, y) = (x.clamp(0.0, (w - 1) as f32), y.clamp(0.0, (h - 1) as f32));
    let (x0, y0, fx, fy) = (x as usize, y as usize, x.fract(), y.fract());
    let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
    let (a, b, c, d) = (f[y0 * w + x0], f[y0 * w + x1], f[y1 * w + x0], f[y1 * w + x1]);
    std::array::from_fn(|i| {
        let (p, q) = (a[i] + (b[i] - a[i]) * fx, c[i] + (d[i] - c[i]) * fx);
        p + (q - p) * fy
    })
}

impl Way {
    /// Each square goes `k` of its way. For every square of the picture there: the movement of what arrived, and how much
    /// of it is covered (what isn't, was hidden in this frame).
    fn carry(&self, k: f32, w: usize, h: usize) -> Vec<[f32; 3]> {
        // Movement by weight, weight, cover.
        let mut sum = vec![[0f32; 4]; w * h];
        for (i, (v, sure)) in self.to.iter().zip(&self.sure).enumerate() {
            let (x, y) = ((i % w) as f32 + v[0] * k / D as f32, (i / w) as f32 + v[1] * k / D as f32);
            let (x0, y0) = (x.floor(), y.floor());
            let (fx, fy) = (x - x0, y - y0);
            for (dx, dy, part) in [(0, 0, (1.0 - fx) * (1.0 - fy)), (1, 0, fx * (1.0 - fy)), (0, 1, (1.0 - fx) * fy), (1, 1, fx * fy)] {
                let (x, y) = (x0 as i64 + dx, y0 as i64 + dy);
                if x >= 0 && y >= 0 && x < w as i64 && y < h as i64 {
                    let (o, much) = (&mut sum[y as usize * w + x as usize], part * sure);
                    *o = [o[0] + v[0] * much, o[1] + v[1] * much, o[2] + much, o[3] + part];
                }
            }
        }
        let cover = mean(&sum.iter().map(|o| o[3].min(1.5)).collect::<Vec<_>>(), w, h, 1);
        let sure = mean(&sum.iter().map(|o| o[2]).collect::<Vec<_>>(), w, h, 2);
        let mut sum = steady(sum, w, h);
        fill(&mut sum, w, h);
        sum.iter().zip(cover.iter().zip(sure)).map(|(o, (c, sure))| {
            let t = ((c - 0.25) / 0.5).clamp(0.0, 1.0);
            [o[0], o[1], (t * t * (3.0 - 2.0 * t) * (0.1 + sure)).max(1e-3)]
        }).collect()
    }
}

/// Where nothing sure arrived, the sure movements around it have the say.
fn steady(sum: Vec<[f32; 4]>, w: usize, h: usize) -> Vec<[f32; 4]> {
    let all = around(&sum, w, h, 4, |a, b| std::array::from_fn(|c| a[c] + b[c]));
    let mut out = sum;
    out.iter_mut().zip(all).for_each(|(o, all)| {
        // Its own counts for most when it's sure, next to nothing when not.
        let own = 10.0 * (o[2] / o[3].max(0.3)).powi(2);
        *o = std::array::from_fn(|c| if c == 3 { o[3].max(all[3] / 81.0) } else { o[c] * own + all[c] / 81.0 });
    });
    out
}

/// The sum of the square around each, `far` to every side.
fn around<T: Copy + Default + Send + Sync>(of: &[T], w: usize, h: usize, far: usize, add: impl Fn(T, T) -> T + Sync) -> Vec<T> {
    let (mut across, mut out) = (of.to_vec(), of.to_vec());
    par_chunks(&mut across, w, |y, row| {
        let from = &of[y * w..][..w];
        row.iter_mut().enumerate().for_each(|(x, o)| *o = from[x.saturating_sub(far)..(x + far + 1).min(w)].iter().copied().fold(T::default(), &add));
    });
    par_chunks(&mut out, w, |y, row| {
        row.fill(T::default());
        for y in y.saturating_sub(far)..(y + far + 1).min(h) {
            row.iter_mut().zip(&across[y * w..][..w]).for_each(|(o, p)| *o = add(*o, *p));
        }
    });
    out
}

fn mean(of: &[f32], w: usize, h: usize, far: usize) -> Vec<f32> {
    let n = ((2 * far + 1) * (2 * far + 1)) as f32;
    around(of, w, h, far, |a, b| a + b).into_iter().map(|v| v / n).collect()
}

/// Weighted sums become means; where nothing is, what's around it goes on.
fn fill(sum: &mut [[f32; 4]], w: usize, h: usize) {
    if w > 1 || h > 1 {
        let (sw, sh) = (w.div_ceil(2), h.div_ceil(2));
        if sum.iter().any(|o| o[3] < 0.25) {
            let mut small = vec![[0f32; 4]; sw * sh];
            for (i, o) in sum.iter().enumerate() {
                let s = &mut small[i / w / 2 * sw + i % w / 2];
                (0..4).for_each(|c| s[c] += o[c]);
            }
            fill(&mut small, sw, sh);
            let small: Vec<[f32; 3]> = small.iter().map(|s| [s[0], s[1], 0.0]).collect();
            for (i, o) in sum.iter_mut().enumerate().filter(|(_, o)| o[3] < 0.25) {
                let v = look(&small, sw, sh, (i % w) as f32 / 2.0 - 0.25, (i / w) as f32 / 2.0 - 0.25);
                *o = [v[0], v[1], 1.0, 1.0];
            }
        }
    }
    for o in sum.iter_mut() {
        let n = o[2].max(1e-9);
        *o = [o[0] / n, o[1] / n, 1.0, 1.0];
    }
}

/// A picture with how fast it gets brighter to the right and downwards.
struct Level {
    w: usize,
    h: usize,
    px: Vec<f32>,
    slope: Vec<V>,
}

impl Level {
    fn new(px: Vec<f32>, w: usize, h: usize) -> Self {
        let mut slope = vec![[0f32; 2]; w * h];
        rows(&mut slope, w, |y, row| {
            for (x, o) in row.iter_mut().enumerate() {
                let p = |x: usize, y: usize| px[y * w + x];
                *o = [(p((x + 1).min(w - 1), y) - p(x.saturating_sub(1), y)) / 2.0, (p(x, (y + 1).min(h - 1)) - p(x, y.saturating_sub(1))) / 2.0];
            }
        });
        Level { w, h, px, slope }
    }

    fn half(&self) -> Self {
        let (w, h) = (self.w.div_ceil(2), self.h.div_ceil(2));
        let mut px = vec![0f32; w * h];
        rows(&mut px, w, |y, row| {
            for (x, o) in row.iter_mut().enumerate() {
                let p = |x: usize, y: usize| self.px[y.min(self.h - 1) * self.w + x.min(self.w - 1)];
                *o = (p(2 * x, 2 * y) + p(2 * x + 1, 2 * y) + p(2 * x, 2 * y + 1) + p(2 * x + 1, 2 * y + 1)) / 4.0;
            }
        });
        Self::new(px, w, h)
    }

    /// Half the size, half of that, and so on.
    fn all(p: &Plane) -> Vec<Self> {
        let whole = Level { w: p.w, h: p.h, px: p.px.iter().map(|v| *v as f32).collect(), slope: Vec::new() };
        let mut all = vec![whole.half()];
        while let Some(next) = all.last().filter(|l| l.w.min(l.h) >= 24).map(Level::half) {
            all.push(next);
        }
        all
    }
}

/// Rows side by side, but only where that's worth starting threads for.
fn rows<T: Send>(out: &mut [T], w: usize, f: impl Fn(usize, &mut [T]) + Sync) {
    if out.len() < 20_000 {
        return out.chunks_mut(w.max(1)).enumerate().for_each(|(y, row)| f(y, row));
    }
    par_chunks(out, w, f);
}

/// The four pixels around a place and how much each counts.
#[inline(always)]
fn spot(w: usize, h: usize, x: f32, y: f32) -> ([usize; 4], [f32; 4]) {
    let (x, y) = (x.clamp(0.0, (w - 1) as f32), y.clamp(0.0, (h - 1) as f32));
    let (x0, y0) = (x as usize, y as usize);
    let (fx, fy) = (x - x0 as f32, y - y0 as f32);
    let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
    ([y0 * w + x0, y0 * w + x1, y1 * w + x0, y1 * w + x1], [(1.0 - fx) * (1.0 - fy), fx * (1.0 - fy), (1.0 - fx) * fy, fx * fy])
}

#[inline(always)]
fn at(p: &[f32], w: usize, h: usize, x: f32, y: f32) -> f32 {
    let (i, k) = spot(w, h, x, y);
    p[i[0]] * k[0] + p[i[1]] * k[1] + p[i[2]] * k[2] + p[i[3]] * k[3]
}

/// The movement from `a` to `b` for every pixel of the picture at half size, in pixels of the whole one. From a very small
/// picture up, patches slide to where they match, then the field as a whole is made smooth.
fn dense(a: &[Level], b: &[Level]) -> Vec<V> {
    let mut flow: Option<(Vec<V>, usize, usize)> = None;
    for (a, b) in a.iter().zip(b).rev() {
        let mut start = vec![[0f32; 2]; a.w * a.h];
        if let Some((f, w, h)) = &flow {
            rows(&mut start, a.w, |y, row| {
                for (x, o) in row.iter_mut().enumerate() {
                    let (i, k) = spot(*w, *h, x as f32 / 2.0 - 0.25, y as f32 / 2.0 - 0.25);
                    *o = [0, 1].map(|c| 2.0 * (0..4).map(|n| f[i[n]][c] * k[n]).sum::<f32>());
                }
            });
        }
        let mut f = slide(a, b, &start);
        smooth(a, b, &mut f);
        flow = Some((f, a.w, a.h));
    }
    flow.map_or_else(Vec::new, |f| f.0.into_iter().map(|v| v.map(|v| v * D as f32)).collect())
}

/// Patches of `P` pixels, `STEP` apart, each slide downhill to where they match best (dense inverse search, Kroeger et al.
/// 2016), compared without their mean, so another light doesn't matter. Pixels take what the patches over them found.
fn slide(a: &Level, b: &Level, start: &[V]) -> Vec<V> {
    const P: usize = 8;
    const STEP: usize = 4;
    const N: f32 = (P * P) as f32;
    let (w, h) = (a.w, a.h);
    let (gw, gh) = (w.div_ceil(STEP), h.div_ceil(STEP));
    let mut best = vec![([0f32; 2], f32::MAX); gw * gh];
    // First from what the smaller picture found around here, then also from what the neighbours found.
    for round in 0..2 {
        let before = best.clone();
        rows(&mut best, gw, |gy, row| {
            for (gx, o) in row.iter_mut().enumerate() {
                let (x0, y0) = ((gx * STEP) as isize - 2, (gy * STEP) as isize - 2);
                let clamp = |x: isize, y: isize| y.clamp(0, h as isize - 1) as usize * w + x.clamp(0, w as isize - 1) as usize;
                let (mut own, mut slope) = ([0f32; P * P], [[0f32; 2]; P * P]);
                for (n, (own, slope)) in own.iter_mut().zip(&mut slope).enumerate() {
                    let c = clamp(x0 + (n % P) as isize, y0 + (n / P) as isize);
                    (*own, *slope) = (a.px[c], a.slope[c]);
                }
                let mean = own.iter().sum::<f32>() / N;
                let tilt: V = std::array::from_fn(|c| slope.iter().map(|s| s[c]).sum::<f32>() / N);
                own.iter_mut().for_each(|v| *v -= mean);
                slope.iter_mut().for_each(|s| *s = [s[0] - tilt[0], s[1] - tilt[1]]);
                let (mut xx, mut xy, mut yy) = (1.0f32, 0f32, 1.0f32);
                for s in &slope {
                    (xx, xy, yy) = (xx + s[0] * s[0], xy + s[0] * s[1], yy + s[1] * s[1]);
                }
                let det = xx * yy - xy * xy;
                // How badly it matches there, and the step that should make it better.
                let look = |v: V| -> (f32, V) {
                    let (x, y) = (x0 as f32 + v[0], y0 as f32 + v[1]);
                    let mut other = [0f32; P * P];
                    if x >= 0.0 && y >= 0.0 && x as usize + P < w && y as usize + P < h {
                        let (ix, iy) = (x as usize, y as usize);
                        let (fx, fy) = (x - ix as f32, y - iy as f32);
                        for (j, out) in other.chunks_exact_mut(P).enumerate() {
                            let (r, s) = (&b.px[(iy + j) * w + ix..][..P + 1], &b.px[(iy + j + 1) * w + ix..][..P + 1]);
                            for i in 0..P {
                                out[i] = (r[i] * (1.0 - fx) + r[i + 1] * fx) * (1.0 - fy) + (s[i] * (1.0 - fx) + s[i + 1] * fx) * fy;
                            }
                        }
                    } else {
                        other.iter_mut().enumerate().for_each(|(n, o)| *o = at(&b.px, w, h, x + (n % P) as f32, y + (n / P) as f32));
                    }
                    let mean = other.iter().sum::<f32>() / N;
                    let (mut sum, mut g) = (0f32, [0f32; 2]);
                    for ((o, p), s) in other.iter().zip(&own).zip(&slope) {
                        let d = o - mean - p;
                        sum += d * d;
                        g = [g[0] + d * s[0], g[1] + d * s[1]];
                    }
                    (sum, [(yy * g[0] - xy * g[1]) / det, (xx * g[1] - xy * g[0]) / det])
                };
                let mut top = if round == 0 { ([0f32; 2], f32::MAX) } else { before[gy * gw + gx] };
                for (x, y) in [(0, 0), (-1, 0), (1, 0), (0, -1), (0, 1), (-2, 0), (2, 0), (0, -2), (0, 2)] {
                    let v = if round == 0 {
                        start[clamp(x0 + 4 + 8 * x, y0 + 4 + 8 * y)]
                    } else {
                        before[(gy as isize + y).clamp(0, gh as isize - 1) as usize * gw + (gx as isize + x).clamp(0, gw as isize - 1) as usize].0
                    };
                    if v != top.0 || top.1 == f32::MAX {
                        let off = look(v).0;
                        if off < top.1 {
                            top = (v, off);
                        }
                    }
                }
                let (mut v, from) = (top.0, top.0);
                for _ in 0..12 {
                    let (off, d) = look(v);
                    if off < top.1 {
                        top = (v, off);
                    } else if off > top.1 * 1.2 {
                        break;
                    }
                    v = [v[0] - d[0], v[1] - d[1]];
                    if d[0].abs().max(d[1].abs()) < 0.02 || (v[0] - from[0]).hypot(v[1] - from[1]) > P as f32 {
                        break;
                    }
                }
                *o = top;
            }
        });
    }
    let mut out = vec![[0f32; 2]; w * h];
    rows(&mut out, w, |y, row| {
        for (x, o) in row.iter_mut().enumerate() {
            let (mut sum, mut all) = ([0f32; 2], 0f32);
            let (gx, gy) = ((x + 2) / STEP, (y + 2) / STEP);
            for gy in gy.saturating_sub(1)..=gy.min(gh - 1) {
                for gx in gx.saturating_sub(1)..=gx.min(gw - 1) {
                    let v = best[gy * gw + gx].0;
                    let much = 1.0 / (at(&b.px, w, h, x as f32 + v[0], y as f32 + v[1]) - a.px[y * w + x]).abs().max(1.0);
                    sum = [sum[0] + v[0] * much, sum[1] + v[1] * much];
                    all += much;
                }
            }
            *o = sum.map(|s| s / all);
        }
    });
    out
}

/// The whole field at once (after Brox et al. 2004): brightness and slopes should match, neighbours should move alike, and
/// neither has to where that costs too much. Solved by going over it again and again, every other pixel at a time.
fn smooth(a: &Level, b: &Level, flow: &mut [V]) {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    const BEND: f32 = 20.0;
    const BRIGHT: f32 = 5.0;
    const SLOPE: f32 = 10.0;
    const E: f32 = 1e-6;
    const Z: f32 = 0.01;
    // Both parts of a movement in one number, so rows can be worked on side by side.
    let put = |v: V| (v[0].to_bits() as u64) << 32 | v[1].to_bits() as u64;
    let get = |a: &AtomicU64| {
        let v = a.load(Relaxed);
        [f32::from_bits((v >> 32) as u32), f32::from_bits(v as u32)]
    };
    let (w, h) = (a.w, a.h);
    let mut moved = vec![0f32; w * h];
    rows(&mut moved, w, |y, row| {
        for (x, o) in row.iter_mut().enumerate() {
            let v = flow[y * w + x];
            *o = at(&b.px, w, h, x as f32 + v[0], y as f32 + v[1]);
        }
    });
    let there = Level::new(moved, w, h);
    let mean = |i: usize| [(there.slope[i][0] + a.slope[i][0]) / 2.0, (there.slope[i][1] + a.slope[i][1]) / 2.0];
    // What's added to the flow.
    let more: Vec<AtomicU64> = (0..w * h).map(|_| AtomicU64::new(0)).collect();
    // For each pixel: its two equations, and how stiffly it's tied to the next ones.
    let mut eq = vec![[0f32; 6]; w * h];
    for _ in 0..2 {
        rows(&mut eq, w, |y, row| {
            for (x, o) in row.iter_mut().enumerate() {
                let i = y * w + x;
                let (left, right, up, down) = (y * w + x.saturating_sub(1), y * w + (x + 1).min(w - 1), y.saturating_sub(1) * w + x, (y + 1).min(h - 1) * w + x);
                let ([px, py], [l, r, u, d]) = (mean(i), [left, right, up, down].map(mean));
                let (pxx, pxy, pyy) = ((r[0] - l[0]) / 2.0, (d[0] - u[0]) / 2.0, (d[1] - u[1]) / 2.0);
                let (pz, pxz, pyz) = (there.px[i] - a.px[i], there.slope[i][0] - a.slope[i][0], there.slope[i][1] - a.slope[i][1]);
                let [u, v] = get(&more[i]);
                let n = px * px + py * py + Z;
                let off = pz + px * u + py * v;
                let k = BRIGHT / 2.0 / (off * off / n + E).sqrt() / n;
                let (nx, ny) = (pxx * pxx + pxy * pxy + Z, pxy * pxy + pyy * pyy + Z);
                let (ox, oy) = (pxz + pxx * u + pxy * v, pyz + pxy * u + pyy * v);
                let g = SLOPE / 2.0 / (ox * ox / nx + oy * oy / ny + E).sqrt();
                let (gx, gy) = (g / nx, g / ny);
                let all = |i: usize| {
                    let m = get(&more[i]);
                    [flow[i][0] + m[0], flow[i][1] + m[1]]
                };
                let (c, r, d) = (all(i), all(right), all(down));
                let bend = (r[0] - c[0]).powi(2) + (r[1] - c[1]).powi(2) + (d[0] - c[0]).powi(2) + (d[1] - c[1]).powi(2);
                *o = [
                    Z + k * px * px + gx * pxx * pxx + gy * pxy * pxy,
                    k * px * py + gx * pxx * pxy + gy * pxy * pyy,
                    Z + k * py * py + gx * pxy * pxy + gy * pyy * pyy,
                    -(k * px * pz + gx * pxx * pxz + gy * pxy * pyz),
                    -(k * py * pz + gx * pxy * pxz + gy * pyy * pyz),
                    BEND / 2.0 / (bend + E).sqrt(),
                ];
            }
        });
        for pass in 0..6 {
            let line = |y: usize| {
                for x in ((y + pass) % 2..w).step_by(2) {
                    let i = y * w + x;
                    let [a11, a12, a22, b1, b2, c] = eq[i];
                    let (mut all, mut sum) = (0f32, [0f32; 2]);
                    let mut near = |j: usize, k: f32| {
                        let m = get(&more[j]);
                        all += k;
                        sum = [sum[0] + k * (flow[j][0] + m[0] - flow[i][0]), sum[1] + k * (flow[j][1] + m[1] - flow[i][1])];
                    };
                    if x + 1 < w {
                        near(i + 1, c);
                    }
                    if y + 1 < h {
                        near(i + w, c);
                    }
                    if x > 0 {
                        near(i - 1, eq[i - 1][5]);
                    }
                    if y > 0 {
                        near(i - w, eq[i - w][5]);
                    }
                    let [u, v] = get(&more[i]);
                    let u = u + 1.6 * ((b1 + sum[0] - a12 * v) / (a11 + all) - u);
                    let v = v + 1.6 * ((b2 + sum[1] - a12 * u) / (a22 + all) - v);
                    more[i].store(put([u, v]), Relaxed);
                }
            };
            if w * h < 20_000 {
                (0..h).for_each(line);
            } else {
                par_chunks(&mut vec![(); h], 1, |y, _| line(y));
            }
        }
    }
    flow.iter_mut().zip(&more).for_each(|(f, m)| {
        let m = get(m);
        *f = [f[0] + m[0], f[1] + m[1]];
    });
}

/// What has no match goes along with the sure movement around it, in one piece: it fades there instead of tearing.
fn calm(to: &[V], sure: &[f32], w: usize, h: usize) -> Vec<V> {
    /// So little sureness that what's around has as much to say.
    const LITTLE: f32 = 5e-4;
    // Weighted sums over bigger and bigger squares.
    let mut all = vec![(to.iter().zip(sure).map(|(v, s)| [v[0] * s * s, v[1] * s * s, s * s]).collect::<Vec<[f32; 3]>>(), w, h)];
    while let Some((from, w, h)) = all.last().filter(|l| l.1.max(l.2) > 1) {
        let (sw, sh) = (w.div_ceil(2), h.div_ceil(2));
        let mut small = vec![[0f32; 3]; sw * sh];
        for (i, o) in from.iter().enumerate() {
            let s = &mut small[i / w / 2 * sw + i % w / 2];
            (0..3).for_each(|c| s[c] += o[c] / 4.0);
        }
        all.push((small, sw, sh));
    }
    let (mut last, mut lw, mut lh) = (vec![[0f32; 3]], 1, 1);
    for (from, w, h) in all.into_iter().rev() {
        let mut out = vec![[0f32; 3]; w * h];
        rows(&mut out, w, |y, row| {
            for (x, o) in row.iter_mut().enumerate() {
                let (v, p) = (look(&last, lw, lh, x as f32 / 2.0 - 0.25, y as f32 / 2.0 - 0.25), from[y * w + x]);
                // The whole picture's mean has nothing around it.
                let little = if w * h == 1 { 1e-12 } else { LITTLE };
                *o = [(p[0] + v[0] * little) / (p[2] + little), (p[1] + v[1] * little) / (p[2] + little), 0.0];
            }
        });
        (last, lw, lh) = (out, w, h);
    }
    last.into_iter().map(|v| [v[0], v[1]]).collect()
}

/// Between pixels, whose centres are whole numbers here, without blurring (Catmull-Rom).
fn sharp<T: Look>(img: &T, x: f32, y: f32) -> [f32; 4] {
    let (w, h) = img.size();
    let (w, h) = (w as i32, h as i32);
    let (x, y) = (x.clamp(0.0, (w - 1) as f32), y.clamp(0.0, (h - 1) as f32));
    let (x0, y0) = (x as i32, y as i32);
    let k = |t: f32| [((-0.5 * t + 1.0) * t - 0.5) * t, (1.5 * t - 2.5) * t * t + 1.0, ((-1.5 * t + 2.0) * t + 0.5) * t, (0.5 * t - 0.5) * t * t];
    let (kx, ky) = (k(x - x0 as f32), k(y - y0 as f32));
    // Whole pixels, as where nothing moves.
    if kx[1] > 0.9999 && ky[1] > 0.9999 {
        return img.px((y0 * w + x0) as usize);
    }
    let mut sum = [0f32; 4];
    let inside = x0 >= 1 && x0 + 2 < w;
    for (j, ky) in ky.iter().enumerate() {
        let row = ((y0 + j as i32 - 1).clamp(0, h - 1) * w) as usize;
        let four: [[f32; 4]; 4] = if inside { std::array::from_fn(|i| img.px(row + x0 as usize - 1 + i)) } else { std::array::from_fn(|i| img.px(row + (x0 + i as i32 - 1).clamp(0, w - 1) as usize)) };
        for (p, kx) in four.iter().zip(kx) {
            (0..4).for_each(|c| sum[c] += p[c] * kx * ky);
        }
    }
    sum
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::smart::tests::walker;

    fn off(a: &Img, b: &Img) -> f32 {
        a.px.iter().zip(&b.px).map(|(a, b)| (0..3).map(|c| (a[c] - b[c]).powi(2)).sum::<f32>()).sum::<f32>() / (a.px.len() * 3) as f32
    }

    /// Peak signal to noise in dB: 6 more is half the error.
    fn like(a: &Img, b: &Img) -> f32 {
        -10.0 * off(a, b).max(1e-9).log10()
    }

    /// A picture of soft spots, turned and zoomed by `t`, with a disc of others crossing it.
    fn scene(w: usize, h: usize, t: f32) -> Img {
        let spots = |x: f32, y: f32, seed: u32| {
            let cell = |x: f32, y: f32| crate::comp::noise((x + 900.0) as u32, (y + 900.0) as u32, seed);
            let (fx, fy) = ((x + 900.0).fract(), (y + 900.0).fract());
            let ease = |f: f32| f * f * (3.0 - 2.0 * f);
            let line = |y: f32| cell(x, y) + (cell(x + 1.0, y) - cell(x, y)) * ease(fx);
            0.5 + 0.4 * (line(y) + (line(y + 1.0) - line(y)) * ease(fy))
        };
        let mut out = Img::new(w, h);
        let (s, c) = (0.004 * t).sin_cos();
        par_rows(&mut out.px, w, |y, row| {
            for (x, p) in row.iter_mut().enumerate() {
                let (x, y) = (x as f32 - w as f32 / 2.0, y as f32 - h as f32 / 2.0);
                let z = 1.0 - 0.004 * t;
                let (bx, by) = ((x * c - y * s) * z, (x * s + y * c) * z);
                let (dx, dy) = (x + 90.0 - 5.0 * t, y - 3.0 * t);
                *p = if dx.hypot(dy) < 60.0 { [spots(dx / 9.0, dy / 9.0, 5), 0.2, 0.3, 1.0] } else { [0.3, spots(bx / 11.0, by / 11.0, 1), spots(bx / 23.0, by / 23.0, 2), 1.0] };
            }
        });
        out
    }

    /// Frames in between are close to the true ones, much closer than fading.
    #[test]
    fn frames_in_between_are_like_the_true_ones() {
        let (w, h) = (640, 360);
        let person = |t: f32| Img::from_rgba(&walker(w, h, t as usize, 3.0).0, w, h);
        let all: [(&str, &dyn Fn(f32) -> Img, f32); 2] = [("person", &person, 7.0), ("disc", &|t| scene(w, h, t), 8.0)];
        for (name, f, better) in all {
            for (gap, n) in [(2.0, 1.0), (4.0, 1.0), (4.0, 2.0), (4.0, 3.0)] {
                let (a, b, true_one, k) = (f(16.0), f(16.0 + gap), f(16.0 + n), n / gap);
                let [flow, fade] = [Fill::Flow, Fill::Blend].map(|fill| like(&between(&a, &b, k, fill), &true_one));
                println!("{name}, {n} of {gap}: flow {flow:.1} dB, fade {fade:.1} dB");
                assert!(flow > fade + better, "{name}, {n} of {gap}: {flow} against {fade}");
            }
        }
    }

    /// A cut isn't something moving, what doesn't move stays as it is, and any size will do.
    #[test]
    fn cuts_and_odd_pictures_are_safe() {
        let (a, b) = (scene(320, 180, 0.0), Img::from_rgba(&walker(320, 180, 3, 0.0).0, 320, 180));
        assert!(between(&a, &b, 0.4, Fill::Flow) == a && between(&a, &b, 0.6, Fill::Flow) == b);
        assert!(between(&a, &a, 0.5, Fill::Flow) == a);
        for (w, h) in [(1, 1), (2, 1), (1, 9), (17, 3), (129, 101)] {
            let (a, b) = (scene(w, h, 0.0), scene(w, h, 1.0));
            assert!(between(&a, &b, 0.3, Fill::Flow).px.iter().all(|p| p[3] == 1.0), "{w}x{h}: all of it is made");
            for (a, b) in [(Img::new(w, h), Img::new(w, h)), (scene(w, h, 0.0), scene(w, h, 1.0))] {
                assert!(between(&a, &b, 0.3, Fill::Flow).px.iter().flatten().all(|v| v.is_finite()));
            }
        }
    }

    /// `FILM=<folder of <n>.rgba frames, 1920x1080> cargo test flow_on_film -- --ignored --nocapture`: frames of real film
    /// made again from those around them, written beside them.
    #[test]
    #[ignore]
    fn flow_on_film() {
        let Ok(dir) = std::env::var("FILM") else { return };
        let (w, h) = (1920, 1080);
        let get = |n: usize| std::fs::read(format!("{dir}/{n}.rgba")).ok().map(|rgba| Frame { width: w, height: h, rgba, on_gpu: false });
        let fills: &[Fill] = if std::env::var("AI").is_ok() { &[Fill::Ai] } else { &[Fill::Blend, Fill::Flow] };
        for start in (0..400).step_by(20) {
            for gap in [2, 4] {
                let (Some(a), Some(b), Some(m)) = (get(start), get(start + gap), get(start + gap / 2)) else { continue };
                let m = Img::from_rgba(&m.rgba, w, h);
                for fill in fills {
                    let t = std::time::Instant::now();
                    let made = between(&a, &b, 0.5, *fill);
                    let ms = t.elapsed().as_millis();
                    println!("{start}+{gap} {fill:?}: {:.2} dB, {ms} ms", like(&made, &m));
                    std::fs::write(format!("{dir}/{start}-{gap}-{fill:?}.raw"), made.to_rgba()).unwrap();
                }
            }
        }
    }

    /// Someone sitting a bit further along after the cut slides there, and what's behind them stays: no two of them, faded.
    #[test]
    fn a_smooth_cut_moves_what_both_shots_show() {
        let (w, h) = (640, 360);
        let person = |t: usize| Img::from_rgba(&walker(w, h, t, 3.0).0, w, h);
        for (fast, better) in [(false, 9.0), (true, 7.0)] {
            for (jump, k, middle) in [(8, 0.5, 4), (12, 0.25, 3), (12, 0.75, 9)] {
                let (a, b, truth) = (person(16), person(16 + jump), person(16 + middle));
                let (morph, fade) = (like(&morph(&a, &b, k, fast), &truth), like(&mix(&a, &b, k), &truth));
                println!("jump of {jump}, at {k}, fast {fast}: {morph:.1} dB, fade {fade:.1} dB");
                assert!(morph > fade + better, "{jump} at {k}, fast {fast}: {morph} against {fade}");
            }
        }
        // Two shots with nothing in common just fade.
        let (a, b) = (scene(w, h, 0.0), Img { w, h, px: vec![[0.9, 0.1, 0.1, 1.0]; w * h] });
        assert!(like(&morph(&a, &b, 0.5, false), &mix(&a, &b, 0.5)) > 17.0);
        assert!(morph(&a, &b, 0.01, false).px.iter().zip(&a.px).all(|(p, q)| (0..3).all(|c| (p[c] - q[c]).abs() < 0.3)));
    }

    /// `cargo test --release flow_speed -- --ignored --nocapture`: a 1080p clip at a quarter of its speed, from file to picture.
    #[test]
    #[ignore]
    fn flow_speed() {
        use crate::comp::Comp;
        use crate::mf::{self, EncodeSettings, Encoder};
        use crate::player::{Layer, Reels, Seg, Stack};
        use crate::timeline::SEC;
        let (w, h, frame) = (1920, 1080, SEC / 30);
        let path = std::env::temp_dir().join("rustcut-test").join("flow-speed.mp4");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        mf::init_thread().unwrap();
        let enc = Encoder::create(&path, None, &EncodeSettings { width: 1920, height: 1080, fps: (30, 1), bitrate: 30_000_000, hevc: false, audio: false, ..Default::default() }).unwrap();
        for n in 0..20 {
            enc.write(enc.video, &mf::sample_from_bytes(&crate::comp::rgba_to_nv12(&walker(w, h, n, 4.0).0, w, h)).unwrap(), n as i64 * frame, frame).unwrap();
        }
        enc.finish().unwrap();
        for fill in [Fill::Nearest, Fill::Blend, Fill::Flow] {
            let mut c = Comp::new();
            let (id, src) = (c.stretch(0.25, fill), c.nodes[0].id);
            c.insert_after(src, id);
            let seg = Seg { path: Some(path.clone()), src_out: 2 * SEC, comp: Some(Arc::new(c)), ..Seg::default() };
            let stack = Stack { size: (1920, 1080), fps: crate::monitor::Fps(30, 1), phase: 0, layers: vec![Layer { seg, ..Layer::default() }] };
            let mut reels = Reels::new(mf::Gpu::new().ok(), 1920);
            (0..4).for_each(|n| drop(stack.show(&mut reels, n * frame, 1).unwrap()));
            let (mut fetch, mut make, mut worst) = (0.0f32, 0.0, 0.0f32);
            for n in 4..60i64 {
                let t = std::time::Instant::now();
                let shots = stack.fetch(&mut reels, n * SEC / 30).unwrap();
                let a = t.elapsed().as_secs_f32() * 1000.0;
                drop(stack.compose(&shots, n * SEC / 30, w, h).to_rgba());
                let all = t.elapsed().as_secs_f32() * 1000.0;
                (fetch, make, worst) = (fetch + a, make + all - a, worst.max(all));
            }
            println!("{fill:?}: {:.1} ms a picture (decoding {:.1}), worst {worst:.1}", (fetch + make) / 56.0, fetch / 56.0);
        }
    }
}
