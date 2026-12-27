//! What the Best model found on two frames, carried to the frames between them along the picture's own movement. Every
//! place is looked up in both, and where they disagree without one of them clearly matching the picture better, the
//! answer is "not sure": there the model has to look at the frame itself.

use crate::comp::par_chunks;
use crate::smart::N;

/// A picture's brightness at full size, half, a quarter ...
pub struct Planes(pub Vec<Plane>);

pub struct Plane {
    pub w: usize,
    pub h: usize,
    pub px: Vec<u8>,
}

impl Planes {
    pub fn of(rgba: &[u8], w: usize, h: usize) -> Self {
        let mut px = vec![0u8; w * h];
        par_chunks(&mut px, w, |y, row| row.iter_mut().zip(rgba[y * w * 4..].chunks_exact(4)).for_each(|(o, p)| *o = ((54 * p[0] as u32 + 183 * p[1] as u32 + 19 * p[2] as u32) >> 8) as u8));
        Self::from_luma(px, w, h)
    }

    pub fn from_luma(px: Vec<u8>, w: usize, h: usize) -> Self {
        let mut all = vec![Plane { w, h, px }];
        while let Some(p) = all.last().filter(|p| p.w.min(p.h) >= 100) {
            let (w, h) = (p.w / 2, p.h / 2);
            let mut px = vec![0u8; w * h];
            par_chunks(&mut px, w, |y, row| {
                let (a, b) = (&p.px[2 * y * p.w..][..2 * w], &p.px[(2 * y + 1) * p.w..][..2 * w]);
                row.iter_mut().zip(a.chunks_exact(2).zip(b.chunks_exact(2))).for_each(|(o, (a, b))| *o = ((a[0] as u32 + a[1] as u32 + b[0] as u32 + b[1] as u32 + 2) / 4) as u8);
            });
            all.push(Plane { w, h, px });
        }
        Self(all)
    }
}

impl Plane {
    /// Between pixels, whose centres are whole numbers here.
    pub fn at(&self, x: f32, y: f32) -> f32 {
        let (x, y) = (x.clamp(0.0, (self.w - 1) as f32), y.clamp(0.0, (self.h - 1) as f32));
        let (x0, y0, fx, fy) = (x as usize, y as usize, x.fract(), y.fract());
        let line = |y: usize| {
            let (a, b) = (self.px[y * self.w + x0] as f32, self.px[y * self.w + (x0 + 1).min(self.w - 1)] as f32);
            a + (b - a) * fx
        };
        let (a, b) = (line(y0), line((y0 + 1).min(self.h - 1)));
        a + (b - a) * fy
    }
}

/// Where the blocks of one picture are in another.
pub struct Motion {
    /// Blocks are this far apart, in pixels of their level.
    step: usize,
    /// Pixels of the whole picture to one of the level.
    scale: f32,
    w: usize,
    h: usize,
    /// How far each moved, in pixels of the level, and how badly it matches there (levels of brightness a pixel).
    pub to: Vec<([f32; 2], f32)>,
}

impl Motion {
    fn block(&self, x: f32, y: f32) -> usize {
        let at = |v: f32, n: usize| ((v / self.scale / self.step as f32) as usize).min(n - 1);
        at(y, self.h) * self.w + at(x, self.w)
    }

    /// For a pixel of the whole picture: how far it moved, and how badly that matches.
    fn at(&self, x: f32, y: f32) -> ([f32; 2], f32) {
        let (v, off) = self.to[self.block(x, y)];
        (v.map(|v| v * self.scale), off)
    }

    /// Rough movement, good to a pixel at a quarter of the size.
    pub fn find(from: &Planes, to: &Planes) -> Self {
        let top = from.0.len() - 1;
        let mut m: Option<Motion> = None;
        for level in (2.min(top)..=top).rev() {
            m = Some(Self::level(from, to, level, 4, 8, m.as_ref(), if level == top { 7 } else { 1 }, None));
        }
        m.unwrap()
    }

