//! Pictures between two frames, for slow motion and Smooth Cut. The movement between both is found for the whole picture at
//! once (every place looks for its match, and neighbours have to agree on a price), then carried to the moment wanted, where
//! both frames are moved to it and mixed. What only one of them shows, because something moved over it, comes from that one.
//! Everything is weighed, nothing decided pixel by pixel: where it goes wrong the picture gets soft, not torn.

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
const B: usize = 4;
/// It's carried to the moment wanted in squares of this many.
const D: usize = 2;
/// How far the first search goes each way, in pixels of the small pictures it looks at (about a fifteenth of the height).
const R: usize = 20;
const SIDE: usize = 2 * R + 1;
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
    (fill == Fill::Ai).then(|| crate::enhance::between(a, b, k)).flatten().unwrap_or_else(|| flow.at(a, b, k))
}

/// The picture `k` of the way from the end of one shot to the start of another (Smooth Cut): what's in both moves from its
/// place in the one to that in the other, the rest fades. `fast`: the movement is looked for on pictures half as big.
pub fn morph(a: &Img, b: &Img, k: f32, fast: bool) -> Img {
    find(a, b, if fast { 2 } else { 1 }).at(a, b, k)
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
        let cells = search(&a, &b);
        let off = |c: &[(V, f32)]| c.iter().filter(|c| c.1 > BAD).count();
        let cut = (off(&cells[0]) + off(&cells[1])) * 5 > (cells[0].len() + cells[1].len()) * 3;
        let to = [(&a, &cells[0]), (&b, &cells[1])].map(|(p, c)| spread(&p.0[0], c));
        let (dw, dh) = (w.div_ceil(D), h.div_ceil(D));
        let sure = [(&a, &b, 0), (&b, &a, 1)].map(|(p, q, i)| {
            let (p, q, to, back) = (&p.0[0], &q.0[0], &to[i], &to[1 - i]);
            let mut out = vec![0f32; dw * dh];
            par_chunks(&mut out, dw, |y, row| {
                for (x, o) in row.iter_mut().enumerate() {
                    let v = to[y * dw + x];
                    let at = [(x * D) as f32 + 0.5, (y * D) as f32 + 0.5];
                    let off = [[-1.5, 0.0], [1.5, 0.0], [0.0, -1.5], [0.0, 1.5]].iter().map(|d| (p.at(at[0] + d[0], at[1] + d[1]) - q.at(at[0] + d[0] + v[0], at[1] + d[1] + v[1])).abs()).sum::<f32>() / 4.0;
                    // The way back should lead here again.
                    let (tx, ty) = (((at[0] + v[0]) / D as f32).clamp(0.0, dw as f32 - 1.0) as usize, ((at[1] + v[1]) / D as f32).clamp(0.0, dh as f32 - 1.0) as usize);
                    let u = back[ty * dw + tx];
                    let astray = (v[0] + u[0]).hypot(v[1] + u[1]) / (1.0 + 0.05 * v[0].hypot(v[1]));
                    *o = (-(off / 10.0) - (astray / 3.0).min(3.0)).exp().max(1e-3);
                }
            });
            // One square that happens to match among many that don't is no more sure than they are.
            let near = mean(&out, dw, dh, 6);
            out.iter_mut().zip(near).for_each(|(o, n)| *o = (*o * n * n).max(1e-4));
            out
        });
        let [ta, tb] = to;
        let [sa, sb] = sure;
        Flow { ways: [Way { to: ta, sure: sa }, Way { to: tb, sure: sb }], cut, small: 1 }
    }

    fn at<T: Look>(&self, a: &T, b: &T, k: f32) -> Img {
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
                let (ka, kb) = ((1.0 - k) * p[2], k * q[2]);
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

/// Where each square (`B` pixels) of one picture is in the other, and how badly it matches there; both ways.
fn search(a: &Planes, b: &Planes) -> [Vec<(V, f32)>; 2] {
    let level = a.0.iter().position(|p| p.w * p.h <= 520 * 300).unwrap_or(a.0.len() - 1);
    let mut both = agree([&a.0[level], &b.0[level]], [rough(&a.0[level], &b.0[level]), rough(&b.0[level], &a.0[level])]);
    for level in (0..=level).rev() {
        let (a, b) = (&a.0[level], &b.0[level]);
        let [p, q] = both;
        both = agree([a, b], [finer(a, b, p, level == 0), finer(b, a, q, level == 0)]);
    }
    both
}

/// What goes one way should come back the other: what doesn't was hidden or mistaken, and goes along with what's around it.
fn agree(p: [&Plane; 2], both: [Vec<(V, f32)>; 2]) -> [Vec<(V, f32)>; 2] {
    let (cw, ch) = cells(p[0]);
    [0, 1].map(|i| {
        let (moves, back) = (&both[i], &both[1 - i]);
        let much: Vec<f32> = moves.iter().enumerate().map(|(c, &(v, off))| {
            let at = |c: usize, v: f32, n: usize| (c as f32 + v / B as f32).clamp(0.0, (n - 1) as f32);
            let (x, y) = (at(c % cw, v[0], cw), at(c / cw, v[1], ch));
            let astray = [(x.floor(), y.floor()), (x.ceil(), y.floor()), (x.floor(), y.ceil()), (x.ceil(), y.ceil())].map(|(x, y)| {
                let u = back[y as usize * cw + x as usize].0;
                (v[0] + u[0]).abs().max((v[1] + u[1]).abs())
            }).into_iter().fold(f32::MAX, f32::min);
            (-(astray - 1.0).clamp(0.0, 5.0)).exp() / (off + 2.0)
        }).collect();
        tidy(p[i], moves, &much, cw, ch)
    })
}

fn cells(p: &Plane) -> (usize, usize) {
    (p.w.div_ceil(B), p.h.div_ceil(B))
}

/// Every movement within reach, for every square, and the ones that go together best along lines through the whole picture
/// (semi-global matching: going another way than the neighbour costs a little, going somewhere else entirely costs more).
fn rough(a: &Plane, b: &Plane) -> Vec<(V, f32)> {
    const N: usize = SIDE * SIDE;
    const W: usize = 8;
    let (cw, ch) = cells(a);
    // The other picture with room around it.
    let pad = R + W;
    let bw = b.w + 2 * pad;
    let mut wide = vec![0u8; bw * (b.h + 2 * pad)];
    wide.chunks_exact_mut(bw).enumerate().for_each(|(y, row)| {
        let from = &b.px[y.saturating_sub(pad).min(b.h - 1) * b.w..][..b.w];
        row[..pad].fill(from[0]);
        row[pad..pad + b.w].copy_from_slice(from);
        row[pad + b.w..].fill(from[b.w - 1]);
    });
    let at = |x: isize, y: isize| a.px[y.clamp(0, a.h as isize - 1) as usize * a.w + x.clamp(0, a.w as isize - 1) as usize];
    let mut cost = vec![0u16; cw * ch * N];
    par_chunks(&mut cost, N * cw, |cy, row| {
        for (cx, out) in row.chunks_exact_mut(N).enumerate() {
            let (x, y) = ((cx * B) as isize - 2, (cy * B) as isize - 2);
            let own: [[u8; W]; W] = std::array::from_fn(|j| std::array::from_fn(|i| at(x + i as isize, y + j as isize)));
            for (n, o) in out.iter_mut().enumerate() {
                let (dx, dy) = ((n % SIDE) as isize - R as isize, (n / SIDE) as isize - R as isize);
                let from = ((y + dy + pad as isize) * bw as isize + x + dx + pad as isize) as usize;
                let mut sum = 0u16;
                for (j, own) in own.iter().enumerate() {
                    let row: &[u8; W] = wide[from + j * bw..][..W].try_into().unwrap();
                    sum += own.iter().zip(row).map(|(p, q)| p.abs_diff(*q) as u16).sum::<u16>();
                }
                *o = sum / 4 + ((dx * dx + dy * dy) as u16) / 32;
            }
        }
    });
    let light = |c: usize| at(((c % cw) * B + 2) as isize, ((c / cw) * B + 2) as isize) as i32;
    // Along lines of cells `from + i * step`, there and back.
    let lines = |out: &mut [u16], len: usize, cell: &(dyn Fn(usize, usize) -> usize + Sync)| {
        par_chunks(out, N * len, |line, out| {
            let (mut last, mut next) = (vec![0u16; N], vec![0u16; N]);
            for back in [false, true] {
                last.fill(0);
                let mut before = cell(line, if back { len - 1 } else { 0 });
                for i in 0..len {
                    let i = if back { len - 1 - i } else { i };
                    let c = cell(line, i);
                    // A jump is likelier where the picture has an edge.
                    let jump = (260 / (1 + (light(c) - light(before)).unsigned_abs() as u16 / 12)).max(60);
                    before = c;
                    step(&last, &mut next, &cost[c * N..][..N], jump);
                    out[i * N..][..N].iter_mut().zip(&next).for_each(|(o, n)| *o = o.saturating_add(*n));
                    std::mem::swap(&mut last, &mut next);
                }
            }
        });
    };
    let (mut across, mut down) = (vec![0u16; cw * ch * N], vec![0u16; cw * ch * N]);
    lines(&mut across, cw, &|line, i| line * cw + i);
    lines(&mut down, ch, &|line, i| i * cw + line);
    let mut out = vec![([0f32; 2], 0f32); cw * ch];
    par_chunks(&mut out, cw, |cy, row| {
        for (cx, o) in row.iter_mut().enumerate() {
            let (p, q) = (&across[(cy * cw + cx) * N..][..N], &down[(cx * ch + cy) * N..][..N]);
            let n = (0..N).min_by_key(|&n| p[n] as u32 + q[n] as u32).unwrap();
            *o = ([(n % SIDE) as f32 - R as f32, (n / SIDE) as f32 - R as f32], cost[(cy * cw + cx) * N + n] as f32 / 16.0);
        }
    });
    out
}

/// One step of `rough` along a line: the best way to each movement from those of the cell before, plus what it costs here.
fn step(last: &[u16], next: &mut [u16], cost: &[u16], jump: u16) {
    const LITTLE: u16 = 30;
    let low = last.iter().copied().min().unwrap_or(0);
    let most = low + jump;
    for y in 0..SIDE {
        let row = &last[y * SIDE..][..SIDE];
        let out = &mut next[y * SIDE..][..SIDE];
        out.iter_mut().zip(row).for_each(|(o, l)| *o = (*l).min(most));
        for near in [y.checked_sub(1), Some(y + 1).filter(|y| *y < SIDE)].into_iter().flatten() {
            out.iter_mut().zip(&last[near * SIDE..][..SIDE]).for_each(|(o, l)| *o = (*o).min(l + LITTLE));
        }
        out[1..].iter_mut().zip(row).for_each(|(o, l)| *o = (*o).min(l + LITTLE));
        out.iter_mut().zip(&row[1..]).for_each(|(o, l)| *o = (*o).min(l + LITTLE));
        out.iter_mut().zip(&cost[y * SIDE..][..SIDE]).for_each(|(o, c)| *o = *o - low + c);
    }
}

/// The same at a picture's own size, from what a picture half as big found (or this one). `exact`: to a part of a pixel.
fn finer(a: &Plane, b: &Plane, before: Vec<(V, f32)>, exact: bool) -> Vec<(V, f32)> {
    let (cw, ch) = cells(a);
    let same = before.len() == cw * ch;
    let (pw, ph) = if same { (cw, ch) } else { ((a.w / 2).div_ceil(B), (a.h / 2).div_ceil(B)) };
    let scale = if same { 1.0 } else { 2.0 };
    let parent = |x: isize, y: isize| before[y.clamp(0, ph as isize - 1) as usize * pw + x.clamp(0, pw as isize - 1) as usize].0.map(|v| v * scale);
    let mut out = vec![([0f32; 2], 0f32); cw * ch];
    par_chunks(&mut out, cw, |cy, row| {
        for (cx, o) in row.iter_mut().enumerate() {
            let (x, y) = ((cx * B) as i32 - 2, (cy * B) as i32 - 2);
            let own: [[u8; 8]; 8] = std::array::from_fn(|j| block(a, x, y + j as i32));
            let off = |v: [i32; 2]| -> u32 { (0..8).map(|j| own[j].iter().zip(block(b, x + v[0], y + j as i32 + v[1])).map(|(p, q)| p.abs_diff(q) as u32).sum::<u32>()).sum() };
            let (px, py) = if same { (cx as isize, cy as isize) } else { (cx as isize / 2, cy as isize / 2) };
            // Its own parent, and the ones on its side: next to an edge the right one may be there.
            let (sx, sy) = (if cx % 2 == 0 { -1 } else { 1 }, if cy % 2 == 0 { -1 } else { 1 });
            let near = [parent(px, py), parent(px + sx, py), parent(px, py + sy), parent(px + sx, py + sy), parent(px - sx, py), parent(px, py - sy)];
            let far = |v: V| near.iter().map(|u| ((u[0] - v[0]).abs() + (u[1] - v[1]).abs()).min(8.0)).sum::<f32>() * 6.0;
            let mut best = (f32::MAX, [0i32; 2]);
            let check = |v: [i32; 2], best: &mut (f32, [i32; 2])| {
                let much = far(v.map(|v| v as f32));
                if much < best.0 {
                    let all = off(v) as f32 + much;
                    if all < best.0 {
                        *best = (all, v);
                    }
                }
            };
            for (i, v) in near.iter().enumerate() {
                let v = v.map(|v| v.round() as i32);
                if i == 0 || v != near[0].map(|v| v.round() as i32) {
                    check(v, &mut best);
                }
            }
            for _ in 0..2 {
                let at = best.1;
                for d in [[1, 0], [-1, 0], [0, 1], [0, -1], [1, 1], [-1, -1], [1, -1], [-1, 1]] {
                    check([at[0] + d[0], at[1] + d[1]], &mut best);
                }
                if best.1 == at {
                    break;
                }
            }
            let v = best.1;
            let c = off(v) as f32;
            let mut fine = v.map(|v| v as f32);
            if exact {
                // The lowest point of the curve through this and its neighbours.
                for k in 0..2 {
                    let side = |d: i32| off(if k == 0 { [v[0] + d, v[1]] } else { [v[0], v[1] + d] }) as f32;
                    let (l, r) = (side(-1), side(1));
                    let bend = l.max(r) - c;
                    // Differences rise in straight lines from the lowest point: where two such lines meet.
                    if bend > 24.0 && l >= c && r >= c {
                        fine[k] += ((l - r) / (2.0 * bend)).clamp(-c / bend, c / bend); // a perfect match is where it is
                    }
                }
            }
            *o = (fine, c / 64.0);
        }
    });
    out
}

/// Eight pixels of a row, those past the edges like the last.
#[inline(always)]
fn block(p: &Plane, x: i32, y: i32) -> [u8; 8] {
    let row = &p.px[y.clamp(0, p.h as i32 - 1) as usize * p.w..][..p.w];
    if x >= 0 && x as usize + 8 <= p.w {
        return row[x as usize..][..8].try_into().unwrap();
    }
    std::array::from_fn(|i| row[(x + i as i32).clamp(0, p.w as i32 - 1) as usize])
}

/// Each square takes the movement in the middle of those around it, the ones that look alike and match well counting more.
fn tidy(a: &Plane, moves: &[(V, f32)], much: &[f32], cw: usize, ch: usize) -> Vec<(V, f32)> {
    let light = light(a, cw);
    let mut out = moves.to_vec();
    par_chunks(&mut out, cw, |cy, row| {
        for (cx, o) in row.iter_mut().enumerate() {
            let own = light(cy * cw + cx);
            let mut near = [([0f32; 2], 0f32); 25];
            let mut n = 0;
            for y in cy.saturating_sub(2)..(cy + 3).min(ch) {
                for x in cx.saturating_sub(2)..(cx + 3).min(cw) {
                    let c = y * cw + x;
                    near[n] = (moves[c].0, much[c] / (1.0 + (light(c) - own).abs() / 8.0));
                    n += 1;
                }
            }
            let near = &near[..n];
            if near.iter().all(|m| m.0 == near[0].0) {
                continue;
            }
            let far = |v: V| near.iter().map(|(u, much)| ((u[0] - v[0]).abs() + (u[1] - v[1]).abs()) * much).sum::<f32>();
            // Mostly they all go much the same way.
            let v = if near.iter().all(|(u, _)| (u[0] - o.0[0]).abs().max((u[1] - o.0[1]).abs()) < 0.75) { o.0 } else { near.iter().map(|m| (far(m.0), m.0)).min_by(|a, b| a.0.total_cmp(&b.0)).unwrap().1 };
            // And the mean of those that go nearly that way, or zooms and turns come in steps.
            let (mut sum, mut all) = ([0f32; 2], 0f32);
            for (u, much) in near.iter().filter(|(u, _)| (u[0] - v[0]).abs().max((u[1] - v[1]).abs()) < 1.5) {
                sum = [sum[0] + u[0] * much, sum[1] + u[1] * much];
                all += much;
            }
            o.0 = sum.map(|s| s / all);
        }
    });
    out
}

/// How bright the middle of a square is.
fn light(p: &Plane, cw: usize) -> impl Fn(usize) -> f32 + Sync + '_ {
    move |c| p.at((c % cw * B) as f32 + 1.5, (c / cw * B) as f32 + 1.5)
}

