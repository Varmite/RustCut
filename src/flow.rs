//! Pictures between two frames, for slow motion: both frames are moved along the picture's own movement (optical flow)
//! to where things are at that moment, and mixed. What only one of them shows, because something moved over it, comes
//! from that one alone.

use crate::carry::{Motion, Plane, Planes};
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
const B: usize = 8;
/// How many movements are considered for one square.
const MOST: usize = 4;

/// How two frames relate. It holds for every moment between them.
struct Flow {
    a: Plane,
    b: Plane,
    /// How far each square of the first goes, and of the second went, with how badly that matches.
    there: Vec<(V, f32)>,
    back: Vec<(V, f32)>,
    /// How many squares go along with each of those: the background is usually the larger part of the picture.
    sizes: [Vec<f32>; 2],
    /// Matches this bad are nothing to go by: more than the picture's own noise explains.
    bad: f32,
    /// Two different scenes.
    cut: bool,
}

/// The picture `k` (0..1) of the way from `a` to `b`, which are the same size.
pub fn between<T: Look>(a: &T, b: &T, k: f32, fill: Fill) -> Img {
    match fill {
        Fill::Nearest => return mix(a, b, k.round()),
        Fill::Blend => return mix(a, b, k),
        Fill::Flow | Fill::Ai => {}
    }
    let flow = find(a, b);
    if flow.cut {
        return between(a, b, k, Fill::Nearest);
    }
    (fill == Fill::Ai).then(|| crate::enhance::between(a, b, k)).flatten().unwrap_or_else(|| flow.at(a, b, k))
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
fn find<T: Look>(a: &T, b: &T) -> Arc<Flow> {
    let (w, h) = a.size();
    type Kept = Vec<(u64, Arc<OnceLock<Arc<Flow>>>)>;
    static KEPT: Mutex<Kept> = Mutex::new(Vec::new());
    // Not as the eye weighs them: in blue light or under water there would be next to nothing to go by.
    let [la, lb] = [a, b].map(|i| {
        let mut out = vec![0u8; w * h];
        par_chunks(&mut out, w, |y, row| row.iter_mut().enumerate().for_each(|(x, o)| {
            let p = i.px(y * w + x);
            *o = ((0.35 * p[0] + 0.35 * p[1] + 0.3 * p[2]).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
        }));
        out
    });
    let key = [&la, &lb].iter().fold(w as u64, |h, l| l.chunks(8).fold(h, |h, c| (h.rotate_left(5) ^ c.iter().fold(0, |v, b| v << 8 | *b as u64)).wrapping_mul(0x517C_C1B7_2722_0A95)));
    let slot = {
        let mut kept = KEPT.lock().unwrap_or_else(|p| p.into_inner());
        let slot = kept.iter().position(|e| e.0 == key).map_or_else(Default::default, |i| kept.remove(i).1);
        kept.insert(0, (key, slot));
        kept.truncate(6);
        kept[0].1.clone()
    };
    slot.get_or_init(|| Arc::new(Flow::new(la, lb, w, h))).clone()
}

impl Flow {
    fn new(a: Vec<u8>, b: Vec<u8>, w: usize, h: usize) -> Flow {
        let (mut a, mut b) = (Planes::from_luma(a, w, h), Planes::from_luma(b, w, h));
        let all = vec![true; w.div_ceil(B) * h.div_ceil(B)];
        let [there, back] = [(&a, &b), (&b, &a)].map(|(p, q)| even(&p.0[0], &q.0[0], Motion::find(p, q).finer(p, q, &all).to));
        // What's hidden in the other frame matches something there all the same, but that isn't the way back from it.
        let (cw, ch) = (w.div_ceil(B), h.div_ceil(B));
        let both = |one: &[(V, f32)], other: &[(V, f32)]| -> Vec<(V, f32)> {
            one.iter().enumerate().map(|(i, &(v, off))| {
                let at = |c: usize, v: f32, n: usize| (c as f32 + v / B as f32).clamp(0.0, (n - 1) as f32);
                let (x, y) = (at(i % cw, v[0], cw), at(i / cw, v[1], ch));
                let far = [(x.floor(), y.floor()), (x.ceil(), y.floor()), (x.floor(), y.ceil()), (x.ceil(), y.ceil())].map(|(x, y)| apart(other[y as usize * cw + x as usize].0.map(|v| -v), v)).into_iter().fold(f32::MAX, f32::min);
                (v, if far < 2.5 + 0.08 * v[0].hypot(v[1]) { off } else { f32::MAX })
            }).collect()
        };
        let (there, back) = (both(&there, &back), both(&back, &there));
        let mut off: Vec<f32> = there.iter().chain(&back).map(|b| b.1).collect();
        let mid = off.len() / 2;
        let noise = *off.select_nth_unstable_by(mid, f32::total_cmp).1;
        let bad = (2.5 * noise).clamp(9.0, 2.5 * crate::carry::BAD); // at most: half of them may match nothing
        let cut = off.iter().filter(|o| **o > crate::carry::BAD).count() * 5 > off.len() * 3;
        let sizes = [groups(&there, bad, cw, ch), groups(&back, bad, cw, ch)];
        Flow { a: a.0.swap_remove(0), b: b.0.swap_remove(0), there, back, sizes, bad, cut }
    }

    fn at<T: Look>(&self, a: &T, b: &T, k: f32) -> Img {
        let (w, h) = a.size();
        let (cw, ch) = (w.div_ceil(B), h.div_ceil(B));
        let cells = self.cells(k, cw, ch);
        let mut out = Img::new(w, h);
        par_chunks(&mut out.px, w * B, |cy, rows| {
            for cx in 0..cw {
                self.cell(a, b, k, &cells, [cx, cy, cw, ch], rows);
            }
        });
        out
    }

    /// For each square of the picture at `k`: the movements that pass through it, likeliest first.
    fn cells(&self, k: f32, cw: usize, ch: usize) -> Vec<Cell> {
        let mut cells = vec![Cell::default(); cw * ch];
        for (moves, sizes, way, k) in [(&self.there, &self.sizes[0], 1.0, k), (&self.back, &self.sizes[1], -1.0, 1.0 - k)] {
            for (i, &(v, off)) in moves.iter().enumerate().filter(|m| m.1.1 <= self.bad) {
                // The square lands on up to four of the grid's.
                let at = [(i % cw) as f32 + v[0] * k / B as f32, (i / cw) as f32 + v[1] * k / B as f32];
                let (x, y) = (at[0].floor(), at[1].floor());
                for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                    let part = |d: i32, f: f32| if d == 0 { 1.0 - f } else { f };
                    let (cx, cy, share) = (x as i64 + dx as i64, y as i64 + dy as i64, part(dx, at[0] - x) * part(dy, at[1] - y));
                    if share > 0.05 && (0..cw as i64).contains(&cx) && (0..ch as i64).contains(&cy) {
                        cells[cy as usize * cw + cx as usize].add(v.map(|v| v * way), share / (off + 1.5), sizes[i]);
                    }
                }
            }
        }
        // Nothing lands where something was uncovered or came in at the side: what passes beside it goes for that too.
        let mut empty: Vec<usize> = (0..cells.len()).filter(|&i| cells[i].n == 0).collect();
        while !empty.is_empty() && empty.len() < cells.len() {
            let found: Vec<(usize, Cell)> = empty.iter().map(|&i| {
                let mut c = Cell::default();
                around(i, cw, ch, |j| cells[j].moves().for_each(|(v, much, size)| c.add(v, much * 0.5, size)));
                (i, c)
            }).collect();
            found.into_iter().for_each(|(i, c)| cells[i] = c);
            empty.retain(|&i| cells[i].n == 0);
        }
        cells
    }

    fn cell<T: Look>(&self, a: &T, b: &T, k: f32, cells: &[Cell], [cx, cy, cw, ch]: [usize; 4], rows: &mut [[f32; 4]]) {
        let (w, h) = a.size();
        let (x0, y0) = (cx * B, cy * B);
        let (nx, ny) = (B.min(w - x0), B.min(h - y0));
        // What passes through here or beside it.
        let mut all = Cell::default();
        around(cy * cw + cx, cw, ch, |j| cells[j].moves().for_each(|(v, much, size)| all.add(v, if j == cy * cw + cx { much * 4.0 } else { much }, size)));
        // And what goes on where those come from: something else may have been in front there.
        let mid = [(x0 + nx / 2) as f32, (y0 + ny / 2) as f32];
        for (v, ..) in all.moves().collect::<Vec<_>>() {
            for (moves, sizes, way, k) in [(&self.there, &self.sizes[0], 1.0, -k), (&self.back, &self.sizes[1], -1.0, 1.0 - k)] {
                let at = |c: usize, n: usize| (((mid[c] + k * v[c]).max(0.0) as usize) / B).min(n - 1);
                let i = at(1, ch) * cw + at(0, cw);
                around(i, cw, ch, |i| {
                    if moves[i].1 <= self.bad {
                        all.add(moves[i].0.map(|v| v * way), 1e-4, sizes[i]);
                    }
                });
            }
        }
        // Each eases into the like movement of the squares around it, so turning and zooming pictures stay whole.
        let n = all.n.max(1);
        let ways: [Way; MOST] = std::array::from_fn(|i| if i < n { Way::new(all.list[i].0, cells, [cx, cy, cw, ch]) } else { Way::default() });
        let mut put = |x: usize, y: usize, v: V, k: f32, kb: f32| {
            let (px, py) = ((x0 + x) as f32, (y0 + y) as f32);
            let (p, q) = (sharp(a, px - k * v[0], py - k * v[1]), sharp(b, px + (1.0 - k) * v[0], py + (1.0 - k) * v[1]));
            let mut o: [f32; 4] = std::array::from_fn(|c| (p[c] + (q[c] - p[c]) * kb).max(0.0));
            o[3] = if o[3] > 0.999 { 1.0 } else { o[3] };
            rows[y * w + x0 + x] = o;
        };
        if n == 1 {
            for y in 0..ny {
                (0..nx).for_each(|x| put(x, y, ways[0].at(x as f32, y as f32), k, k));
            }
            return;
        }
        // How far the two frames differ along each movement.
        let place = |i: usize| ((i % R) as f32 - 1.0, (i / R) as f32 - 1.0);
        let along = |f: &dyn Fn(f32, f32, V) -> f32, way: &Way| {
            let mut off = [0f32; R * R];
            off.iter_mut().enumerate().for_each(|(i, o)| {
                let (x, y) = place(i);
                *o = f(x0 as f32 + x, y0 as f32 + y, way.at(x, y));
            });
            smooth(&off)
        };
        let off: [[f32; B * B]; MOST] = std::array::from_fn(|i| if i < n { along(&|x, y, v| (self.a.at(x - k * v[0], y - k * v[1]) - self.b.at(x + (1.0 - k) * v[0], y + (1.0 - k) * v[1])).abs(), &ways[i]) } else { [f32::MAX; B * B] });
        let best: [usize; B * B] = std::array::from_fn(|p| (0..n).min_by(|&i, &j| (off[i][p] + 0.4 * i as f32).total_cmp(&(off[j][p] + 0.4 * j as f32))).unwrap());
        let good = 0.6 * self.bad;
        // Where none fits, one of the frames has something else in front there. What's in front fits somewhere in the other
        // frame, moving its own way; what it hides doesn't fit anywhere, and goes the way the larger part of the picture goes.
        let hidden = (0..B * B).any(|p| off[best[p]][p] > good).then(|| {
            let lone = |way: usize, first: bool| {
                let f = |x: f32, y: f32, v: V| {
                    let (from, to, k, s) = if first { (&self.a, &self.b, -k, 1.0) } else { (&self.b, &self.a, 1.0 - k, -1.0) };
                    let (px, py) = (x + k * v[0], y + k * v[1]);
                    let own = from.at(px, py);
                    (0..n).map(|j| {
                        let u = if j == way { v } else { ways[j].at(x - x0 as f32, y - y0 as f32) };
                        (own - to.at(px + s * u[0], py + s * u[1])).abs()
                    }).fold(f32::MAX, f32::min)
                };
                along(&f, &ways[way])
            };
            let way = (0..n).max_by(|&i, &j| all.list[i].2.total_cmp(&all.list[j].2)).unwrap();
            (way, lone(way, true), lone(way, false))
        });
        for y in 0..ny {
            for x in 0..nx {
                let p = y * B + x;
                let (mut way, mut kb) = (best[p], k);
                if let Some((behind, in_a, in_b)) = hidden.as_ref().filter(|_| off[best[p]][p] > good) {
                    way = *behind;
                    // How much of what's around that place in a frame is known to go another way.
                    let v = ways[way].at(x as f32, y as f32);
                    let front = |moves: &[(V, f32)], way: f32, k: f32| {
                        let at = |c: usize, i: usize, n: usize| (((i as f32 + k * v[c]).max(0.0) as usize) / B).min(n - 1);
                        let (mut other, mut all) = (0.0, 1e-6);
                        around(at(1, y0 + y, ch) * cw + at(0, x0 + x, cw), cw, ch, |i| {
                            if moves[i].1 <= self.bad {
                                all += 1.0;
                                other += (apart(moves[i].0.map(|u| u * way), v) > 2.0) as u8 as f32;
                            }
                        });
                        other / all
                    };
                    let sure = ((in_b[p] - in_a[p]) / good + 2.0 * (front(&self.there, 1.0, -k) - front(&self.back, -1.0, 1.0 - k))).clamp(-1.0, 1.0);
                    kb += (if sure > 0.0 { 1.0 - k } else { k }) * sure;
                }
                put(x, y, ways[way].at(x as f32, y as f32), k, kb);
            }
        }
    }
}

/// A square and one pixel around it.
const R: usize = B + 2;

/// The mean of the 3x3 around each pixel.
fn smooth(off: &[f32; R * R]) -> [f32; B * B] {
    let mut out = [0f32; B * B];
    for (i, o) in out.iter_mut().enumerate() {
        let c = (i / B) * R + i % B;
        *o = (0..3).map(|r| off[c + r * R] + off[c + r * R + 1] + off[c + r * R + 2]).sum::<f32>() / 9.0;
    }
    out
}

/// How many squares belong to the same moving thing as each: those beside each other go nearly the same way.
fn groups(moves: &[(V, f32)], bad: f32, cw: usize, ch: usize) -> Vec<f32> {
    let mut sizes = vec![0f32; moves.len()];
    let (mut seen, mut group) = (vec![false; moves.len()], Vec::new());
    for i in 0..moves.len() {
        if seen[i] || moves[i].1 > bad {
            continue;
        }
        seen[i] = true;
        group.clear();
        group.push(i);
        let mut n = 0;
        while let Some(&i) = group.get(n) {
            n += 1;
            around(i, cw, ch, |j| {
                if !seen[j] && moves[j].1 <= bad && apart(moves[i].0, moves[j].0) < 1.0 {
                    seen[j] = true;
                    group.push(j);
                }
            });
        }
        group.iter().for_each(|&i| sizes[i] = n as f32);
    }
    sizes
}

/// The movements through one square, likeliest first, with how likely and the size of what goes that way.
#[derive(Clone, Copy, Default)]
struct Cell {
    list: [(V, f32, f32); MOST],
    n: usize,
}

impl Cell {
    fn moves(&self) -> impl Iterator<Item = (V, f32, f32)> {
        self.list[..self.n].iter().copied()
    }

    /// Movements less than a pixel apart are one.
    fn add(&mut self, v: V, much: f32, size: f32) {
        let like = self.list[..self.n].iter().position(|(u, ..)| apart(*u, v) < 1.0);
        let mut i = match like {
            Some(i) => {
                let (u, m, s) = &mut self.list[i];
                *s = s.max(size);
                let part = much / (*m + much);
                (0..2).for_each(|c| u[c] += (v[c] - u[c]) * part);
                *m += much;
                i
            }
            None if self.n < MOST => {
                self.list[self.n] = (v, much, size);
                self.n += 1;
                self.n - 1
            }
            None if self.list[MOST - 1].1 < much => {
                self.list[MOST - 1] = (v, much, size);
                MOST - 1
            }
            None => return,
        };
        while i > 0 && self.list[i - 1].1 < self.list[i].1 {
            self.list.swap(i - 1, i);
            i -= 1;
        }
    }
}

fn apart(a: V, b: V) -> f32 {
    (a[0] - b[0]).abs().max((a[1] - b[1]).abs())
}

/// A movement at a square's four corners.
#[derive(Clone, Copy, Default)]
struct Way([V; 4]);

impl Way {
    fn new(v: V, cells: &[Cell], [cx, cy, cw, ch]: [usize; 4]) -> Way {
        Way(std::array::from_fn(|c| {
            let (x, y) = (cx + c % 2, cy + c / 2);
            let (mut sum, mut all) = ([v[0] * 1e-6, v[1] * 1e-6], 1e-6);
            for (x, y) in [(x.wrapping_sub(1), y.wrapping_sub(1)), (x, y.wrapping_sub(1)), (x.wrapping_sub(1), y), (x, y)] {
                if x < cw && y < ch {
                    let near = cells[y * cw + x].moves().filter(|(u, ..)| apart(*u, v) < 2.0).min_by(|a, b| apart(a.0, v).total_cmp(&apart(b.0, v)));
                    if let Some((u, ..)) = near {
                        sum = [sum[0] + u[0], sum[1] + u[1]];
                        all += 1.0;
                    }
                }
            }
            sum.map(|s| s / all)
        }))
    }

    fn at(&self, x: f32, y: f32) -> V {
        let (x, y) = ((x + 0.5) / B as f32, (y + 0.5) / B as f32);
        std::array::from_fn(|c| {
            let (a, b) = (self.0[0][c] + (self.0[1][c] - self.0[0][c]) * x, self.0[2][c] + (self.0[3][c] - self.0[2][c]) * x);
            a + (b - a) * y
        })
    }
}

/// The squares in the 3x3 around square `i`.
fn around(i: usize, cw: usize, ch: usize, mut f: impl FnMut(usize)) {
    let (x, y) = (i % cw, i / cw);
    for y in y.saturating_sub(1)..(y + 2).min(ch) {
        (x.saturating_sub(1)..(x + 2).min(cw)).for_each(|x| f(y * cw + x));
    }
}

/// A square that matches as well the way most around it go, goes that way: in even areas and along edges anything fits.
fn even(a: &Plane, b: &Plane, moves: Vec<(V, f32)>) -> Vec<(V, f32)> {
    let (cw, ch) = (a.w.div_ceil(B), a.h.div_ceil(B));
    let mut out = moves.clone();
    par_chunks(&mut out, cw, |cy, row| {
        for (cx, o) in row.iter_mut().enumerate() {
            let mut near = [([0f32; 2], 0f32); 9];
            let mut n = 0;
            around(cy * cw + cx, cw, ch, |j| {
                near[n] = moves[j];
                n += 1;
            });
            let far = |v: V| near[..n].iter().map(|(u, off)| ((u[0] - v[0]).abs() + (u[1] - v[1]).abs()).min(16.0) / (off + 1.5)).sum::<f32>();
            let v = near[..n].iter().map(|m| m.0).min_by(|a, b| far(*a).total_cmp(&far(*b))).unwrap();
            if v == o.0 {
                continue;
            }
            let off = |v: V| {
                let mut sum = 0.0;
                for y in (0..B).step_by(2) {
                    for x in (0..B).step_by(2) {
                        let (x, y) = ((cx * B + x) as f32, (cy * B + y) as f32);
                        sum += (a.at(x, y) - b.at(x + v[0], y + v[1])).abs();
                    }
                }
                sum / (B * B / 4) as f32
            };
            let (own, its) = (off(o.0), off(v));
            if its <= own * 1.1 + 0.7 {
                *o = (v, o.1);
            }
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