    /// The same to a part of a pixel, for the 8x8 blocks where `need` says so (the others stay rough).
    pub fn finer(&self, from: &Planes, to: &Planes, need: &[bool]) -> Self {
        let half = (from.0.len() > 1).then(|| Self::level(from, to, 1, 4, 16, Some(self), 1, Some(need)));
        Self::level(from, to, 0, 8, 16, Some(half.as_ref().unwrap_or(self)), 1, Some(need))
    }

    fn level(from: &Planes, to: &Planes, level: usize, step: usize, side: usize, before: Option<&Motion>, reach: i32, need: Option<&[bool]>) -> Motion {
        let (a, b, scale) = (&from.0[level], &to.0[level], (1 << level) as f32);
        let (w, h) = (a.w.div_ceil(step), a.h.div_ceil(step));
        let (side, exact) = (side.min(a.w).min(a.h), level == 0);
        let mut out = vec![([0f32; 2], 0f32); w * h];
        par_chunks(&mut out, w, |by, row| {
            let corner = |i: usize, n: usize| (i * step + step / 2).saturating_sub(side / 2).min(n - side);
            let y = corner(by, a.h);
            for (bx, o) in row.iter_mut().enumerate() {
                let x = corner(bx, a.w);
                let (cx, cy) = ((bx * step + step / 2) as f32 * scale, (by * step + step / 2) as f32 * scale);
                let parent = |dx: i32, dy: i32| {
                    let Some(p) = before else { return [0i32; 2] };
                    let far = p.step as f32 * p.scale;
                    p.at((cx + dx as f32 * far).max(0.0), (cy + dy as f32 * far).max(0.0)).0.map(|v| (v / scale).round() as i32)
                };
                let start = parent(0, 0);
                if need.is_some_and(|n| !n[Self::wanted(cx, cy, from.0[0].w, from.0[0].h)]) {
                    *o = (start.map(|v| v as f32), 0.0);
                    continue;
                }
                // How badly the block matches `v` away; smooth movement is likelier. Worse than `most` is as good as MAX.
                let cost = |v: [i32; 2], most: u32| -> u32 {
                    let (tx, ty) = (x as i32 + v[0], y as i32 + v[1]);
                    if tx < 0 || ty < 0 || tx as usize + side > b.w || ty as usize + side > b.h {
                        return u32::MAX;
                    }
                    let mut sum = ((v[0] - start[0]).abs() + (v[1] - start[1]).abs()) as u32 * (side * side) as u32 / 48;
                    for r in 0..side {
                        if r % 4 == 0 && sum >= most {
                            return u32::MAX;
                        }
                        let (p, q) = (&a.px[(y + r) * a.w + x..][..side], &b.px[(ty as usize + r) * b.w + tx as usize..][..side]);
                        sum += p.iter().zip(q).map(|(p, q)| p.abs_diff(*q) as u32).sum::<u32>();
                    }
                    sum
                };
                let mut best = (u32::MAX, start);
                let check = |v: [i32; 2], best: &mut (u32, [i32; 2])| {
                    let c = if v == best.1 && best.0 < u32::MAX { u32::MAX } else { cost(v, best.0) };
                    if c < best.0 {
                        *best = (c, v);
                    }
                };
                if before.is_none() {
                    (-reach..=reach).for_each(|dy| (-reach..=reach).for_each(|dx| check([dx, dy], &mut best)));
                } else {
                    check([0, 0], &mut best);
                    (-1..=1).for_each(|dy| (-1..=1).for_each(|dx| check(parent(dx, dy), &mut best)));
                    for _ in 0..2 {
                        let at = best.1;
                        (-reach..=reach).for_each(|dy| (-reach..=reach).for_each(|dx| check([at[0] + dx, at[1] + dy], &mut best)));
                        if best.1 == at {
                            break;
                        }
                    }
                }
                let v = best.1;
                let mut fine = v.map(|v| v as f32);
                if exact && best.0 < u32::MAX {
                    // The lowest point of the curve through this and its neighbours.
                    for k in 0..2 {
                        let side = |d: i32| cost(if k == 0 { [v[0] + d, v[1]] } else { [v[0], v[1] + d] }, u32::MAX);
                        let (l, c, r) = (side(-1), best.0 as f32, side(1));
                        if l < u32::MAX && r < u32::MAX {
                            let bend = l as f32 + r as f32 - 2.0 * c;
                            if bend > 0.0 {
                                fine[k] += ((l as f32 - r as f32) / (2.0 * bend)).clamp(-0.5, 0.5);
                            }
                        }
                    }
                }
                *o = (fine, if best.0 == u32::MAX { 255.0 } else { best.0 as f32 / (side * side) as f32 });
            }
        });
        Motion { step, scale, w, h, to: out }
    }