/// From squares of `B` to ones of `D`: each takes the movement of those around it that look like it, so it changes where the
/// picture has its edges.
fn spread(p: &Plane, cells: &[(V, f32)]) -> Vec<V> {
    let (cw, ch) = self::cells(p);
    let light = light(p, cw);
    let lights: Vec<f32> = (0..cw * ch).map(light).collect();
    let (dw, dh) = (p.w.div_ceil(D), p.h.div_ceil(D));
    let mut out = vec![[0f32; 2]; dw * dh];
    par_chunks(&mut out, dw, |y, row| {
        for (x, o) in row.iter_mut().enumerate() {
            let own = p.at((x * D) as f32 + 0.5, (y * D) as f32 + 0.5);
            let (gx, gy) = (((x * D) as f32 + 1.0) / B as f32 - 0.5, ((y * D) as f32 + 1.0) / B as f32 - 0.5);
            let (x0, y0) = (gx.floor() as isize, gy.floor() as isize);
            let (mut sum, mut all) = ([0f32; 2], 0f32);
            for cy in y0..=y0 + 1 {
                for cx in x0..=x0 + 1 {
                    let part = (1.0 - (cx as f32 - gx).abs()) * (1.0 - (cy as f32 - gy).abs());
                    let c = cy.clamp(0, ch as isize - 1) as usize * cw + cx.clamp(0, cw as isize - 1) as usize;
                    let much = (part + 0.02) / (1.0 + ((lights[c] - own) / 6.0).powi(2));
                    sum = [sum[0] + cells[c].0[0] * much, sum[1] + cells[c].0[1] * much];
                    all += much;
                }
            }
            *o = sum.map(|s| s / all);
        }
    });
    out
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