    /// Which entry of `need` a pixel belongs to.
    fn wanted(x: f32, y: f32, w: usize, h: usize) -> usize {
        (y as usize / 8).min(h.div_ceil(8) - 1) * w.div_ceil(8) + (x as usize / 8).min(w.div_ceil(8) - 1)
    }
}

/// How much a match counts that's `off` by this many levels.
fn trust(off: f32) -> f32 {
    1.0 / ((off + 1.5) * (off + 1.5))
}

/// Badly matched: brightness this far off, a pixel.
pub const BAD: f32 = 14.0;

/// The certainties (`N`×`N`) of a `w`×`h` picture between two others. `near`: each one's movement, its certainties and how
/// near it is (0..1). False: the model should look at this one itself.
pub fn mask(near: [(&Motion, &[f32], f32); 2], w: usize, h: usize) -> (Vec<f32>, bool) {
    let mut out = vec![(0f32, false, false); N * N];
    par_chunks(&mut out, N, |cy, row| {
        for (cx, o) in row.iter_mut().enumerate() {
            let p = [(cx as f32 + 0.5) / N as f32, (cy as f32 + 0.5) / N as f32];
            let found = near.map(|(m, sure, _)| {
                let (v, off) = m.at(p[0] * w as f32, p[1] * h as f32);
                let at = |p: f32, v: f32, n: usize| ((p + v / n as f32) * N as f32 - 0.5).clamp(0.0, (N - 1) as f32);
                let (x, y) = (at(p[0], v[0], w), at(p[1], v[1], h));
                let get = |x: usize, y: usize| sure[y.min(N - 1) * N + x.min(N - 1)];
                let line = |y: usize| get(x as usize, y) + (get(x as usize + 1, y) - get(x as usize, y)) * x.fract();
                (line(y as usize) + (line(y as usize + 1) - line(y as usize)) * y.fract(), off)
            });
            let [(a, ao), (b, bo)] = found;
            let (wa, wb) = (trust(ao) * near[0].2, trust(bo) * near[1].2);
            let v = (a * wa + b * wb) / (wa + wb);
            let (good, poor) = (ao.min(bo), ao.max(bo));
            let apart = (a > 0.0) != (b > 0.0) && (a - b).abs() > 3.0;
            *o = (v, apart && (good > 0.6 * poor || good > BAD) || good > BAD && v.abs() < 3.0, good > BAD && v > 0.0);
        }
    });
    // Along the outline some doubt is nothing: the fine edges are looked for wider than that.
    let doubt: Vec<bool> = out.iter().map(|o| o.1).collect();
    // A flash, a cut or something in front: the object itself isn't in this picture as it is in the others.
    let lost: Vec<bool> = out.iter().map(|o| o.2).collect();
    let sure = widest(&doubt, w, h) < DOUBT && widest(&lost, w, h) < 2.0 * DOUBT;
    (out.into_iter().map(|o| o.0).collect(), sure)
}

/// How wide a square (in picture heights) fits into the marked cells.
fn widest(marked: &[bool], w: usize, h: usize) -> f32 {
    // By how far the marked cells go on to the left and up, each step as long as a cell is that way.
    let (dx, dy) = (w as f32 / h as f32 / N as f32, 1.0 / N as f32);
    let mut up = vec![0f32; N];
    let mut most = 0f32;
    for row in marked.chunks_exact(N) {
        up.iter_mut().zip(row).for_each(|(u, m)| *u = if *m { *u + dy } else { 0.0 });
        for x in 0..N {
            let mut low = f32::MAX;
            for (n, u) in up[..=x].iter().rev().enumerate() {
                low = low.min(*u);
                if low <= most {
                    break;
                }
                most = most.max(low.min((n + 1) as f32 * dx));
            }
        }
    }
    most
}

/// Doubt this wide (in picture heights) is too much.
const DOUBT: f32 = 0.036;

/// How much of each pixel belongs to the object, in the square of `side` pixels at `x0`, `y0`, looked up in the frames
/// before and after. `near`: each one's brightness, how it moved, what was found there, and how near it is. None: they
/// don't say.
pub fn edges(here: &Planes, near: [(&Planes, &Motion, &[u8], f32); 2], known: &[u8], unknown: u8, [x0, y0, side]: [usize; 3]) -> Option<Vec<f32>> {
    let p = &here.0[0];
    let (w, h) = (p.w, p.h);
    let mut out = vec![0f32; side * side];
    let (bad, all) = (std::sync::atomic::AtomicUsize::new(0), std::sync::atomic::AtomicUsize::new(0));
    const B: usize = 8;
    par_chunks(&mut out, side * B, |by, rows| {
        let (mut wrong, mut sum) = (0, 0);
        for bx in 0..side / B {
            let (x, y) = (x0 + bx * B, y0 + by * B);
            let inside = |i: usize| (x + i % B < w && y + i / B < h).then(|| (y + i / B) * w + x + i % B);
            if !(0..B * B).any(|i| inside(i).is_some_and(|i| known[i] == unknown)) {
                continue;
            }
            // For each pixel, the best match in either frame among the movements of the blocks around it.
            let mut best = [[(f32::MAX, [0f32; 2]); B * B]; 2];
            for (k, (there, motion, _, _)) in near.iter().enumerate() {
                let mut tried: [[f32; 2]; 5] = [[f32::MAX; 2]; 5];
                for (n, (dx, dy)) in [(0, 0), (-1, 0), (1, 0), (0, -1), (0, 1)].into_iter().enumerate() {
                    let at = |v: usize, d: i32, n: usize| ((v + B / 2) as i32 + d * B as i32).clamp(0, n as i32 - 1) as f32;
                    let v = motion.at(at(x, dx, w), at(y, dy, h)).0;
                    if tried[..n].iter().any(|t| (t[0] - v[0]).abs() + (t[1] - v[1]).abs() < 0.12) {
                        continue;
                    }
                    tried[n] = v;
                    const R: usize = B + 2;
                    let mut off = [0f32; R * R];
                    for (i, o) in off.iter_mut().enumerate() {
                        let (px, py) = ((x + i % R).saturating_sub(1).min(w - 1), (y + i / R).saturating_sub(1).min(h - 1));
                        *o = (there.0[0].at(px as f32 + v[0], py as f32 + v[1]) - p.px[py * w + px] as f32).abs();
                    }
                    for (i, b) in best[k].iter_mut().enumerate() {
                        let c = (i / B) * R + i % B;
                        let sum = (0..3).map(|r| off[c + r * R] + off[c + r * R + 1] + off[c + r * R + 2]).sum::<f32>() / 9.0;
                        if sum < b.0 {
                            *b = (sum, v);
                        }
                    }
                }
            }
            for i in 0..B * B {
                if inside(i).is_none_or(|j| known[j] != unknown) {
                    continue;
                }
                let (px, py) = ((x + i % B) as f32, (y + i / B) as f32);
                let [a, b] = [0, 1].map(|k| {
                    let (off, v) = best[k][i];
                    (sharp(near[k].2, w, h, px + v[0], py + v[1]), off)
                });
                let (wa, wb) = (trust(a.1) * near[0].3, trust(b.1) * near[1].3);
                rows[(i / B) * side + bx * B + i % B] = (a.0 * wa + b.0 * wb) / (wa + wb) / 255.0;
                let (good, poor) = (a.1.min(b.1), a.1.max(b.1));
                sum += 1;
                wrong += (good > BAD || (a.0 - b.0).abs() > 77.0 && good > 0.5 * poor - 1.0) as usize;
            }
        }
        bad.fetch_add(wrong, std::sync::atomic::Ordering::Relaxed);
        all.fetch_add(sum, std::sync::atomic::Ordering::Relaxed);
    });
    (bad.into_inner() * WORST <= all.into_inner()).then_some(out)
}

/// One pixel in this many may be doubtful.
const WORST: usize = 12;

/// Between pixels, without blurring (Catmull-Rom).
fn sharp(v: &[u8], w: usize, h: usize, x: f32, y: f32) -> f32 {
    let (x, y) = (x.clamp(0.0, (w - 1) as f32), y.clamp(0.0, (h - 1) as f32));
    let (x0, y0) = (x as i32, y as i32);
    let k = |t: f32| [((-0.5 * t + 1.0) * t - 0.5) * t, (1.5 * t - 2.5) * t * t + 1.0, ((-1.5 * t + 2.0) * t + 0.5) * t, (0.5 * t - 0.5) * t * t];
    let (kx, ky) = (k(x.fract()), k(y.fract()));
    let mut sum = 0.0;
    for (j, ky) in ky.iter().enumerate() {
        let row = (y0 + j as i32 - 1).clamp(0, h as i32 - 1) as usize * w;
        sum += ky * kx.iter().enumerate().map(|(i, kx)| kx * v[row + (x0 + i as i32 - 1).clamp(0, w as i32 - 1) as usize] as f32).sum::<f32>();
    }
    sum.clamp(0.0, 255.0)
}

/// The 8x8 blocks with anything unknown in them, and those beside them, for `Motion::finer`.
pub fn blocks(known: &[u8], unknown: u8, w: usize, h: usize) -> Vec<bool> {
    let (bw, bh) = (w.div_ceil(8), h.div_ceil(8));
    let mut has = vec![false; bw * bh];
    par_chunks(&mut has, bw, |by, row| {
        for y in by * 8..(by * 8 + 8).min(h) {
            known[y * w..(y + 1) * w].chunks(8).zip(row.iter_mut()).for_each(|(c, o)| *o |= c.contains(&unknown));
        }
    });
    let mut out = vec![false; bw * bh];
    par_chunks(&mut out, bw, |y, row| {
        for (x, o) in row.iter_mut().enumerate() {
            *o = (y.saturating_sub(1)..(y + 2).min(bh)).any(|y| has[y * bw + x.saturating_sub(1)..y * bw + (x + 2).min(bw)].contains(&true));
        }
    });
    out
}

/// A frame on its way through the tracker.
pub struct Shot {
    pub t: i64,
    /// The times that count as this frame's.
    pub span: (i64, i64),
    pub rgba: Vec<u8>,
    pub planes: Option<Planes>,
    /// Strokes on it.
    pub points: Vec<([f32; 2], bool)>,
}

/// The certainties of the frames `mids` between two known ones. `look` asks the model, where these two don't say enough.
pub fn between<E>(a: (&Shot, &[f32]), mids: &[std::sync::Arc<Shot>], b: (&Shot, &[f32]), size: [usize; 2], look: &mut dyn FnMut(&Shot) -> Result<Vec<f32>, E>) -> Result<Vec<Vec<f32>>, E> {
    let n = mids.len();
    let mut found: Vec<Vec<f32>> = vec![Vec::new(); n];
    // The one in the middle first: it's the hardest.
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by_key(|&i| (2 * i + 1).abs_diff(n));
    let sure = order.into_iter().all(|i| {
        let q = (i + 1) as f32 / (n + 1) as f32;
        let (Some(here), Some(pa), Some(pb)) = (&mids[i].planes, &a.0.planes, &b.0.planes) else { return false };
        let (v, sure) = mask([(&Motion::find(here, pa), a.1, 1.0 - q), (&Motion::find(here, pb), b.1, q)], size[0], size[1]);
        found[i] = v;
        sure
    });
    if sure {
        return Ok(found);
    }
    let half = n / 2;
    let v = look(&mids[half])?;
    let mut all = between(a, &mids[..half], (&mids[half], &v), size, look)?;
    let after = between((&mids[half], &v), &mids[half + 1..], b, size, look)?;
    all.push(v);
    all.extend(after);
    Ok(all)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::matte::{TILE, regions, shrink, tiles};
    use crate::smart::tests::walker;

    const W: usize = 1920;
    const H: usize = 1080;

    fn frame(f: usize, pan: f32) -> (Planes, Vec<f32>, Vec<f32>) {
        let (px, alpha) = walker(W, H, f, pan);
        let sure = shrink(|i| alpha[i], W, H, N, N).iter().map(|a| (a - 0.5) * 14.0).collect();
        (Planes::of(&px, W, H), alpha, sure)
    }

    /// What two frames say about the ones between: the outline, and edges several times nearer than those of the frame before.
    #[test]
    fn frames_between_two_known_ones_are_found() {
        for pan in [0.0, 6.0] {
            let [a, m, b] = [16, 17, 18].map(|f| frame(f, pan));
            let (ma, mb) = (Motion::find(&m.0, &a.0), Motion::find(&m.0, &b.0));
            let (found, sure) = mask([(&ma, &a.2, 0.5), (&mb, &b.2, 0.5)], W, H);
            let wrong: Vec<bool> = found.iter().zip(&m.2).map(|(v, t)| (*v > 0.0) != (*t > 0.0)).collect();
            assert!(sure && widest(&wrong, W, H) < DOUBT, "camera {pan}: {}", widest(&wrong, W, H));

            let known = regions(&m.2, W, H);
            let unknown = known.iter().find(|k| ![0, 255].contains(*k)).copied().unwrap();
            let need = blocks(&known, unknown, W, H);
            let (fa, fb) = (ma.finer(&m.0, &a.0, &need), mb.finer(&m.0, &b.0, &need));
            let [pa, pb] = [&a.1, &b.1].map(|v| v.iter().map(|v| (v * 255.0).round() as u8).collect::<Vec<_>>());
            let (mut off, mut still, mut sum) = (0.0, 0.0, 0.0);
            let squares = tiles(&known, W, H);
            let mut carried = 0;
            for &(x0, y0) in &squares {
                let Some(v) = edges(&m.0, [(&a.0, &fa, &pa, 0.5), (&b.0, &fb, &pb, 0.5)], &known, unknown, [x0, y0, TILE]) else { continue };
                carried += 1;
                for (i, v) in v.iter().enumerate() {
                    let j = (y0 + i / TILE) * W + x0 + i % TILE;
                    if y0 + i / TILE < H && x0 + i % TILE < W && known[j] == unknown {
                        off += (v - m.1[j]).abs();
                        still += (a.1[j] - m.1[j]).abs();
                        sum += m.1[j];
                    }
                }
            }
            assert!(carried * 2 > squares.len(), "camera {pan}: {carried} of {} squares", squares.len());
            assert!(off < still * 0.25, "camera {pan}: off by {:.3}, not moved {:.3}", off / sum, still / sum);
            // Another picture says nothing, and that's noticed.
            let other = Planes::of(&(0..W * H).flat_map(|i| [(crate::comp::noise((i % W) as u32 / 5, (i / W) as u32 / 5, 77) * 255.0) as u8; 4]).collect::<Vec<_>>(), W, H);
            let (ma, mb) = (Motion::find(&other, &a.0), Motion::find(&other, &b.0));
            assert!(!mask([(&ma, &a.2, 0.5), (&mb, &b.2, 0.5)], W, H).1);
        }
    }
}
