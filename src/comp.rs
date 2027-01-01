//! Node compositing. Each timeline clip can carry a `Comp`: a graph of nodes from `MediaIn` (the clip's
//! frame) to `MediaOut`. Images are premultiplied RGBA floats. Positions are normalised (0..1 of width and
//! height); sizes are in units of image height, so results don't depend on the working resolution.
//! Time-varying data (tracks) is keyed by the clip's source time, so it survives moving and trimming.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ops::RangeInclusive;
use std::rc::Rc;

use serde::{Deserialize, Serialize};

use crate::anim::{Curve, Interp, Key};
use crate::flow::{self, Fill};
use crate::fx::{self, Fx, Group};
use crate::grade::Grade;
use crate::motion::{self, Edge};
use crate::monitor::Fps;
use crate::player::Frame;
use crate::timeline::SEC;
use crate::track::{self, Channel, IDENTITY, Mat3, Motion, apply, invert, mul, translate};

// ---- images ---------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub struct Img {
    pub w: usize,
    pub h: usize,
    pub px: Vec<[f32; 4]>,
}

impl Img {
    pub fn new(w: usize, h: usize) -> Self {
        Self { w, h, px: vec![[0.0; 4]; w * h] }
    }

    pub fn from_rgba(rgba: &[u8], w: usize, h: usize) -> Self {
        let mut out = Self::new(w, h);
        par_rows(&mut out.px, w, |y, row| {
            for (o, p) in row.iter_mut().zip(rgba[y * w * 4..].chunks_exact(4)) {
                *o = [p[0], p[1], p[2], p[3]].map(|v| v as f32 / 255.0);
            }
        });
        out
    }

    /// Nothing shows through it anywhere.
    pub fn solid(&self) -> bool {
        let per = self.px.len().div_ceil(threads()).max(1);
        std::thread::scope(|s| {
            let parts: Vec<_> = self.px.chunks(per).map(|c| s.spawn(move || c.iter().all(|p| p[3] >= 1.0))).collect();
            parts.into_iter().all(|p| p.join().unwrap())
        })
    }

    /// Opaque RGBA bytes, composited over black.
    pub fn to_rgba(&self) -> Vec<u8> {
        let mut out = vec![[0u8; 4]; self.px.len()];
        let per = self.px.len().div_ceil(threads()).max(1);
        std::thread::scope(|s| {
            for (o, i) in out.chunks_mut(per).zip(self.px.chunks(per)) {
                s.spawn(move || {
                    for (o, p) in o.iter_mut().zip(i) {
                        let [r, g, b] = [p[0], p[1], p[2]].map(|v| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8);
                        *o = [r, g, b, 255];
                    }
                });
            }
        });
        out.into_flattened()
    }

    /// RGBA bytes with what's clear in it, as `from_rgba` takes them.
    pub fn to_clear_rgba(&self) -> Vec<u8> {
        let mut out = vec![[0u8; 4]; self.px.len()];
        par_chunks(&mut out, self.w, |y, row| {
            row.iter_mut().zip(&self.px[y * self.w..]).for_each(|(o, p)| *o = p.map(|v| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8));
        });
        out.into_flattened()
    }

    /// The colours by themselves as RGBA bytes, not darkened where they're half transparent, as a grade receives them.
    pub fn bare_rgba(&self) -> Vec<u8> {
        self.px.iter().flat_map(|p| {
            let a = p[3].max(1e-6);
            [p[0] / a, p[1] / a, p[2] / a, p[3]].map(|v| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8)
        }).collect()
    }

    /// Fitted inside `w`×`h` and centred, transparent around it.
    pub fn fit(self, w: usize, h: usize) -> Img {
        if (self.w, self.h) == (w, h) || self.w == 0 || self.h == 0 {
            return self;
        }
        let k = (w as f32 / self.w as f32).min(h as f32 / self.h as f32);
        let Spot { x, y, w: fw, h: fh } = Spot::fit((self.w, self.h), (w, h));
        self.laid(w, h, k, [x, y, fw, fh].map(|v| v as f32))
    }

    /// Filling `w`×`h`, centred: what doesn't fit is cut off.
    pub fn fill(self, w: usize, h: usize) -> Img {
        if (self.w, self.h) == (w, h) || self.w == 0 || self.h == 0 {
            return self;
        }
        let k = (w as f32 / self.w as f32).max(h as f32 / self.h as f32);
        let (fw, fh) = cover((self.w, self.h), (w, h));
        // Whole pixels, so a picture that's only cut stays sharp.
        self.laid(w, h, k, [-(((fw - w) / 2) as f32), -(((fh - h) / 2) as f32), fw as f32, fh as f32])
    }

    /// Scaled by `k` onto a clear `w`×`h`, where it takes the place `[left, top, width, height]`.
    fn laid(&self, w: usize, h: usize, k: f32, [ox, oy, fw, fh]: [f32; 4]) -> Img {
        // Shrinking averages several samples per pixel, so fine detail doesn't shimmer.
        let n = (1.0 / k).ceil().clamp(1.0, 8.0) as usize;
        let mut out = Img::new(w, h);
        par_rows(&mut out.px, w, |y, row| {
            for (x, p) in row.iter_mut().enumerate() {
                let (x, y) = (x as f32 - ox, y as f32 - oy);
                if x < 0.0 || y < 0.0 || x >= fw || y >= fh {
                    continue;
                }
                let at = |v: f32, i: usize, max: usize| ((v + (i as f32 + 0.5) / n as f32) / k - 0.5).clamp(0.0, (max - 1) as f32);
                for j in 0..n {
                    for i in 0..n {
                        let c = self.sample(at(x, i, self.w), at(y, j, self.h));
                        (0..4).for_each(|m| p[m] += c[m] / (n * n) as f32);
                    }
                }
            }
        });
        out
    }

    /// With a grade applied, transparency kept, and what the grade cuts out gone.
    /// `spot`: where the clip's own frame is in it, which windows and masks go by.
    pub fn graded(self, g: &Grade, spot: Spot, t: i64) -> Img {
        // Midtone detail looks at what's around each pixel. Beside a clear part that's not black: go on as the picture ends.
        let r = spot.h * 24 / 1080 + 1;
        let around = (g.nodes().any(|n| n.detail != 0.0 && !n.off) && !self.solid()).then(|| blur(&self, r, r));
        let row_of = |y: usize| around.as_ref().map(|a| &a.px[y * a.w..]);
        let mut rgba = vec![0u8; self.px.len() * 4];
        par_chunks(&mut rgba, self.w * 4, |y, row| {
            for (x, (o, p)) in row.chunks_exact_mut(4).zip(&self.px[y * self.w..]).enumerate() {
                let p = if p[3] > 0.0 { p } else { row_of(y).map_or(p, |r| &r[x]) };
                let a = if p[3] > 0.0 { p[3] } else { f32::INFINITY };
                (0..3).for_each(|c| o[c] = ((p[c] / a).clamp(0.0, 1.0) * 255.0 + 0.5) as u8);
                o[3] = 255;
            }
        });
        g.apply_cut(&mut rgba, self.w, spot, t);
        let mut out = self;
        let w = out.w;
        par_rows(&mut out.px, w, |y, row| {
            for (p, g) in row.iter_mut().zip(rgba[y * w * 4..].chunks_exact(4)) {
                p[3] *= g[3] as f32 / 255.0;
                (0..3).for_each(|c| p[c] = g[c] as f32 / 255.0 * p[3]);
            }
        });
        out
    }

    /// Bilinear sample in pixel coordinates; transparent outside the image.
    pub fn sample(&self, x: f32, y: f32) -> [f32; 4] {
        let (x0, y0) = (x.floor(), y.floor());
        let (fx, fy) = (x - x0, y - y0);
        let get = |xi: f32, yi: f32| {
            if xi < 0.0 || yi < 0.0 || xi >= self.w as f32 || yi >= self.h as f32 { [0.0; 4] } else { self.px[yi as usize * self.w + xi as usize] }
        };
        let (a, b, c, d) = (get(x0, y0), get(x0 + 1.0, y0), get(x0, y0 + 1.0), get(x0 + 1.0, y0 + 1.0));
        std::array::from_fn(|i| (a[i] * (1.0 - fx) + b[i] * fx) * (1.0 - fy) + (c[i] * (1.0 - fx) + d[i] * fx) * fy)
    }

    /// NV12 (BT.709 limited range) at `w`×`h`, over black, for the encoder.
    /// Limited-range BT.709 NV12 of `w`×`h`, the picture fitted inside with black bars if its shape differs.
    pub fn to_nv12(&self, w: usize, h: usize) -> Vec<u8> {
        if (self.w, self.h) != (w, h) {
            return self.clone().fit(w, h).to_nv12(w, h);
        }
        nv12(w, h, |i| [self.px[i][0], self.px[i][1], self.px[i][2]])
    }
}

/// `to_nv12` straight from RGBA bytes.
pub fn rgba_to_nv12(rgba: &[u8], w: usize, h: usize) -> Vec<u8> {
    let px = rgba.as_chunks::<4>().0;
    nv12(w, h, |i| [px[i][0], px[i][1], px[i][2]].map(|v| v as f32 / 255.0))
}

fn nv12(w: usize, h: usize, px: impl Fn(usize) -> [f32; 3] + Sync) -> Vec<u8> {
    let luma = |p: [f32; 3]| 0.2126 * p[0] + 0.7152 * p[1] + 0.0722 * p[2];
    let mut out = vec![0u8; w * h * 3 / 2];
    let (ys, uvs) = out.split_at_mut(w * h);
    par_chunks(ys, w, |y, row| {
        for (x, o) in row.iter_mut().enumerate() {
            *o = (16.5 + 219.0 * luma(px(y * w + x)).clamp(0.0, 1.0)) as u8;
        }
    });
    // Chroma: the mean of each 2x2 block.
    par_chunks(uvs, w, |y, row| {
        for (x, o) in row.chunks_exact_mut(2).enumerate() {
            let i = 2 * y * w + 2 * x;
            let four = [px(i), px(i + 1), px(i + w), px(i + w + 1)];
            let m: [f32; 3] = std::array::from_fn(|c| (four[0][c] + four[1][c] + four[2][c] + four[3][c]) / 4.0);
            let l = luma(m);
            o[0] = (128.5 + 224.0 * ((m[2] - l) / 1.8556).clamp(-0.5, 0.5)) as u8;
            o[1] = (128.5 + 224.0 * ((m[0] - l) / 1.5748).clamp(-0.5, 0.5)) as u8;
        }
    });
    out
}

thread_local! {
    /// How many threads this thread's picture work may use; 0: every core.
    static SHARE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub fn cores() -> usize {
    std::thread::available_parallelism().map_or(4, |n| n.get())
}

/// Threads to split one picture's work over. A render works on many pictures at once and gives each a share.
pub fn threads() -> usize {
    match SHARE.get() {
        0 => cores(),
        n => n,
    }
}

pub fn set_threads(n: usize) {
    SHARE.set(n);
}

/// Run `f(y, row)` over the image rows on all cores.
pub fn par_rows(px: &mut [[f32; 4]], w: usize, f: impl Fn(usize, &mut [[f32; 4]]) + Sync) {
    par_chunks(px, w, f);
}

pub fn par_chunks<T: Send>(px: &mut [T], w: usize, f: impl Fn(usize, &mut [T]) + Sync) {
    if w == 0 || px.is_empty() {
        return;
    }
    let (h, threads) = (px.len().div_ceil(w), threads());
    if threads == 1 {
        return px.chunks_mut(w).enumerate().for_each(|(y, row)| f(y, row));
    }
    // Small shares, taken as threads get free: some rows are more work than others, and some cores are slower.
    let per = h.div_ceil(threads * 4).max(1);
    let shares = std::sync::Mutex::new(px.chunks_mut(per * w).enumerate());
    let work = || loop {
        let next = shares.lock().unwrap_or_else(|p| p.into_inner()).next();
        let Some((i, share)) = next else { break };
        share.chunks_mut(w).enumerate().for_each(|(j, row)| f(i * per + j, row));
    };
    std::thread::scope(|s| (0..threads.min(h.div_ceil(per))).for_each(|_| drop(s.spawn(work))));
}

thread_local! {
    /// Room for rows: that many threads asking for memory row by row wait for each other.
    static ROW: std::cell::Cell<[Vec<[f32; 4]>; 4]> = const { std::cell::Cell::new([const { Vec::new() }; 4]) };
}

/// Three passes of a running-sum box blur along a row (close to a Gaussian), edges clamped. `part`: how much of the pixel after
/// the last one counts too, on both sides.
fn blur_row(row: &mut [[f32; 4]], src: &mut Vec<[f32; 4]>, (r, part): (usize, f32)) {
    let w = row.len();
    if (r == 0 && part == 0.0) || w < 2 {
        return;
    }
    let n = 1.0 / ((2 * r + 1) as f32 + 2.0 * part);
    for _ in 0..3 {
        // The row with its ends going on, so nothing has to be checked on the way.
        src.clear();
        src.resize(r + 1, row[0]);
        src.extend_from_slice(row);
        src.resize(w + 2 * r + 2, row[w - 1]);
        let mut sum = src[1..2 * r + 2].iter().fold([0f32; 4], |s, p| std::array::from_fn(|c| s[c] + p[c]));
        for (((o, before), sub), add) in row.iter_mut().zip(&src[..]).zip(&src[1..]).zip(&src[2 * r + 2..]) {
            *o = std::array::from_fn(|c| (sum[c] + part * (before[c] + add[c])) * n);
            sum = std::array::from_fn(|c| sum[c] + add[c] - sub[c]);
        }
    }
}

/// One such pass down the lines of `src`, which begin with line `from` of a picture `h` high, for the lines `to` on in `out`.
#[allow(clippy::too_many_arguments)]
fn blur_down(src: &[[f32; 4]], from: usize, out: &mut [[f32; 4]], to: usize, w: usize, h: usize, sum: &mut Vec<[f32; 4]>, (r, part): (usize, f32)) {
    let line = |y: isize| &src[(y.clamp(0, h as isize - 1) as usize - from) * w..][..w];
    let r = r as isize;
    sum.clear();
    sum.resize(w, [0.0; 4]);
    for y in to as isize - r..=to as isize + r {
        sum.iter_mut().zip(line(y)).for_each(|(s, p)| (0..4).for_each(|c| s[c] += p[c]));
    }
    let n = 1.0 / ((2 * r + 1) as f32 + 2.0 * part);
    for (y, out) in out.chunks_exact_mut(w).enumerate() {
        let y = (to + y) as isize;
        let (before, sub, add) = (line(y - r - 1), line(y - r), line(y + r + 1));
        for ((((o, s), b), sub), add) in out.iter_mut().zip(sum.iter_mut()).zip(before).zip(sub).zip(add) {
            *o = std::array::from_fn(|c| (s[c] + part * (b[c] + add[c])) * n);
            (0..4).for_each(|c| s[c] += add[c] - sub[c]);
        }
    }
}

/// Both ways, a band of lines at a time: that stays in the processor's own memory, where whole pictures don't fit. Bands are always
/// as high, so the result doesn't depend on the number of threads.
fn boxes(img: &Img, x: (usize, f32), y: (usize, f32)) -> Img {
    const BAND: usize = 96;
    let (w, h) = (img.w, img.h);
    let mut out = Img::new(w, h);
    let still = y == (0, 0.0);
    par_chunks(&mut out.px, w * BAND, |band, out| {
        let (a, b) = (band * BAND, band * BAND + out.len() / w);
        let mut room = ROW.take();
        if still {
            out.copy_from_slice(&img.px[a * w..b * w]);
            out.chunks_exact_mut(w).for_each(|row| blur_row(row, &mut room[0], x));
        } else {
            // What each pass needs of the one before it.
            let near = |k: usize| (a.saturating_sub(k * (y.0 + 1)), (b + k * (y.0 + 1)).min(h));
            let [line, first, second, third] = &mut room;
            let (n3, n2, n1) = (near(3), near(2), near(1));
            first.clear();
            first.extend_from_slice(&img.px[n3.0 * w..n3.1 * w]);
            first.chunks_exact_mut(w).for_each(|row| blur_row(row, line, x));
            second.resize((n2.1 - n2.0) * w, [0.0; 4]);
            blur_down(first, n3.0, second, n2.0, w, h, line, y);
            third.resize((n1.1 - n1.0) * w, [0.0; 4]);
            blur_down(second, n2.0, third, n1.0, w, h, line, y);
            blur_down(third, n1.0, out, a, w, h, line, y);
        }
        ROW.set(room);
    });
    out
}

pub fn blur(img: &Img, rx: usize, ry: usize) -> Img {
    // A wide blur leaves nothing that a smaller picture couldn't hold: made there, and that enlarged.
    let less = |r: usize| (r / 6).clamp(1, 4);
    let (kx, ky) = (less(rx), less(ry));
    let small = (kx, ky) != (1, 1);
    // As wide as asked for, counting what making it smaller and larger blurs already.
    let there = |r: usize, k: usize| {
        if k == 1 {
            return (r, 0.0);
        }
        let k2 = (k * k) as f32;
        let v = ((r * (r + 1)) as f32 / k2 - 0.25) / 3.0;
        let n = (((1.0 + 12.0 * v).sqrt() - 1.0) / 2.0).floor();
        (n as usize, ((2.0 * n + 1.0) * (v - n * (n + 1.0) / 3.0) / (2.0 * ((n + 1.0) * (n + 1.0) - v))).max(0.0))
    };
    let (x, y) = (there(rx, kx), there(ry, ky));
    if small { fine(&boxes(&coarse(img, kx, ky), x, y), img.w, img.h, kx, ky) } else { boxes(img, x, y) }
}

/// `kx` times narrower and `ky` times lower; past its edges a picture goes on as it ends.
fn coarse(img: &Img, kx: usize, ky: usize) -> Img {
    let mut out = Img::new(img.w.div_ceil(kx), img.h.div_ceil(ky));
    let (w, n) = (out.w, 1.0 / (kx * ky) as f32);
    par_rows(&mut out.px, w, |y, row| {
        for j in 0..ky {
            let from = (y * ky + j).min(img.h - 1) * img.w;
            let line = &img.px[from..from + img.w];
            for (o, part) in row.iter_mut().zip(line.chunks(kx)) {
                part.iter().for_each(|p| (0..4).for_each(|c| o[c] += p[c] * n));
                let (last, missing) = (part[part.len() - 1], (kx - part.len()) as f32 * n);
                if missing > 0.0 {
                    (0..4).for_each(|c| o[c] += last[c] * missing);
                }
            }
        }
    });
    out
}

/// Back to `w`x`h` from `coarse`, evenly from pixel to pixel.
fn fine(img: &Img, w: usize, h: usize, kx: usize, ky: usize) -> Img {
    let place = |i: usize, k: usize, n: usize| {
        let at = (i as f32 + 0.5) / k as f32 - 0.5;
        let from = (at.max(0.0) as usize).min(n.saturating_sub(2));
        (from, (from + 1).min(n - 1), at - from as f32) // on along the same slope past the outer ones
    };
    let mut out = Img::new(w, h);
    par_rows(&mut out.px, w, |y, row| {
        let (a, b, k) = place(y, ky, img.h);
        let (a, b) = (&img.px[a * img.w..][..img.w], &img.px[b * img.w..][..img.w]);
        let mut room = ROW.take();
        let line = &mut room[0];
        line.clear();
        line.extend(a.iter().zip(b).map(|(a, b)| -> [f32; 4] { std::array::from_fn(|c| a[c] + (b[c] - a[c]) * k) }));
        for (x, o) in row.iter_mut().enumerate() {
            let (a, b, k) = place(x, kx, img.w);
            let (a, b) = (line[a], line[b]);
            *o = std::array::from_fn(|c| (a[c] + (b[c] - a[c]) * k).max(0.0));
        }
        ROW.set(room);
    });
    out
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Hash, Serialize, Deserialize)]
pub enum Blend {
    #[default]
    Normal,
    Add,
    Multiply,
    Screen,
    Darken,
    Lighten,
    Difference,
    Overlay,
    SoftLight,
    HardLight,
    ColorDodge,
    ColorBurn,
    Subtract,
}

impl Blend {
    pub const ALL: [Blend; 13] = [
        Blend::Normal,
        Blend::Add,
        Blend::Subtract,
        Blend::Multiply,
        Blend::Screen,
        Blend::Overlay,
        Blend::SoftLight,
        Blend::HardLight,
        Blend::ColorDodge,
        Blend::ColorBurn,
        Blend::Darken,
        Blend::Lighten,
        Blend::Difference,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Blend::Normal => "Normal",
            Blend::Add => "Add",
            Blend::Multiply => "Multiply",
            Blend::Screen => "Screen",
            Blend::Darken => "Darken",
            Blend::Lighten => "Lighten",
            Blend::Difference => "Difference",
            Blend::Overlay => "Overlay",
            Blend::SoftLight => "Soft Light",
            Blend::HardLight => "Hard Light",
            Blend::ColorDodge => "Color Dodge",
            Blend::ColorBurn => "Color Burn",
            Blend::Subtract => "Subtract",
        }
    }

    /// `f` on `b`, both solid.
    pub fn solid(self, b: f32, f: f32) -> f32 {
        match self {
            Blend::Add => (b + f).min(1.0),
            Blend::Multiply => b * f,
            Blend::Screen => b + f - b * f,
            Blend::Darken => b.min(f),
            Blend::Lighten => b.max(f),
            Blend::Difference => (b - f).abs(),
            _ => self.colors(b, f),
        }
    }

    /// The modes that are defined on plain colours (0..1): `f` on `b`.
    fn colors(self, b: f32, f: f32) -> f32 {
        let hard = |b: f32, f: f32| if f <= 0.5 { 2.0 * b * f } else { 1.0 - 2.0 * (1.0 - b) * (1.0 - f) };
        match self {
            Blend::Overlay => hard(f, b),
            Blend::HardLight => hard(b, f),
            Blend::SoftLight if f <= 0.5 => b - (1.0 - 2.0 * f) * b * (1.0 - b),
            Blend::SoftLight => {
                let d = if b <= 0.25 { ((16.0 * b - 12.0) * b + 4.0) * b } else { b.sqrt() };
                b + (2.0 * f - 1.0) * (d - b)
            }
            Blend::ColorDodge if b <= 0.0 => 0.0,
            Blend::ColorDodge if f >= 1.0 => 1.0,
            Blend::ColorDodge => (b / (1.0 - f)).min(1.0),
            Blend::ColorBurn if b >= 1.0 => 1.0,
            Blend::ColorBurn if f <= 0.0 => 0.0,
            Blend::ColorBurn => 1.0 - ((1.0 - b) / f).min(1.0),
            Blend::Subtract => (b - f).max(0.0),
            _ => f,
        }
    }
}

/// `fg` over `bg` with a blend mode (premultiplied formulas), scaled by `amount` and the mask's alpha.
pub fn merge(bg: Img, fg: &Img, mode: Blend, amount: f32, mask: Option<&Img>) -> Img {
    let mut out = bg;
    let w = out.w;
    par_rows(&mut out.px, w, |y, row| {
        for (x, o) in row.iter_mut().enumerate() {
            let (b, f) = (*o, fg.px[y * w + x]);
            if f == [0.0; 4] {
                continue; // nothing there: every mode leaves the background
            }
            let k = amount * mask.map_or(1.0, |m| m.px[y * w + x][3]);
            if k <= 0.0 {
                continue;
            }
            let (ba, fa) = (b[3], f[3]);
            let mut d = [0f32; 4];
            for c in 0..3 {
                let (bc, fc) = (b[c], f[c]);
                d[c] = match mode {
                    Blend::Normal => fc + bc * (1.0 - fa),
                    Blend::Add => bc + fc,
                    Blend::Multiply => bc * fc + fc * (1.0 - ba) + bc * (1.0 - fa),
                    Blend::Screen => bc + fc - bc * fc,
                    Blend::Darken => (fc + bc * (1.0 - fa)).min(bc + fc * (1.0 - ba)),
                    Blend::Lighten => (fc + bc * (1.0 - fa)).max(bc + fc * (1.0 - ba)),
                    Blend::Difference => bc + fc - 2.0 * (fc * ba).min(bc * fa),
                    _ => {
                        let plain = |c: f32, a: f32| if a > 0.0 { (c / a).clamp(0.0, 1.0) } else { 0.0 };
                        fc * (1.0 - ba) + bc * (1.0 - fa) + ba * fa * mode.colors(plain(bc, ba), plain(fc, fa))
                    }
                };
            }
            d[3] = fa + ba - fa * ba;
            *o = std::array::from_fn(|c| b[c] + k * (d[c] - b[c]));
        }
    });
    out
}

/// `processed` where the mask is opaque, `orig` where it's clear.
fn masked(orig: &Img, processed: Img, mask: Option<&Img>) -> Img {
    let Some(m) = mask else { return processed };
    let mut out = processed;
    let w = out.w;
    par_rows(&mut out.px, w, |y, row| {
        for (x, p) in row.iter_mut().enumerate() {
            let (k, o) = (m.px[y * w + x][3], &orig.px[y * w + x]);
            *p = std::array::from_fn(|c| o[c] + k * (p[c] - o[c]));
        }
    });
    out
}

/// `f`'s work on `src`, kept to the mask if there is one (only then is the original still needed).
fn filtered(src: Img, mask: Option<Rc<Img>>, f: impl FnOnce(Img) -> Img) -> Img {
    match mask {
        None => f(src),
        Some(m) => {
            let out = f(src.clone());
            masked(&src, out, Some(&m))
        }
    }
}

// ---- nodes ----------------------------------------------------------------------------------

/// Outline of a rectangle (half-size `hw` x `hh`, centred on 0,0) with corners of radius `r` following
/// |x|^n + |y|^n = r^n: n = 2 gives circular corners, n = 4 squircle corners. Clockwise from the top
/// right, `steps` points per corner.
pub fn rounded_outline(hw: f32, hh: f32, r: f32, n: f32, steps: usize) -> Vec<[f32; 2]> {
    let (hw, hh) = (hw.max(0.0), hh.max(0.0)); // a clip thinner than its border has less than no width
    let r = r.clamp(0.0, hw.min(hh));
    let mut out = Vec::with_capacity(4 * (steps + 1));
    // Corner centres, with the quarter each corner turns through (starting angle in quarter turns).
    for (k, (sx, sy)) in [(1.0f32, -1.0f32), (1.0, 1.0), (-1.0, 1.0), (-1.0, -1.0)].into_iter().enumerate() {
        let c = [sx * (hw - r), sy * (hh - r)];
        for i in 0..=steps {
            let a = (k as f32 - 1.0 + i as f32 / steps as f32) * std::f32::consts::FRAC_PI_2;
            let (cos, sin) = (a.cos(), a.sin());
            // Superellipse point: sign(cos)|cos|^(2/n), sign(sin)|sin|^(2/n).
            let e = 2.0 / n;
            let q = [c[0] + r * cos.signum() * cos.abs().powf(e), c[1] + r * sin.signum() * sin.abs().powf(e)];
            // Where a corner fills the whole side (a pill), its end and the next corner's start meet only up to
            // rounding: such a tiny edge points any way, and anti-aliasing turns it into a long spike.
            if out.last().is_none_or(|l: &[f32; 2]| (l[0] - q[0]).hypot(l[1] - q[1]) > 0.01) {
                out.push(q);
            }
        }
    }
    while out.len() > 1 && (out[0][0] - out[out.len() - 1][0]).hypot(out[0][1] - out[out.len() - 1][1]) <= 0.01 {
        out.pop();
    }
    out
}

/// A part of the clip's Inspector settings, for its reset buttons.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FxPart {
    Transform,
    Crop,
    Opacity,
}

/// The Edit page inspector's picture settings for a clip: crop (fractions cut from left, right, top,
/// bottom), then transform, then opacity.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClipFx {
    pub xform: Xform,
    pub crop: [f32; 4],
    pub opacity: f32,
}

impl Default for ClipFx {
    fn default() -> Self {
        Self { xform: Xform::default(), crop: [0.0; 4], opacity: 1.0 }
    }
}

impl ClipFx {
    /// It changes nothing.
    pub fn is_still(&self) -> bool {
        self.xform.is_still() && self.crop == [0.0; 4] && self.opacity == 1.0
    }
}

/// Where a picture sits in a bigger one, in pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spot {
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
}

impl Spot {
    pub fn all(w: usize, h: usize) -> Self {
        Self { x: 0, y: 0, w, h }
    }

    /// `size` fitted inside `into` and centred.
    pub fn fit(size: (usize, usize), into: (usize, usize)) -> Self {
        let k = (into.0 as f32 / size.0.max(1) as f32).min(into.1 as f32 / size.1.max(1) as f32);
        let (w, h) = (((size.0 as f32 * k).round() as usize).max(1), ((size.1 as f32 * k).round() as usize).max(1));
        Self { x: into.0.saturating_sub(w) / 2, y: into.1.saturating_sub(h) / 2, w, h }
    }
}

/// How big `size` is once it fills `into`.
pub fn cover(size: (usize, usize), into: (usize, usize)) -> (usize, usize) {
    let k = (into.0 as f32 / size.0.max(1) as f32).max(into.1 as f32 / size.1.max(1) as f32);
    (((size.0 as f32 * k).round() as usize).max(into.0), ((size.1 as f32 * k).round() as usize).max(into.1))
}

/// Close enough in shape that one fills the other without bars worth seeing.
pub fn same_shape(a: (usize, usize), b: (usize, usize)) -> bool {
    ((a.0 * b.1.max(1)) as f32 / (a.1 * b.0).max(1) as f32 - 1.0).abs() < 0.01
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Xform {
    pub center: [f32; 2],
    pub size: f32,
    /// How much wider than high it gets: the width is `size * aspect`, the height `size`.
    #[serde(default = "one", skip_serializing_if = "is_one")]
    pub aspect: f32,
    /// A size across and one down, used instead of `size` and `aspect`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sizes: Option<[f32; 2]>,
    pub angle: f32,
    pub flip_h: bool,
    pub flip_v: bool,
}

fn one() -> f32 {
    1.0
}

fn is_one(v: &f32) -> bool {
    *v == 1.0
}

impl Default for Xform {
    fn default() -> Self {
        Self { center: [0.5, 0.5], size: 1.0, aspect: 1.0, sizes: None, angle: 0.0, flip_h: false, flip_v: false }
    }
}

impl Xform {
    /// It leaves the picture as it is, whichever way its size is set.
    pub fn is_still(&self) -> bool {
        self.scale() == [1.0; 2] && Xform { size: 1.0, aspect: 1.0, sizes: None, ..self.clone() } == Xform::default()
    }

    /// Its size across and down.
    pub fn scale(&self) -> [f32; 2] {
        self.sizes.unwrap_or([self.size * self.aspect, self.size])
    }

    /// Scale, rotate (degrees, counter-clockwise) and flip about the image centre, then move it to `center`.
    pub fn matrix(&self, w: usize, h: usize) -> Mat3 {
        let (w, h) = (w as f64, h as f64);
        let a = -(self.angle as f64).to_radians(); // y points down, so negate for counter-clockwise
        let [sx, sy] = self.scale().map(f64::from);
        let (sx, sy) = (if self.flip_h { -sx } else { sx }, if self.flip_v { -sy } else { sy });
        let r = [a.cos() * sx, -a.sin() * sy, 0., a.sin() * sx, a.cos() * sy, 0., 0., 0., 1.];
        let m = mul(&translate(self.center[0] as f64 * w, self.center[1] as f64 * h), &mul(&r, &translate(-w / 2.0, -h / 2.0)));
        let c = [w, 0., 0., 0., h, 0., 0., 0., 1.];
        mul(&invert(&c).unwrap(), &mul(&m, &c))
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Shape {
    pub center: [f32; 2],
    /// Width and height in units of image height.
    pub size: [f32; 2],
    pub corner: f32,
    pub softness: f32,
    pub angle: f32,
    pub invert: bool,
    /// Rectangle corners as squircles (|x|^4 + |y|^4) instead of circular arcs.
    #[serde(default)]
    pub squircle: bool,
}

impl Default for Shape {
    fn default() -> Self {
        Self { center: [0.5, 0.5], size: [0.5, 0.5], corner: 0.0, softness: 0.0, angle: 0.0, invert: false, squircle: false }
    }
}

impl Shape {
    /// How much of pixel (x, y) of a `w`×`h` picture the shape covers, 0..1.
    pub fn coverage(&self, w: usize, h: usize, ellipse: bool) -> impl Fn(usize, usize) -> f32 + Sync + '_ {
        let cover = self.cover(w, h, ellipse);
        move |x, y| cover(x as f32 + 0.5, y as f32 + 0.5)
    }

    /// The same at any spot, in pixels.
    pub fn cover(&self, w: usize, h: usize, ellipse: bool) -> impl Fn(f32, f32) -> f32 + Sync + '_ {
        let (hf, a) = (h as f32, self.angle.to_radians());
        let (sin, cos) = a.sin_cos();
        let half = [self.size[0] / 2.0, self.size[1] / 2.0];
        let soft = self.softness.max(1.0 / hf);
        move |x, y| {
            let d = [(x - self.center[0] * w as f32) / hf, (y - self.center[1] * hf) / hf];
            let q = [d[0] * cos - d[1] * sin, d[0] * sin + d[1] * cos];
            let dist = if ellipse {
                let k = ((q[0] / half[0].max(1e-6)).powi(2) + (q[1] / half[1].max(1e-6)).powi(2)).sqrt();
                (k - 1.0) * half[0].min(half[1]).max(1e-6)
            } else {
                let r = self.corner.min(half[0]).min(half[1]).max(0.0);
                let e = [q[0].abs() - half[0] + r, q[1].abs() - half[1] + r];
                let (ex, ey) = (e[0].max(0.0), e[1].max(0.0));
                // Distance to the corner: the 2-norm for a circular corner, the 4-norm for a squircle.
                let corner = if self.squircle { (ex.powi(4) + ey.powi(4)).sqrt().sqrt() } else { ex.hypot(ey) };
                corner + e[0].max(e[1]).min(0.0) - r
            };
            let c = (0.5 - dist / soft).clamp(0.0, 1.0);
            if self.invert { 1.0 - c } else { c }
        }
    }

    /// White, with the shape's coverage as alpha.
    pub(crate) fn render(&self, w: usize, h: usize, ellipse: bool) -> Img {
        let mut out = Img::new(w, h);
        let cover = self.coverage(w, h, ellipse);
        par_rows(&mut out.px, w, |y, row| row.iter_mut().enumerate().for_each(|(x, p)| *p = [cover(x, y); 4]));
        out
    }
}

/// A mask with a corner wherever it's clicked.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Polygon {
    /// Corners in order, 0..1 of the picture, before `xform`.
    pub points: Vec<[f32; 2]>,
    /// The points at some moments, moving in straight lines between them; each has as many as `points`, which only
    /// counts while this is empty.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub keys: BTreeMap<i64, Vec<[f32; 2]>>,
    /// Still being drawn: it hides nothing yet.
    pub open: bool,
    /// Curves through the points instead of straight lines.
    pub smooth: bool,
    /// With `smooth`: rounder curves that are drawn towards the points instead of going through them.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub spline: bool,
    pub xform: Xform,
    pub softness: f32,
    pub invert: bool,
}

impl Default for Polygon {
    fn default() -> Self {
        Self { points: Vec::new(), keys: BTreeMap::new(), open: true, smooth: false, spline: false, xform: Xform::default(), softness: 0.0, invert: false }
    }
}

impl Polygon {
    /// The points at `t`.
    pub fn shape_at(&self, t: i64) -> Vec<[f32; 2]> {
        match (self.keys.range(..=t).next_back(), self.keys.range(t..).next()) {
            (Some((a, from)), Some((b, to))) if a < b => {
                let k = (t - a) as f32 / (b - a) as f32;
                from.iter().zip(to).map(|(p, q)| lerp(*p, *q, k)).collect()
            }
            (Some((_, s)), _) | (_, Some((_, s))) => s.clone(),
            _ => self.points.clone(),
        }
    }

    /// Every shape it has.
    fn shapes(&mut self) -> impl Iterator<Item = &mut Vec<[f32; 2]>> {
        std::iter::once(&mut self.points).chain(self.keys.values_mut())
    }

    /// Put point `i` at `to`: at `t`, once the shape has keys.
    pub fn move_point(&mut self, i: usize, to: [f32; 2], t: i64) {
        let mut now = self.shape_at(t);
        let Some(p) = now.get_mut(i) else { return };
        *p = to;
        if !self.keys.is_empty() {
            self.keys.insert(t, now.clone());
        }
        self.points = now; // what builds without shape keys show
    }

    /// A new point `k` of the way from point `i` to the next one, in every shape.
    pub fn add_point(&mut self, i: usize, k: f32) {
        for s in self.shapes().filter(|s| i < s.len()) {
            s.insert(i + 1, lerp(s[i], s[(i + 1) % s.len()], k));
        }
    }

    pub fn remove_point(&mut self, i: usize) {
        self.shapes().filter(|s| i < s.len()).for_each(|s| _ = s.remove(i));
    }

    /// Its outline where it is now, in normalised coordinates.
    pub fn outline(&self, w: usize, h: usize) -> Vec<[f32; 2]> {
        let (n, m) = (self.points.len(), self.xform.matrix(w, h));
        let place = |p: [f32; 2]| apply(&m, p.map(f64::from)).map(|v| v as f32);
        if !self.smooth || n < 3 {
            return self.points.iter().map(|p| place(*p)).collect();
        }
        let p = |i: usize| self.points[i % n];
        (0..n)
            .flat_map(|i| (0..12).map(move |k| (i, k as f32 / 12.0)))
            .map(|(i, t)| {
                // Catmull-Rom: through every point, heading from the one before to the one after.
                let (a, b, c, d) = (p(i + n - 1), p(i), p(i + 1), p(i + 2));
                if self.spline {
                    // A uniform cubic B-spline.
                    let u = 1.0 - t;
                    let k = [u * u * u, 3.0 * t * t * t - 6.0 * t * t + 4.0, -3.0 * t * t * t + 3.0 * t * t + 3.0 * t + 1.0, t * t * t];
                    return place(std::array::from_fn(|j| (k[0] * a[j] + k[1] * b[j] + k[2] * c[j] + k[3] * d[j]) / 6.0));
                }
                place(std::array::from_fn(|j| 0.5 * (2.0 * b[j] + (c[j] - a[j]) * t + (2.0 * a[j] - 5.0 * b[j] + 4.0 * c[j] - d[j]) * t * t + (3.0 * b[j] - a[j] - 3.0 * c[j] + d[j]) * t * t * t)))
            })
            .collect()
    }
}

fn lerp(a: [f32; 2], b: [f32; 2], k: f32) -> [f32; 2] {
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * k)
}

/// How much of each pixel lies inside the outlines (normalised), as the mean over them.
fn fill(outlines: &[Vec<[f32; 2]>], w: usize, h: usize) -> Img {
    const ROWS: usize = 4;
    let mut out = Img::new(w, h);
    let k = 1.0 / (ROWS * outlines.len().max(1)) as f32;
    par_rows(&mut out.px, w, |y, row| {
        let mut cross = Vec::new();
        for (o, s) in outlines.iter().flat_map(|o| (0..ROWS).map(move |s| (o, s))) {
            let at = y as f32 + (s as f32 + 0.5) / ROWS as f32;
            cross.clear();
            for i in 0..o.len() {
                let (a, b) = (o[i], o[(i + 1) % o.len()]);
                let (ay, by) = (a[1] * h as f32, b[1] * h as f32);
                if (ay <= at) != (by <= at) {
                    cross.push((a[0] + (b[0] - a[0]) * (at - ay) / (by - ay)) * w as f32);
                }
            }
            cross.sort_by(f32::total_cmp);
            for c in cross.chunks_exact(2) {
                let (x0, x1) = (c[0].clamp(0.0, w as f32), c[1].clamp(0.0, w as f32));
                for x in x0 as usize..(x1.ceil() as usize).min(w) {
                    let part = (x1.min(x as f32 + 1.0) - x0.max(x as f32)).max(0.0);
                    row[x].iter_mut().for_each(|v| *v += part * k);
                }
            }
        }
    });
    out
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Adapt {
    /// Always match the pattern from where tracking started.
    None,
    /// Re-take the pattern every frame (follows gradual changes, may drift).
    EveryFrame,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum PointOp {
    None,
    Stabilize,
    MatchMove,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PointTrack {
    pub center: [f32; 2],
    /// Half-size of the pattern and of the search area, in units of image height.
    pub pattern: [f32; 2],
    pub search: [f32; 2],
    pub channel: Channel,
    pub adapt: Adapt,
    pub operation: PointOp,
    /// Source time whose position counts as "home" for stabilise and match move.
    pub reference: Option<i64>,
    pub path: BTreeMap<i64, [f32; 2]>,
}

impl Default for PointTrack {
    fn default() -> Self {
        Self {
            center: [0.5, 0.5],
            pattern: [0.03, 0.03],
            search: [0.06, 0.06],
            channel: Channel::Luma,
            adapt: Adapt::None,
            operation: PointOp::None,
            reference: None,
            path: BTreeMap::new(),
        }
    }
}

impl PointTrack {
    pub fn pos(&self, t: i64) -> [f32; 2] {
        at(&self.path, t).unwrap_or(self.center)
    }

    pub fn home(&self) -> [f32; 2] {
        self.reference.and_then(|r| self.path.get(&r).copied()).unwrap_or(self.center)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum PlanarOp {
    Track,
    Steady,
    CornerPin,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Planar {
    /// The tracked area's corners in the reference frame.
    pub polygon: [[f32; 2]; 4],
    pub reference: Option<i64>,
    pub motion: Motion,
    pub channel: Channel,
    pub operation: PlanarOp,
    pub max_features: u32,
    /// Minimum feature spacing, in pixels of the tracking image.
    pub min_distance: f32,
    /// Corner strength, relative to the strongest corner (0..1).
    pub quality: f32,
    /// How far (pixels) a feature may stray from the fitted motion and still count.
    pub precision: f32,
    /// Reference frame → this frame, in normalised coordinates.
    pub track: BTreeMap<i64, Mat3>,
}

impl Default for Planar {
    fn default() -> Self {
        Self {
            polygon: [[0.35, 0.35], [0.65, 0.35], [0.65, 0.65], [0.35, 0.65]],
            reference: None,
            motion: Motion::Perspective,
            channel: Channel::Luma,
            operation: PlanarOp::Track,
            max_features: 200,
            min_distance: 8.0,
            quality: 0.02,
            precision: 1.5,
            track: BTreeMap::new(),
        }
    }
}

impl Planar {
    pub fn h(&self, t: i64) -> Mat3 {
        at(&self.track, t).unwrap_or(IDENTITY)
    }

    /// The polygon where it is at time `t`.
    pub fn quad(&self, t: i64) -> [[f32; 2]; 4] {
        let h = self.h(t);
        self.polygon.map(|p| apply(&h, [p[0] as f64, p[1] as f64]).map(|v| v as f32))
    }
}

/// The value at `t`, or the last one before it, or failing that the first one.
pub fn at<T: Copy>(map: &BTreeMap<i64, T>, t: i64) -> Option<T> {
    map.range(..=t).next_back().or_else(|| map.iter().next()).map(|(_, v)| *v)
}

/// The value at `t`, in between those of the two nearest frames (`at` steps from frame to frame).
pub fn tween<const N: usize, T: Copy + Into<f64>>(map: &BTreeMap<i64, [T; N]>, t: i64) -> Option<[f64; N]> {
    let a = map.range(..=t).next_back();
    let b = map.range(t..).next();
    let ((ta, a), (tb, b)) = (a.or(b)?, b.or(a)?);
    let k = if tb > ta { (t - ta) as f64 / (tb - ta) as f64 } else { 0.0 };
    Some(std::array::from_fn(|i| a[i].into() + (b[i].into() - a[i].into()) * k))
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Op {
    MediaIn,
    MediaOut,
    /// Another file's picture, running along with the clip: at the clip's time `t` it's at `t + shift`.
    Clip { path: std::path::PathBuf, shift: i64 },
    Background { color: [f32; 4] },
    Merge { mode: Blend, blend: f32, xform: Xform },
    Transform(Xform),
    Blur { size: [f32; 2], lock: bool },
    ColorCorrect { lift: f32, gamma: f32, gain: f32, contrast: f32, saturation: f32 },
    Rectangle(Shape),
    Ellipse(Shape),
    Polygon(Polygon),
    Tracker(PointTrack),
    PlanarTracker(Planar),
    PlanarTransform { tracker: Option<u32>, invert: bool },
    /// The clip's Edit page inspector settings (one per clip, just before Media Out).
    Inspector(ClipFx),
    /// A clip's fades ([src_in, in, src_out, out], see `timeline::fade_gain`). Added only for playback
    /// and renders (`Comp::with_fade`), never stored in a project.
    Fade([i64; 4]),
    /// Colour negative (alpha kept).
    Invert,
    /// Unsharp mask: adds back the difference from a blur of `size` (1080p pixels).
    Sharpen { amount: f32, size: f32 },
    /// Bright parts above `threshold`, blurred by `size` and added back `gain` times.
    Glow { size: f32, threshold: f32, gain: f32 },
    /// From `start` to `end` colour, along `angle` (degrees) or outwards from the centre.
    Gradient { start: [f32; 4], end: [f32; 4], radial: bool, angle: f32 },
    /// Cuts out colours near `key`: alpha ramps from `tolerance` to `tolerance + softness` of RGB distance;
    /// `spill` pulls the key colour out of what's left.
    ChromaKey { key: [f32; 3], tolerance: f32, softness: f32, spill: f32 },
    /// Keeps the brighter parts: alpha ramps from luma `low` to `high` (or the reverse).
    LumaKey { low: f32, high: f32, invert: bool },
    /// Darkens toward the corners from `size` (0 centre .. 1 corner) over `softness`.
    Vignette { amount: f32, size: f32, softness: f32 },
    /// Random per-frame noise in cells of `size` pixels.
    Grain { amount: f32, size: f32 },
    /// Mix of Background toward Foreground.
    Dissolve { mix: f32 },
    /// Converts between colour spaces (camera log ↔ working space ↔ display).
    ColorSpace(crate::cst::Cst),
    /// Any filter or generator of the effects library.
    Fx(Fx),
    Text(crate::text::Text),
    /// Cuts a person or thing out of its input.
    Smart(crate::smart::SmartMask),
    /// Shows the frame of its input with this number (0: the clip's first), which is what's keyed, and fills in what's between
    /// two frames. `count` is None until it's stored in a clip (see `Comp::settle`); it plays as it is till then.
    Stretch {
        #[serde(default)]
        frame: f32,
        fill: Fill,
        #[serde(default)]
        count: Option<Count>,
    },
    /// The last frames of its input together, older ones weaker.
    Trails {
        /// How many older frames, how many frames lie between two of them, and each one's strength against the one after it.
        echoes: f32,
        spacing: f32,
        strength: f32,
        #[serde(default)]
        mix: Mix,
        /// Frames a second of the clip, below zero when it plays backwards. Only set while playing and rendering
        /// (`Comp::paced`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fps: Option<(i64, i64)>,
    },
}

/// How `Op::Trails` puts its frames together.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum Mix {
    #[default]
    Average,
    Lighten,
    Behind,
}

/// The moments `Op::Trails` shows at `t`, the newest first.
fn past(op: &Op, t: i64) -> impl Iterator<Item = i64> + use<> {
    let (n, by, fps) = match op {
        Op::Trails { echoes, spacing, fps, .. } => (echoes.round().clamp(0.0, 10.0) as i64, spacing.round().clamp(1.0, 4.0) as i64, fps.unwrap_or((30, 1))),
        _ => (0, 1, (30, 1)),
    };
    (0..=n).map(move |k| t - k * by * SEC * fps.1 / fps.0)
}

/// What a Time Stretcher's frame numbers mean: frame 0 starts at `from`, and there are this many a second (as a fraction, below
/// zero in a clip played backwards).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Count {
    pub from: i64,
    /// Where the clip's last frame started when this was made.
    pub last: i64,
    pub fps: (i64, i64),
}

impl Count {
    fn at(&self, frame: f32) -> i64 {
        self.from.saturating_add((frame as f64 * (SEC * self.fps.1) as f64 / self.fps.0 as f64).round() as i64)
    }
}

/// The Inspector's crop and opacity.
/// What a crop leaves: left, right, top and bottom in pixels.
fn crop_px(f: &ClipFx, w: usize, h: usize) -> [usize; 4] {
    let side = |k: f32, size: usize| ((k * size as f32) as usize).min(size);
    [side(f.crop[0], w), w - side(f.crop[1], w), side(f.crop[2], h), h - side(f.crop[3], h)]
}

fn cropped(mut src: Img, f: &ClipFx) -> Img {
    let w = src.w;
    let [x0, x1, y0, y1] = crop_px(f, w, src.h);
    let k = f.opacity.clamp(0.0, 1.0);
    par_rows(&mut src.px, w, |y, row| {
        for (x, p) in row.iter_mut().enumerate() {
            *p = if x < x0 || x >= x1 || y < y0 || y >= y1 { [0.0; 4] } else { p.map(|c| c * k) };
        }
    });
    src
}

/// The value of a Time Stretcher that's keyed.
pub const FRAME: &str = "Source Frame";

/// A picture a composition needs: the clip's own one, or that of one of its `Op::Clip` nodes.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Need<'a> {
    pub node: Option<u32>,
    pub path: Option<&'a std::path::PathBuf>,
    /// The composition's time it's for; in the file it's at `at + shift`.
    pub at: i64,
    pub shift: i64,
    /// With the frame after it, to make the picture between the two.
    pub pair: bool,
}

/// A picture as it was decoded, or already worked on.
#[derive(Clone)]
pub enum Source<'a> {
    Raw(&'a Frame),
    Made(Rc<Img>),
}

impl Source<'_> {
    fn img(&self, w: usize, h: usize) -> Rc<Img> {
        match self {
            Source::Raw(f) => Rc::new(Img::from_rgba(&f.rgba, f.width, f.height).fit(w, h)),
            Source::Made(i) if (i.w, i.h) != (w, h) => Rc::new(Img::clone(i).fit(w, h)),
            Source::Made(i) => i.clone(),
        }
    }
}

/// What a `Need` got.
pub struct Pic<'a> {
    pub node: Option<u32>,
    pub at: i64,
    pub pair: bool,
    pub img: Source<'a>,
    /// The composition's time the frame starts at.
    pub start: i64,
    /// The next frame, its start, and how far (0..1) `at` is on the way there.
    pub next: Option<(Source<'a>, i64, f32)>,
}

/// What a composition is rendered from: the size, and the pictures.
struct Given<'a> {
    w: usize,
    h: usize,
    pics: Vec<Pic<'a>>,
}

type Done = HashMap<u32, (Rc<Img>, usize)>;

pub fn smoothstep(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a).max(1e-6)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

pub fn luma(p: [f32; 4]) -> f32 {
    0.2126 * p[0] + 0.7152 * p[1] + 0.0722 * p[2]
}

/// Even, repeatable noise in -1..1 for a cell and frame.
pub fn noise(x: u32, y: u32, seed: u32) -> f32 {
    let mut h = x.wrapping_mul(0x9E37_79B1) ^ y.wrapping_mul(0x85EB_CA77) ^ seed.wrapping_mul(0xC2B2_AE3D);
    h ^= h >> 15;
    h = h.wrapping_mul(0x2C1B_3C6D);
    h ^= h >> 12;
    (h & 0xFFFF) as f32 / 32767.5 - 1.0
}

impl Op {
    /// It shows its input at other moments than the one it's asked for.
    fn other_times(&self) -> bool {
        matches!(self, Op::Stretch { .. } | Op::Trails { .. })
    }

    pub fn label(&self) -> &'static str {
        match self {
            Op::MediaIn | Op::Clip { .. } => "Media In",
            Op::MediaOut => "Media Out",
            Op::Background { .. } => "Background",
            Op::Merge { .. } => "Merge",
            Op::Transform(_) => "Transform",
            Op::Blur { .. } => "Blur",
            Op::ColorCorrect { .. } => "Color Correct",
            Op::Rectangle(_) => "Rectangle",
            Op::Ellipse(_) => "Ellipse",
            Op::Polygon(_) => "Polygon",
            Op::Tracker(_) => "Tracker",
            Op::PlanarTracker(_) => "Planar Tracker",
            Op::PlanarTransform { .. } => "Planar Transform",
            Op::Inspector(_) => "Inspector",
            Op::Fade(_) => "Fade",
            Op::Invert => "Invert",
            Op::Sharpen { .. } => "Sharpen",
            Op::Glow { .. } => "Glow",
            Op::Gradient { .. } => "Gradient",
            Op::ChromaKey { .. } => "Chroma Key",
            Op::LumaKey { .. } => "Luma Key",
            Op::Vignette { .. } => "Vignette",
            Op::Grain { .. } => "Film Grain",
            Op::Dissolve { .. } => "Dissolve",
            Op::ColorSpace(_) => "Color Space Transform",
            Op::Fx(f) => f.spec().map_or("Unknown Effect", |s| s.name),
            Op::Text(_) => "Text",
            Op::Smart(_) => "Smart Mask",
            Op::Stretch { .. } => "Time Stretcher",
            Op::Trails { .. } => "Trails",
        }
    }

    pub fn inputs(&self) -> &'static [&'static str] {
        match self {
            Op::Background { .. } | Op::Gradient { .. } | Op::Text(_) => &[],
            Op::MediaIn | Op::Clip { .. } | Op::Rectangle(_) | Op::Ellipse(_) | Op::Polygon(_) => &["Mask"],
            Op::Fx(f) => if f.spec().is_some_and(|s| s.group == Group::Generator) { &[] } else { &["Input", "Mask"] },
            Op::Invert | Op::Sharpen { .. } | Op::Glow { .. } | Op::Vignette { .. } | Op::Grain { .. } => &["Input", "Mask"],
            Op::ChromaKey { .. } | Op::LumaKey { .. } | Op::Smart(_) => &["Input"],
            Op::ColorSpace(_) => &["Input", "Mask"],
            Op::Dissolve { .. } => &["Background", "Foreground"],
            Op::MediaOut | Op::Transform(_) | Op::PlanarTransform { .. } | Op::Inspector(_) | Op::Fade(_) | Op::Stretch { .. } | Op::Trails { .. } => &["Input"],
            Op::Merge { .. } => &["Background", "Foreground", "Mask"],
            Op::Blur { .. } | Op::ColorCorrect { .. } => &["Input", "Mask"],
            Op::Tracker(_) | Op::PlanarTracker(_) => &["Background", "Foreground"],
        }
    }

    /// Makes a picture without being given one. A Media In takes a mask all the same, so its first input isn't its picture.
    pub fn is_source(&self) -> bool {
        self.inputs().is_empty() || matches!(self, Op::MediaIn | Op::Clip { .. })
    }

    /// Moves something, so it can have motion blur.
    pub fn moves(&self) -> bool {
        match self {
            Op::Transform(_) | Op::Merge { .. } | Op::Inspector(_) | Op::PlanarTransform { .. } | Op::Text(_) | Op::Rectangle(_) | Op::Ellipse(_) | Op::Polygon(_) => true,
            Op::Tracker(p) => p.operation != PointOp::None,
            Op::PlanarTracker(p) => p.operation != PlanarOp::Track,
            Op::Fx(f) => fx::placement(f, 0, 1.0).is_some(),
            _ => false,
        }
    }

    /// The values that can be animated, with a sensible slider range each.
    pub fn params(&mut self) -> Vec<Param<'_>> {
        let p = |name, value, lo, hi| Param { name, value, range: lo..=hi };
        match self {
            Op::Background { color: [r, g, b, a] } => vec![p("Red", r, 0.0, 1.0), p("Green", g, 0.0, 1.0), p("Blue", b, 0.0, 1.0), p("Alpha", a, 0.0, 1.0)],
            Op::Merge { blend, xform, .. } => std::iter::once(p("Blend", blend, 0.0, 1.0)).chain(xform_params(xform)).collect(),
            Op::Transform(x) => xform_params(x),
            Op::Inspector(f) => {
                let [l, r, t, b] = &mut f.crop;
                let mut v = xform_params(&mut f.xform);
                v.extend([p("Crop Left", l, 0.0, 1.0), p("Crop Right", r, 0.0, 1.0), p("Crop Top", t, 0.0, 1.0), p("Crop Bottom", b, 0.0, 1.0)]);
                v.push(p("Opacity", &mut f.opacity, 0.0, 1.0));
                v
            }
            // Locked, one size blurs both ways.
            Op::Blur { size: [x, y], lock } => {
                if *lock { vec![p("Size", x, 0.0, 200.0)] } else { vec![p("Size", x, 0.0, 200.0), p("Size Y", y, 0.0, 200.0)] }
            }
            Op::ColorCorrect { lift, gamma, gain, contrast, saturation } => {
                vec![p("Lift", lift, -0.5, 0.5), p("Gamma", gamma, 0.2, 4.0), p("Gain", gain, 0.0, 4.0), p("Contrast", contrast, 0.0, 3.0), p("Saturation", saturation, 0.0, 3.0)]
            }
            Op::Rectangle(s) => shape_params(s, true),
            Op::Ellipse(s) => shape_params(s, false),
            Op::Polygon(s) => {
                let mut v = xform_params(&mut s.xform);
                v.push(p("Soft edge", &mut s.softness, 0.0, 0.5));
                v
            }
            Op::Sharpen { amount, size } => vec![p("Amount", amount, 0.0, 5.0), p("Size", size, 0.5, 20.0)],
            Op::Glow { size, threshold, gain } => vec![p("Size", size, 0.0, 200.0), p("Threshold", threshold, 0.0, 1.0), p("Gain", gain, 0.0, 4.0)],
            Op::Gradient { angle, .. } => vec![p("Angle", angle, -360.0, 360.0)],
            Op::ChromaKey { tolerance, softness, spill, .. } => vec![p("Tolerance", tolerance, 0.0, 1.0), p("Softness", softness, 0.0, 1.0), p("Spill", spill, 0.0, 1.0)],
            Op::LumaKey { low, high, .. } => vec![p("Low", low, 0.0, 1.0), p("High", high, 0.0, 1.0)],
            Op::Vignette { amount, size, softness } => vec![p("Amount", amount, 0.0, 1.0), p("Size", size, 0.0, 1.5), p("Softness", softness, 0.0, 1.5)],
            Op::Grain { amount, size } => vec![p("Amount", amount, 0.0, 0.5), p("Size", size, 1.0, 8.0)],
            Op::Dissolve { mix } => vec![p("Mix", mix, 0.0, 1.0)],
            Op::Stretch { frame, .. } => vec![p(FRAME, frame, -1e6, 1e6)],
            Op::Trails { echoes, spacing, strength, .. } => vec![p("Echoes", echoes, 0.0, 10.0), p("Spacing", spacing, 1.0, 4.0), p("Strength", strength, 0.0, 1.0)],
            Op::Fx(f) => {
                let Some(s) = f.spec() else { return vec![] };
                // A file edited by hand, or from a version whose effect had fewer settings, gets the defaults.
                for d in s.params.iter().skip(f.v.len()) {
                    f.v.push(d.3);
                }
                s.params.iter().zip(&mut f.v).map(|(d, v)| p(d.0, v, d.1, d.2)).collect()
            }
            Op::Text(t) => {
                let ([cx, cy], [r, g, b, a]) = (&mut t.center, &mut t.color);
                vec![
                    p("Center X", cx, -1.0, 2.0), p("Center Y", cy, -3.0, 4.0), p("Size", &mut t.size, 0.01, 1.0), p("Tracking", &mut t.tracking, -0.5, 2.0),
                    p("Line Spacing", &mut t.leading, 0.5, 3.0), p("Opacity", &mut t.opacity, 0.0, 1.0), p("Write On", &mut t.write_on, 0.0, 1.0),
                    p("Red", r, 0.0, 1.0), p("Green", g, 0.0, 1.0), p("Blue", b, 0.0, 1.0), p("Alpha", a, 0.0, 1.0),
                    p("Outline", &mut t.outline, 0.0, 0.05), p("Shadow", &mut t.shadow, 0.0, 0.1), p("Padding", &mut t.padding, 0.0, 0.2),
                ]
            }
            Op::Smart(m) => vec![p("Refine Edge", &mut m.refine, 0.0, 1.0), p("Grow", &mut m.grow, -0.05, 0.05), p("Softness", &mut m.soft, 0.0, 50.0)],
            Op::MediaIn | Op::Clip { .. } | Op::MediaOut | Op::Tracker(_) | Op::PlanarTracker(_) | Op::PlanarTransform { .. } | Op::Fade(_) | Op::Invert | Op::ColorSpace(_) => vec![],
        }
    }

    /// (name, value) of every animatable value.
    pub fn values(&self) -> Vec<(&'static str, f32)> {
        self.clone().params().into_iter().map(|p| (p.name, *p.value)).collect()
    }

    /// `values` of a freshly added node of this kind.
    pub fn default_values(&self) -> Vec<(&'static str, f32)> {
        let fresh = match self {
            Op::Inspector(_) => Some(Op::Inspector(ClipFx::default())),
            Op::Fx(f) => f.spec().map(|s| Op::Fx(Fx::new(s))),
            _ => Self::catalog().into_iter().map(|c| c.1).find(|o| std::mem::discriminant(o) == std::mem::discriminant(self)),
        };
        let fresh = fresh.map(|mut o| {
            if let (Some(x), Some(_)) = (o.xform_mut(), self.clone().xform_mut().and_then(|x| x.sizes)) {
                x.sizes = Some([1.0; 2]);
            }
            o
        });
        fresh.map_or_else(Vec::new, |o| o.values())
    }

    /// The settings that place its picture, if it has them.
    pub fn xform_mut(&mut self) -> Option<&mut Xform> {
        match self {
            Op::Transform(x) | Op::Merge { xform: x, .. } | Op::Inspector(ClipFx { xform: x, .. }) | Op::Polygon(Polygon { xform: x, .. }) => Some(x),
            _ => None,
        }
    }

    fn set(&mut self, name: &str, v: f32) {
        if let Some(p) = self.params().into_iter().find(|p| p.name == name) {
            *p.value = v;
        }
    }

    /// Everything that can be added, by category, with default settings.
    pub fn catalog() -> Vec<(&'static str, Op)> {
        let mut all = vec![
            ("Generate", Op::Background { color: [0.0, 0.0, 0.0, 1.0] }),
            ("Composite", Op::Merge { mode: Blend::Normal, blend: 1.0, xform: Xform::default() }),
            ("Transform", Op::Transform(Xform::default())),
            ("Filter", Op::Blur { size: [10.0, 10.0], lock: true }),
            ("Color", Op::ColorCorrect { lift: 0.0, gamma: 1.0, gain: 1.0, contrast: 1.0, saturation: 1.0 }),
            ("Mask", Op::Rectangle(Shape::default())),
            ("Mask", Op::Ellipse(Shape::default())),
            ("Mask", Op::Polygon(Polygon::default())),
            ("Tracking", Op::Tracker(PointTrack::default())),
            ("Tracking", Op::PlanarTracker(Planar::default())),
            ("Tracking", Op::PlanarTransform { tracker: None, invert: false }),
            ("Generate", Op::Gradient { start: [0.0, 0.0, 0.0, 1.0], end: [1.0, 1.0, 1.0, 1.0], radial: false, angle: 0.0 }),
            ("Composite", Op::Dissolve { mix: 0.5 }),
            ("Filter", Op::Sharpen { amount: 1.0, size: 3.0 }),
            ("Filter", Op::Glow { size: 30.0, threshold: 0.7, gain: 1.0 }),
            ("Filter", Op::Vignette { amount: 0.5, size: 0.6, softness: 0.6 }),
            ("Filter", Op::Grain { amount: 0.08, size: 1.0 }),
            ("Color", Op::Invert),
            ("Color", Op::ColorSpace(crate::cst::Cst::default())),
            ("Matte", Op::ChromaKey { key: [0.0, 1.0, 0.0], tolerance: 0.3, softness: 0.2, spill: 0.5 }),
            ("Matte", Op::LumaKey { low: 0.2, high: 0.5, invert: false }),
            ("Generate", Op::Text(crate::text::Text::default())),
            ("Matte", Op::Smart(crate::smart::SmartMask::default())),
            ("Time", Op::Stretch { frame: 0.0, fill: Fill::Flow, count: None }),
            ("Time", Op::Trails { echoes: 5.0, spacing: 1.0, strength: 0.6, mix: Mix::Average, fps: None }),
        ];
        let effects = fx::SPECS.iter().filter(|s| matches!(s.group, Group::Filter | Group::Generator));
        all.extend(effects.map(|s| (if s.group == Group::Generator { "Generate" } else { s.cat }, Op::Fx(Fx::new(s)))));
        all
    }
}

fn xform_params(x: &mut Xform) -> Vec<Param<'_>> {
    let [cx, cy] = &mut x.center;
    let mut v = vec![Param { name: "Center X", value: cx, range: -1.0..=2.0 }, Param { name: "Center Y", value: cy, range: -1.0..=2.0 }];
    v.extend(match &mut x.sizes {
        Some([w, h]) => [Param { name: "Size X", value: w, range: 0.01..=10.0 }, Param { name: "Size Y", value: h, range: 0.01..=10.0 }],
        None => [Param { name: "Size", value: &mut x.size, range: 0.01..=10.0 }, Param { name: "Aspect", value: &mut x.aspect, range: 0.1..=10.0 }],
    });
    v.push(Param { name: "Angle", value: &mut x.angle, range: -360.0..=360.0 });
    v
}

fn shape_params(s: &mut Shape, rect: bool) -> Vec<Param<'_>> {
    let [cx, cy] = &mut s.center;
    let [w, h] = &mut s.size;
    let mut v = vec![
        Param { name: "Center X", value: cx, range: -1.0..=2.0 },
        Param { name: "Center Y", value: cy, range: -1.0..=2.0 },
        Param { name: "Width", value: w, range: 0.0..=2.0 },
        Param { name: "Height", value: h, range: 0.0..=2.0 },
    ];
    if rect {
        v.push(Param { name: "Corner radius", value: &mut s.corner, range: 0.0..=0.5 });
    }
    v.push(Param { name: "Soft edge", value: &mut s.softness, range: 0.0..=0.5 });
    v.push(Param { name: "Angle", value: &mut s.angle, range: -360.0..=360.0 });
    v
}

pub struct Param<'a> {
    pub name: &'static str,
    pub value: &'a mut f32,
    pub range: RangeInclusive<f32>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Node {
    pub id: u32,
    pub name: String,
    /// Position in the node editor.
    pub pos: [f32; 2],
    pub inputs: Vec<Option<u32>>,
    /// Settings; an animated value's setting here is ignored in favour of its curve.
    pub op: Op,
    /// Animated values by parameter name.
    #[serde(default)]
    pub anim: BTreeMap<String, Curve>,
    /// Multi-part values (Center, Color) whose parts are keyed and eased separately.
    #[serde(default)]
    pub split: BTreeSet<String>,
    /// Switched off: passes its first input on untouched; without inputs, it's as if it weren't wired.
    #[serde(default)]
    pub off: bool,
    /// Motion blur: how long the shutter is open, centred on the frame. 0: none.
    #[serde(default, skip_serializing_if = "no_shutter")]
    pub shutter: i64,
    /// A mask shape's way with the mask wired into it.
    #[serde(default, skip_serializing_if = "Combine::is_add")]
    pub combine: Combine,
}

pub fn no_shutter(t: &i64) -> bool {
    *t == 0
}

/// The shutter a new Camera Shake or moving transition gets: a film camera's usual 1/48 s.
pub const SHUTTER: i64 = crate::timeline::SEC / 48;

/// What a polygon's points are called among the values with keys.
pub const SHAPE: &str = "Shape";

/// What a mask does to the one wired into it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Combine {
    #[default]
    Add,
    Subtract,
    Intersect,
}

impl Combine {
    pub const ALL: [Combine; 3] = [Combine::Add, Combine::Subtract, Combine::Intersect];

    pub fn is_add(&self) -> bool {
        *self == Combine::Add
    }

    /// `own` cover over `before`.
    fn of(self, before: f32, own: f32) -> f32 {
        match self {
            Combine::Add => before.max(own),
            Combine::Subtract => before * (1.0 - own),
            Combine::Intersect => before * own,
        }
    }
}

/// The values of an `Xform`, whichever way its size is set.
const PLACING: [&str; 7] = ["Center X", "Center Y", "Size", "Aspect", "Size X", "Size Y", "Angle"];

/// Values with several parts. Until split, the parts share their keys and can't be eased one by one,
/// so a Center X/Y key is one point in time that moves both.
const GROUPS: [(&str, &[&str]); 2] = [("Center", &["Center X", "Center Y"]), ("Color", &["Red", "Green", "Blue", "Alpha"])];

impl Node {
    /// The multi-part values this node has.
    pub fn groups(&self) -> Vec<(&'static str, &'static [&'static str])> {
        let names: Vec<&str> = self.op.values().iter().map(|v| v.0).collect();
        GROUPS.into_iter().filter(|g| g.1.iter().all(|d| names.contains(d))).collect()
    }

    /// The group `name` belongs to while it's joined.
    pub fn joined_group(&self, name: &str) -> Option<(&'static str, &'static [&'static str])> {
        self.groups().into_iter().find(|g| g.1.contains(&name) && !self.split.contains(g.0))
    }

    /// The values keyed together with `name`: its joined group, or just itself.
    pub fn linked(&self, name: &str) -> Vec<String> {
        self.joined_group(name).map_or_else(|| vec![name.to_string()], |g| g.1.iter().map(|d| d.to_string()).collect())
    }

    /// Give each part of a group its own keys and easing.
    pub fn split_group(&mut self, group: &str) {
        self.split.insert(group.to_string());
    }

    /// Join a group's parts again: every part gets a key wherever any part has one.
    pub fn join_group(&mut self, group: &str) {
        self.split.remove(group);
        let Some((_, dims)) = self.groups().into_iter().find(|g| g.0 == group) else { return };
        let mut times: Vec<i64> = dims.iter().filter_map(|d| self.anim.get(*d)).flat_map(|c| c.keys.iter().map(|k| k.t)).collect();
        times.sort_unstable();
        times.dedup();
        if times.is_empty() {
            return;
        }
        for t in times {
            let now = self.op_at(t).values();
            for d in dims {
                let v = now.iter().find(|v| v.0 == *d).map_or(0.0, |v| v.1);
                let c = self.anim.entry(d.to_string()).or_default();
                if c.find(t).is_none() {
                    c.set(t, v);
                }
            }
        }
    }

    /// The moment `k` (0..1) of the exposure of the frame at `t`.
    fn open(&self, t: i64, k: f64) -> i64 {
        t + ((k - 0.5) * self.shutter as f64) as i64
    }

    /// A mask shape at `t`, white with its coverage as alpha; smeared where it moves while the shutter is open.
    fn shape(&self, t: i64, w: usize, h: usize) -> Img {
        let at = |k: f64| match &*self.op_at(self.open(t, k)) {
            Op::Rectangle(s) => (s.clone(), false),
            Op::Ellipse(s) => (s.clone(), true),
            _ => (Shape::default(), false),
        };
        let (a, b) = (at(0.0), at(1.0));
        if self.shutter == 0 || a == b && at(0.5) == a {
            let (s, ellipse) = at(0.5);
            return s.render(w, h, ellipse);
        }
        // Far enough apart for the shape's own size, turning and travel.
        let (a, b) = (a.0, b.0);
        let grow = (0..2).map(|i| (a.size[i] - b.size[i]).abs()).fold(0.0, f32::max);
        let turn = (a.angle - b.angle).abs().to_radians() * a.size[0].hypot(a.size[1]) / 2.0;
        let slide = ((a.center[0] - b.center[0]) * w as f32 / h.max(1) as f32).hypot(a.center[1] - b.center[1]);
        let n = motion::steps(((grow + turn + slide) * h as f32) as f64);
        let shapes: Vec<_> = (0..n).map(|i| at((i as f64 + 0.5) / n as f64)).collect();
        let covers: Vec<_> = shapes.iter().map(|(s, ellipse)| s.coverage(w, h, *ellipse)).collect();
        let mut out = Img::new(w, h);
        par_rows(&mut out.px, w, |y, row| row.iter_mut().enumerate().for_each(|(x, p)| *p = [covers.iter().map(|c| c(x, y)).sum::<f32>() / n as f32; 4]));
        out
    }

    /// A Polygon's coverage, softened, and blurred by its movement while the shutter is open.
    fn polygon(&self, t: i64, w: usize, h: usize) -> Img {
        let at = |k: f64| if let Op::Polygon(p) = &*self.op_at(self.open(t, k)) { p.clone() } else { Polygon::default() };
        let now = at(0.5);
        if now.open || now.points.len() < 3 {
            return Img { w, h, px: vec![[1.0; 4]; w * h] };
        }
        let mut outlines = vec![now.outline(w, h)];
        if self.shutter > 0 {
            let (a, b) = (at(0.0).outline(w, h), at(1.0).outline(w, h));
            let far = a.iter().zip(&b).map(|(a, b)| ((a[0] - b[0]) * w as f32).hypot((a[1] - b[1]) * h as f32)).fold(0.0, f32::max);
            if far >= 0.5 {
                let n = motion::steps(far as f64).min(64);
                outlines = (0..n).map(|i| at((i as f64 + 0.5) / n as f64).outline(w, h)).collect();
            }
        }
        let mut out = fill(&outlines, w, h);
        let soft = (now.softness.clamp(0.0, 4.0) * h as f32 / 2.0).round() as usize;
        if soft > 0 {
            out = blur(&out, soft, soft);
        }
        if now.invert {
            par_rows(&mut out.px, w, |_, row| row.iter_mut().for_each(|p| *p = p.map(|v| 1.0 - v)));
        }
        out
    }

    /// The settings at clip source time `t`, curves applied.
    pub fn op_at(&self, t: i64) -> Cow<'_, Op> {
        if !self.animated() {
            return Cow::Borrowed(&self.op);
        }
        let mut op = self.op.clone();
        if let Op::Polygon(p) = &mut op {
            p.points = p.shape_at(t);
        }
        for p in op.params() {
            if let Some(v) = self.anim.get(p.name).and_then(|c| c.value(t)) {
                *p.value = v;
            }
        }
        Cow::Owned(op)
    }

    /// Set its size across and down (`both`), or as a size and an aspect. The picture stays the same, keys included.
    pub fn use_sizes(&mut self, both: bool) {
        let Some(x) = self.op.xform_mut().filter(|x| x.sizes.is_some() != both) else { return };
        const AS_ONE: [&str; 2] = ["Size", "Aspect"];
        const AS_TWO: [&str; 2] = ["Size X", "Size Y"];
        let (old, new) = if both { (AS_ONE, AS_TWO) } else { (AS_TWO, AS_ONE) };
        let turn = |[a, b]: [f32; 2]| if both { [a * b, a] } else { [b, a / b.max(1e-6)] };
        let was = if both { [x.size, x.aspect] } else { x.scale() };
        let now = turn(was);
        (x.size, x.aspect, x.sizes) = if both { (1.0, 1.0, Some(now)) } else { (now[0], now[1], None) };
        let curves = old.map(|n| self.anim.remove(n));
        // shortcut: between two keys an animated aspect runs a little differently than before; add keys there if that's seen.
        let mut keys: Vec<_> = curves.iter().flatten().flat_map(|c| &c.keys).map(|k| (k.t, k.interp)).collect();
        keys.sort_by_key(|k| k.0); // stable: where both have a key, the first one's easing stays
        keys.dedup_by_key(|k| k.0);
        let at = |t| turn(std::array::from_fn(|i| curves[i].as_ref().and_then(|c| c.value(t)).unwrap_or(was[i])));
        for (i, name) in new.into_iter().enumerate() {
            let c = Curve { keys: keys.iter().map(|&(t, interp)| Key { t, v: at(t)[i], interp, bend: [None; 2] }).collect() };
            // An aspect that never changes is a plain setting.
            match c.keys.first().map(|k| k.v) {
                Some(v) if name == "Aspect" && c.keys.iter().all(|k| (k.v - v).abs() < 1e-4) => self.op.set(name, v),
                Some(_) => _ = self.anim.insert(name.into(), c),
                None => {}
            }
        }
    }

    pub fn animated(&self) -> bool {
        !self.anim.is_empty() || self.shape_keys().is_some_and(|k| !k.is_empty())
    }

    /// The keys of a polygon's points. They go by the name `SHAPE` among the other values.
    pub fn shape_keys(&self) -> Option<&BTreeMap<i64, Vec<[f32; 2]>>> {
        if let Op::Polygon(p) = &self.op { Some(&p.keys) } else { None }
    }

    /// Move everything that's tied to moments by `d`, for a copy in another clip. Frame numbers count from a clip's first
    /// moment, whichever way it plays: `was` and `now` are those of the two clips, and whether they play backwards.
    pub fn shift(&mut self, d: i64, was: (i64, bool), now: (i64, bool)) {
        if let Op::Stretch { count: Some(count), .. } = &mut self.op {
            // Backwards, the first moment is the end of the first frame.
            let frame = (count.at(1.0) - count.from).abs();
            let first = |(t, back): (i64, bool)| if back { t - frame } else { t };
            let turn = if was.1 == now.1 { 1 } else { -1 };
            let place = |t: i64| first(now) + (t - first(was)) * turn;
            (count.from, count.last, count.fps.0) = (place(count.from), place(count.last), count.fps.0 * turn);
            for c in self.anim.values_mut() {
                c.keys.iter_mut().for_each(|k| k.t = place(k.t));
                if turn < 0 {
                    c.turn_round(frame);
                }
            }
            return;
        }
        self.anim.values_mut().flat_map(|c| &mut c.keys).for_each(|k| k.t += d);
        match &mut self.op {
            Op::Polygon(p) => p.keys = std::mem::take(&mut p.keys).into_iter().map(|(t, s)| (t + d, s)).collect(),
            Op::Clip { shift, .. } => *shift -= d,
            _ => {}
        }
    }

    /// It does the same to a picture before it's moved as after.
    fn anywhere(&self) -> bool {
        matches!(self.op, Op::Stretch { .. } | Op::ColorCorrect { .. } | Op::ColorSpace(_) | Op::Invert) && self.inputs.iter().skip(1).all(Option::is_none)
    }

    /// The clip's own frame, with no mask on it.
    fn is_bare(&self) -> bool {
        self.op == Op::MediaIn && self.inputs.iter().all(Option::is_none)
    }

    /// Take over what an edit changed in another clip's Inspector (`was` to `now`), and leave the rest as it is.
    /// `k`: how much wider and higher that clip is than this one, so a move or crop is as many pixels here.
    pub fn follow(&mut self, t: i64, was: &Op, now: &Op, k: [f32; 2]) {
        let (Op::Inspector(a), Op::Inspector(b)) = (was, now) else { return };
        let old = was.values();
        let changed: Vec<_> = now.values().into_iter().filter(|v| !old.contains(v)).collect();
        if changed.iter().any(|v| v.0.starts_with("Size") || v.0 == "Aspect") {
            self.use_sizes(b.xform.sizes.is_some());
        }
        let mut op = self.op_at(t).into_owned();
        for &(name, v) in &changed {
            op.set(name, match name {
                "Center X" => 0.5 + (v - 0.5) * k[0],
                "Center Y" => 0.5 + (v - 0.5) * k[1],
                "Crop Left" | "Crop Right" => (v * k[0]).min(1.0),
                "Crop Top" | "Crop Bottom" => (v * k[1]).min(1.0),
                _ => v,
            });
        }
        if let Some(x) = op.xform_mut() {
            if a.xform.flip_h != b.xform.flip_h {
                x.flip_h = b.xform.flip_h;
            }
            if a.xform.flip_v != b.xform.flip_v {
                x.flip_v = b.xform.flip_v;
            }
        }
        self.edit_at(t, op);
    }

    /// Store an edit of the settings shown at `t`: a changed animated value becomes a key at `t`,
    /// everything else becomes the new setting.
    pub fn edit_at(&mut self, t: i64, mut edited: Op) {
        let (shown, statics, new) = (self.op_at(t).values(), self.op.values(), edited.values());
        for &(name, v) in &new {
            if !self.anim.contains_key(name) {
                continue;
            }
            if shown.iter().find(|s| s.0 == name).is_some_and(|s| s.1 != v) {
                // A joined group keys all its parts together.
                for d in self.linked(name) {
                    let dv = new.iter().find(|n| n.0 == d).map_or(v, |n| n.1);
                    self.anim.entry(d).or_default().set(t, dv);
                }
            }
            if let Some(s) = statics.iter().find(|s| s.0 == name) {
                edited.set(name, s.1);
            }
        }
        if let (Op::Polygon(new), Op::Polygon(own)) = (&mut edited, &self.op)
            && !new.keys.is_empty()
        {
            new.points = own.points.clone(); // those shown are made from the keys
        }
        self.op = edited;
    }

    /// Add a key at `t` (starting a curve if needed), or remove the one that's there.
    /// Joined parts (Center X/Y) are keyed together.
    pub fn toggle_key(&mut self, name: &str, t: i64) {
        if let (SHAPE, Op::Polygon(p)) = (name, &mut self.op) {
            if p.keys.contains_key(&t) {
                self.remove_keys(&[SHAPE.into()], t);
            } else {
                p.keys.insert(t, p.shape_at(t));
            }
            return;
        }
        let now = self.op_at(t).values();
        if self.anim.get(name).is_some_and(|c| c.find(t).is_some()) {
            return self.remove_keys(&self.linked(name), t);
        }
        for d in self.linked(name) {
            if let Some(&(_, v)) = now.iter().find(|n| n.0 == d) {
                self.anim.entry(d).or_default().set(t, v);
            }
        }
    }

    /// Remove these values' keys at `t`. One left without keys is a plain setting again, holding the value it had.
    pub fn remove_keys(&mut self, names: &[String], t: i64) {
        for d in names {
            if let (SHAPE, Op::Polygon(p)) = (d.as_str(), &mut self.op) {
                let was = p.keys.remove(&t);
                p.points = was.filter(|_| p.keys.is_empty()).unwrap_or(std::mem::take(&mut p.points));
            }
            let Some(c) = self.anim.get_mut(d) else { continue };
            let last = c.keys.last().map(|k| k.v);
            c.keys.retain(|k| k.t != t);
            if c.keys.is_empty() {
                self.anim.remove(d);
                if let Some(v) = last {
                    self.op.set(d, v);
                }
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Comp {
    pub nodes: Vec<Node>,
    pub next_id: u32,
}

impl Default for Comp {
    fn default() -> Self {
        Self::new()
    }
}

impl Comp {
    /// Media In wired straight to Media Out.
    pub fn new() -> Self {
        let mut c = Self { nodes: Vec::new(), next_id: 1 };
        let a = c.add(Op::MediaIn, [48.0, 72.0]); // on the editor's 24 px grid
        let b = c.add(Op::MediaOut, [432.0, 72.0]);
        c.connect(a, b, 0);
        c
    }

    pub fn node(&self, id: u32) -> Option<&Node> {
        self.nodes.iter().find(|n| n.id == id)
    }

    pub fn node_mut(&mut self, id: u32) -> Option<&mut Node> {
        self.nodes.iter_mut().find(|n| n.id == id)
    }

    pub fn output(&self) -> Option<u32> {
        self.nodes.iter().find(|n| n.op == Op::MediaOut).map(|n| n.id)
    }

    pub fn add(&mut self, op: Op, pos: [f32; 2]) -> u32 {
        let id = self.next_id;
        self.next_id += 1;
        let base: String = op.label().chars().filter(|c| !c.is_whitespace()).collect();
        let name = if matches!(op, Op::MediaIn | Op::MediaOut) { base } else { self.free_name(&base) };
        let shutter = if matches!(&op, Op::Fx(f) if f.name == "Camera Shake") { SHUTTER } else { 0 };
        self.nodes.push(Node { id, name, pos, inputs: vec![None; op.inputs().len()], op, anim: BTreeMap::new(), split: BTreeSet::new(), off: false, shutter, combine: Combine::Add });
        id
    }

    /// `base` with the first number no node has.
    fn free_name(&self, base: &str) -> String {
        (1..).map(|n| format!("{base}{n}")).find(|n| !self.nodes.iter().any(|x| &x.name == n)).unwrap()
    }

    /// The nodes to paste elsewhere. The ones a composition has one of (Media In, Media Out, the Inspector's) stay.
    pub fn copy(&self, ids: &[u32]) -> Vec<Node> {
        self.nodes.iter().filter(|n| ids.contains(&n.id) && !matches!(n.op, Op::MediaIn | Op::MediaOut | Op::Inspector(_))).cloned().collect()
    }

    /// Add copies of `nodes`, `by` this far from where they were (further if there are nodes just there already).
    /// The wires among them are kept. Returns their ids.
    pub fn paste(&mut self, nodes: &[Node], mut by: [f32; 2]) -> Vec<u32> {
        let moved = |n: &Node, by: [f32; 2]| [n.pos[0] + by[0], n.pos[1] + by[1]];
        while nodes.iter().any(|n| self.nodes.iter().any(|o| o.pos == moved(n, by))) {
            by = by.map(|v| v + 24.0);
        }
        let ids: Vec<u32> = (self.next_id..).take(nodes.len()).collect();
        self.next_id += nodes.len() as u32;
        let new = |old: Option<u32>| nodes.iter().position(|n| Some(n.id) == old).map(|i| ids[i]);
        for (n, &id) in nodes.iter().zip(&ids) {
            let mut n = Node { id, name: self.free_name(n.name.trim_end_matches(|c: char| c.is_ascii_digit())), pos: moved(n, by), inputs: n.inputs.iter().map(|i| new(*i)).collect(), ..n.clone() };
            if let Op::PlanarTransform { tracker, .. } = &mut n.op {
                *tracker = new(*tracker);
            }
            self.nodes.push(n);
        }
        ids
    }

    /// Remove a node; whatever took it now takes what fed its first input, so a chain stays whole.
    pub fn remove(&mut self, id: u32) {
        self.detach(id);
        self.nodes.retain(|n| n.id != id);
        for n in &mut self.nodes {
            if let Op::PlanarTransform { tracker, .. } = &mut n.op
                && *tracker == Some(id)
            {
                *tracker = None;
            }
        }
    }

    /// Take a node out of its chain but keep it: what it fed takes what fed its first input. Its other inputs
    /// (a foreground, a mask) stay on it.
    pub fn detach(&mut self, id: u32) {
        let fed = self.node_mut(id).filter(|n| !n.op.is_source()).and_then(|n| n.inputs.first_mut()?.take());
        for n in &mut self.nodes {
            n.inputs.iter_mut().filter(|i| **i == Some(id)).for_each(|i| *i = fed);
        }
    }

    /// Whether a node can go into a wire that comes from `src`: a mask shape only into another mask's.
    pub fn fits_wire(&self, id: u32, src: u32) -> bool {
        self.node(id).is_some_and(|n| !n.op.is_source()) && (!self.is_shape(id) || self.is_shape(src))
    }

    /// Put a detached node into the wire that runs from `src` to input `k` of `to`. False if it can't go there.
    pub fn insert_into(&mut self, id: u32, src: u32, to: u32, k: usize) -> bool {
        self.fits_wire(id, src) && !self.depends(src, id) && self.connect(id, to, k) && self.connect(src, id, 0)
    }

    /// The input of `to` a wire from `from` most likely means: a shape goes to the mask; a picture to the first
    /// free picture input (the background before the foreground), or in place of the first when all are taken.
    pub fn best_input(&self, from: u32, to: u32) -> Option<usize> {
        let n = self.node(to)?;
        let names = n.op.inputs();
        let mask = names.iter().position(|i| *i == "Mask");
        if mask.is_some() && self.is_shape(from) {
            return mask;
        }
        let free = (0..n.inputs.len()).find(|&k| Some(k) != mask && n.inputs[k].is_none());
        free.or((mask != Some(0) && !n.inputs.is_empty()).then_some(0))
    }

    /// A Rectangle or Ellipse, also through filters such as a blur.
    pub fn is_shape(&self, id: u32) -> bool {
        self.node(id).is_some_and(|n| match &n.op {
            Op::Rectangle(_) | Op::Ellipse(_) | Op::Polygon(_) => true,
            op => op.inputs().first() == Some(&"Input") && n.inputs[0].is_some_and(|i| self.is_shape(i)),
        })
    }

    /// A copy with a Fade step just before Media Out.
    pub fn with_fade(&self, fade: [i64; 4]) -> Comp {
        self.with_last(Op::Fade(fade)).0
    }

    /// A copy whose picture moves by `zoom` from `a` to `b` (Dynamic Zoom), after everything else.
    pub fn with_zoom(&self, zoom: &crate::timeline::Zoom, a: i64, b: i64) -> Comp {
        let (mut c, id) = self.with_last(Op::Transform(Xform::default()));
        let interp = if zoom.ease { Interp::Smooth } else { Interp::Linear };
        let ends = zoom.ends();
        for (name, v) in [("Center X", ends.map(|e| e.0[0])), ("Center Y", ends.map(|e| e.0[1])), ("Size", ends.map(|e| e.1))] {
            let mut keys = vec![Key { t: a, v: v[0], interp, bend: [None; 2] }, Key { t: b, v: v[1], interp, bend: [None; 2] }];
            keys.sort_by_key(|k| k.t);
            if let Some(n) = c.nodes.iter_mut().find(|n| n.id == id) {
                n.anim.insert(name.into(), Curve { keys });
            }
        }
        c
    }

    /// A copy with one more step just before Media Out, and that step's id.
    fn with_last(&self, op: Op) -> (Comp, u32) {
        let mut c = self.clone();
        let out = c.output().unwrap_or_else(|| c.add(Op::MediaOut, [420.0, 80.0]));
        let id = c.add(op, [0.0, 0.0]);
        match c.node(out).and_then(|n| n.inputs[0]) {
            Some(src) => c.insert_after(src, id),
            None => {
                c.connect(id, out, 0);
            }
        }
        (c, id)
    }

    /// Take over the clip's Inspector settings of `from`, keys included; the defaults if it has none.
    pub fn copy_inspector(&mut self, from: &Comp) {
        let has = |c: &Comp| c.nodes.iter().any(|n| matches!(n.op, Op::Inspector(_)));
        if !has(self) && !has(from) {
            return;
        }
        let mut from = from.clone();
        let (theirs, own) = (from.inspector(), self.inspector());
        if let (Some(src), Some(n)) = (from.node(theirs).cloned(), self.node_mut(own)) {
            *n = Node { id: n.id, name: n.name.clone(), pos: n.pos, inputs: n.inputs.clone(), ..src };
        }
    }

    /// The clip's Inspector node, added just before Media Out if it has none yet.
    pub fn inspector(&mut self) -> u32 {
        if let Some(n) = self.nodes.iter().find(|n| matches!(n.op, Op::Inspector(_))) {
            return n.id;
        }
        let out = self.output().unwrap_or_else(|| self.add(Op::MediaOut, [420.0, 80.0]));
        let pos = self.node(out).map_or([240.0, 144.0], |n| [n.pos[0] - 192.0, n.pos[1] + 72.0]);
        let id = self.add(Op::Inspector(ClipFx::default()), pos);
        match self.node(out).and_then(|n| n.inputs[0]) {
            Some(src) => self.insert_after(src, id),
            None => {
                self.connect(id, out, 0);
            }
        }
        id
    }

    /// Put part of the clip's Inspector settings back to default, keys included: the transform (position,
    /// zoom, rotation, flips), the crop, or the opacity. False if there was nothing to reset.
    pub fn reset_clip_fx(&mut self, part: FxPart) -> bool {
        let Some(n) = self.nodes.iter_mut().find(|n| matches!(n.op, Op::Inspector(_))) else { return false };
        let Op::Inspector(f) = &mut n.op else { return false };
        let names: &[&str] = match part {
            FxPart::Transform => &PLACING,
            FxPart::Crop => &["Crop Left", "Crop Right", "Crop Top", "Crop Bottom"],
            FxPart::Opacity => &["Opacity"],
        };
        let d = ClipFx::default();
        let before = (f.clone(), n.anim.len());
        match part {
            FxPart::Transform => f.xform = d.xform,
            FxPart::Crop => f.crop = d.crop,
            FxPart::Opacity => f.opacity = d.opacity,
        }
        n.anim.retain(|k, _| !names.contains(&k.as_str()));
        before != (f.clone(), n.anim.len())
    }

    /// Put `new` into the chain right after `sel`: whatever took `sel` now takes `new`.
    pub fn insert_after(&mut self, sel: u32, new: u32) {
        for n in self.nodes.iter_mut().filter(|n| n.id != new) {
            n.inputs.iter_mut().filter(|i| **i == Some(sel)).for_each(|i| *i = Some(new));
        }
        self.connect(sel, new, 0);
    }

    /// Lay `fg` over `bg`: a new Merge of the two feeds what `bg` fed. What `fg` itself is made from stays as it is,
    /// so this never makes a loop.
    pub fn merge_over(&mut self, bg: u32, fg: u32) -> u32 {
        let pos = self.node(bg).map_or([0.0; 2], |n| [n.pos[0] + 192.0, n.pos[1] + 72.0]);
        let m = self.add(Op::Merge { mode: Blend::Normal, blend: 1.0, xform: Xform::default() }, pos);
        self.node_mut(m).unwrap().pos = self.free_spot(m, pos);
        let takers: Vec<u32> = self.nodes.iter().map(|n| n.id).filter(|&n| n != m && !self.depends(fg, n)).collect();
        for n in self.nodes.iter_mut().filter(|n| takers.contains(&n.id)) {
            n.inputs.iter_mut().filter(|i| **i == Some(bg)).for_each(|i| *i = Some(m));
        }
        self.connect(bg, m, 0);
        self.connect(fg, m, 1);
        m
    }

    /// Lay `fg` over what runs from `src` to input `k` of `to`, there only. Returns the new Merge.
    pub fn merge_into(&mut self, fg: u32, src: u32, to: u32, k: usize) -> u32 {
        let pos = self.node(src).map_or([0.0; 2], |n| [n.pos[0] + 192.0, n.pos[1] + 72.0]);
        let m = self.add(Op::Merge { mode: Blend::Normal, blend: 1.0, xform: Xform::default() }, pos);
        self.node_mut(m).unwrap().pos = self.free_spot(m, pos);
        self.insert_into(m, src, to, k);
        self.connect(fg, m, 1);
        m
    }

    /// `pos`, or the first place under it where node `id`'s tile covers no other.
    pub fn free_spot(&self, id: u32, mut pos: [f32; 2]) -> [f32; 2] {
        while self.nodes.iter().any(|n| n.id != id && (n.pos[0] - pos[0]).abs() < 150.0 && (n.pos[1] - pos[1]).abs() < 50.0) {
            pos[1] += 24.0;
        }
        pos
    }

    /// Add a step at the end of the chain, before the Inspector's crop and position.
    pub fn add_effect(&mut self, op: Op) -> u32 {
        let out = self.output().unwrap_or_else(|| self.add(Op::MediaOut, [432.0, 72.0]));
        let end = self.node(out).and_then(|n| n.inputs[0]).filter(|&i| self.node(i).is_some_and(|n| matches!(n.op, Op::Inspector(_)))).unwrap_or(out);
        // Laid out in rows of four under the first nodes.
        let n = self.nodes.len() as f32;
        let id = self.add(op, [48.0 + (n % 4.0) * 168.0, 168.0 + (n / 4.0).floor() * 72.0]);
        if let Some(src) = self.node(end).and_then(|n| n.inputs[0]) {
            self.connect(src, id, 0);
        }
        self.connect(id, end, 0);
        id
    }

    /// The steps the picture goes through, first to last: Media Out back along each first input.
    pub fn chain(&self) -> Vec<u32> {
        let mut out = Vec::new();
        let mut at = self.output();
        while let Some(n) = at.and_then(|id| self.node(id)).filter(|_| out.len() < 64) {
            out.push(n.id);
            at = n.inputs.first().copied().flatten().filter(|_| !n.op.is_source());
        }
        out.reverse();
        out
    }

    /// Swap two neighbouring steps of the chain (`a` right before `b`).
    pub fn swap_steps(&mut self, a: u32, b: u32) {
        if self.node(b).and_then(|n| n.inputs.first().copied().flatten()) != Some(a) {
            return;
        }
        // `b`'s mask comes from `a` too: `a` can't come after it.
        if self.node(b).is_some_and(|n| n.inputs.iter().skip(1).flatten().any(|&i| self.depends(i, a))) {
            return;
        }
        let before = self.node(a).and_then(|n| n.inputs.first().copied().flatten());
        for n in self.nodes.iter_mut().filter(|n| n.id != a) {
            n.inputs.iter_mut().filter(|i| **i == Some(b)).for_each(|i| *i = Some(a));
        }
        for (id, from) in [(b, before), (a, Some(b))] {
            if let Some(slot) = self.node_mut(id).and_then(|n| n.inputs.first_mut()) {
                *slot = from;
            }
        }
    }

    /// Certain to leave an opaque picture opaque, so nothing under it can show.
    pub fn is_opaque(&self) -> bool {
        fn check(c: &Comp, id: Option<u32>, depth: usize) -> bool {
            let Some(n) = id.and_then(|id| c.node(id)).filter(|_| depth < 64) else { return false };
            let input = |k: usize| check(c, n.inputs.get(k).copied().flatten(), depth + 1);
            if n.off {
                return input(0);
            }
            match &n.op {
                Op::MediaIn => n.is_bare(),
                Op::MediaOut | Op::Merge { .. } | Op::Blur { .. } | Op::ColorCorrect { .. } | Op::Invert | Op::Sharpen { .. } | Op::Glow { .. } | Op::Vignette { .. } | Op::Grain { .. } | Op::ColorSpace(_) | Op::Stretch { .. } | Op::Trails { .. } => input(0),
                Op::Dissolve { .. } => input(0) && input(1),
                Op::Inspector(f) => f.is_still() && n.anim.is_empty() && input(0),
                Op::Fx(f) => f.spec().is_none_or(|s| s.group == Group::Filter && s.opaque) && input(0),
                Op::Tracker(p) => p.operation == PointOp::None && input(0),
                Op::PlanarTracker(p) => p.operation == PlanarOp::Track && input(0),
                _ => false,
            }
        }
        check(self, self.output(), 0)
    }

    /// Does `id`'s result depend on `on`?
    fn depends(&self, id: u32, on: u32) -> bool {
        id == on || self.node(id).is_some_and(|n| n.inputs.iter().flatten().any(|&i| self.depends(i, on)))
    }

    /// Feed `from`'s output into input `k` of `to`. Refuses loops.
    pub fn connect(&mut self, from: u32, to: u32, k: usize) -> bool {
        if self.depends(from, to) {
            return false;
        }
        match self.node_mut(to).and_then(|n| n.inputs.get_mut(k)) {
            Some(slot) => {
                *slot = Some(from);
                true
            }
            None => false,
        }
    }

    /// Showing `target` (default: Media Out) is just the clip's own frame.
    pub fn is_passthrough(&self, target: Option<u32>) -> bool {
        let Some(n) = target.or(self.output()).and_then(|id| self.node(id)) else { return true };
        match n.op {
            Op::MediaIn => n.is_bare(),
            // An untouched Inspector node changes nothing either.
            Op::MediaOut => n.inputs[0].and_then(|i| self.node(i)).is_some_and(|m| match &m.op {
                Op::MediaIn => m.is_bare(),
                Op::Inspector(f) => f.is_still() && m.anim.is_empty() && m.inputs[0].and_then(|i| self.node(i)).is_some_and(Node::is_bare),
                _ => false,
            }),
            _ => false,
        }
    }

    /// The result at `target` (default: Media Out) for the clip frame `media` at source time `t`.
    pub fn render(&self, media: Img, t: i64, target: Option<u32>) -> Img {
        let (w, h) = (media.w, media.h);
        self.render_with((w, h), vec![Pic { node: None, at: t, pair: false, img: Source::Made(Rc::new(media)), start: t, next: None }], t, t, target)
    }

    /// The other files it shows: node, file and `shift`.
    pub fn clips(&self) -> impl Iterator<Item = (u32, &std::path::PathBuf, i64)> {
        self.nodes.iter().filter(|n| !n.off).filter_map(|n| if let Op::Clip { path, shift } = &n.op { Some((n.id, path, *shift)) } else { None })
    }

    /// Whether what `target` shows takes pictures from other moments than the one asked for.
    pub fn stretches(&self, target: Option<u32>) -> bool {
        self.shown_by(target).is_some_and(|id| self.leads_to_stretch(id))
    }

    fn leads_to_stretch(&self, id: u32) -> bool {
        self.nodes.iter().any(|n| n.op.other_times() && !n.off && self.depends(id, n.id))
    }

    pub fn has_trails(&self) -> bool {
        self.nodes.iter().any(|n| matches!(n.op, Op::Trails { .. }))
    }

    /// With the clip's frame rate (below zero: it plays backwards) told to every Trails node.
    pub fn paced(&self, rate: (i64, i64)) -> Comp {
        let mut c = self.clone();
        for n in &mut c.nodes {
            if let Op::Trails { fps, .. } = &mut n.op {
                *fps = Some(rate);
            }
        }
        c
    }

    fn shown_by(&self, target: Option<u32>) -> Option<u32> {
        target.filter(|&v| self.node(v).is_some()).or(self.output())
    }

    /// New Time Stretchers count the frames of the clip (`range` of its file, played `back`wards or not) and get a key at its
    /// first and its last one, so it plays as before until those are changed.
    pub fn settle(&mut self, range: (i64, i64), back: bool, fps: Fps) {
        for n in &mut self.nodes {
            let Op::Stretch { frame, count, .. } = &mut n.op else { continue };
            if let Some(count) = count {
                // A copy from a clip with another frame rate: the same moments by this clip's numbers.
                let (new, old) = (fps.0 * count.fps.1, count.fps.0.abs() * fps.1);
                if new != old {
                    let by = (new as f64 / old as f64) as f32;
                    *frame *= by;
                    n.anim.values_mut().flat_map(|c| &mut c.keys).for_each(|k| {
                        k.v *= by;
                        k.bend.iter_mut().flatten().for_each(|b| b[1] *= by);
                    });
                    count.fps = (fps.0 * count.fps.0.signum(), fps.1);
                }
                continue;
            }
            let (a, b) = (fps.snap(range.0), fps.snap((range.1 - 1).max(range.0)));
            *count = Some(Count { from: if back { b } else { a }, last: if back { a } else { b }, fps: (if back { -fps.0 } else { fps.0 }, fps.1) });
            let last = (fps.frame_of(b) - fps.frame_of(a)) as f32;
            let ends = if back { [(a, last), (b, 0.0)] } else { [(a, 0.0), (b, last)] };
            let key = |(t, v)| Key { t, v, interp: Interp::Linear, bend: [None; 2] };
            n.anim.entry(FRAME.into()).or_insert_with(|| Curve { keys: ends[..if a < b { 2 } else { 1 }].iter().copied().map(key).collect() });
        }
    }

    /// A Time Stretcher at this speed from 0 on, 30 frames a second.
    #[cfg(test)]
    pub fn stretch(&mut self, speed: f32, fill: Fill) -> u32 {
        let id = self.add(Op::Stretch { frame: 0.0, fill, count: Some(Count { from: 0, last: 0, fps: (30, 1) }) }, [0.0; 2]);
        let key = |t, v| Key { t, v, interp: Interp::Linear, bend: [None; 2] };
        self.node_mut(id).unwrap().anim.insert(FRAME.into(), Curve { keys: vec![key(0, 0.0), key(100 * SEC, 3000.0 * speed)] });
        id
    }

    /// Without Time Stretchers and trails, for a clip that's frozen anyway.
    pub fn unstretched(&self) -> Comp {
        let mut c = self.clone();
        c.nodes.iter_mut().filter(|n| n.op.other_times()).for_each(|n| n.off = true);
        c
    }

    /// The moment a Time Stretcher shows at `t`.
    fn moment(&self, node: &Node, t: i64) -> i64 {
        let Op::Stretch { frame, count: Some(count), .. } = &node.op else { return t };
        // Backwards a frame shows from its end down (see `Rate::file`), but its key sits at its start.
        let t = if count.fps.0 < 0 { t - (count.from - count.at(1.0)) + SEC / 1000 } else { t };
        let Some(keys) = node.anim.get(FRAME).map(|c| &c.keys).filter(|k| !k.is_empty()) else { return count.at(*frame) };
        // In a transition a clip shows more than its own stretch: it runs on there, where its ends are as they were.
        let as_was = |k: &Key| [count.from, count.last].contains(&k.t) && (count.at(k.v) - k.t).abs() < SEC / 1000;
        if keys.len() > 1 && (t < keys[0].t && as_was(&keys[0]) || t > keys[keys.len() - 1].t && as_was(&keys[keys.len() - 1])) {
            return t;
        }
        count.at(node.anim[FRAME].value(t).unwrap_or(*frame))
    }

    /// The moment of the clip's own picture that's shown at `t`.
    // shortcut: the first one, when a composition shows several at once.
    pub fn shown_at(&self, t: i64) -> i64 {
        self.needs(None, t).iter().find(|n| n.node.is_none()).map_or(t, |n| n.at)
    }

    /// The pictures `target` takes at time `now`. The clip's own comes first, unless only other moments of it are shown.
    pub fn needs(&self, target: Option<u32>, now: i64) -> Vec<Need<'_>> {
        let mut out = Vec::new();
        if !self.stretches(target) {
            out.push(Need { node: None, path: None, at: now, shift: 0, pair: false });
        }
        if let Some(id) = self.shown_by(target) {
            self.ask(id, now, false, &mut out, &mut Vec::new(), 0);
        }
        out
    }

    fn ask<'a>(&'a self, id: u32, at: i64, pair: bool, out: &mut Vec<Need<'a>>, seen: &mut Vec<(u32, i64, bool)>, depth: usize) {
        let Some(n) = self.node(id).filter(|_| depth < 64 && !seen.contains(&(id, at, pair))) else { return };
        seen.push((id, at, pair));
        let need = match &n.op {
            Op::MediaIn => Need { node: None, path: None, at, shift: 0, pair },
            Op::Clip { path, shift } if !n.off => Need { node: Some(id), path: Some(path), at, shift: *shift, pair },
            Op::Stretch { .. } if !n.off => {
                if let Some(i) = n.inputs[0] {
                    self.ask(i, self.moment(n, at), self.fills(n, i), out, seen, depth + 1);
                }
                return;
            }
            Op::Trails { .. } if !n.off => {
                if let Some(i) = n.inputs[0] {
                    past(&n.op_at(at), at).for_each(|m| self.ask(i, m, false, out, seen, depth + 1));
                }
                return;
            }
            _ => return n.inputs.iter().flatten().for_each(|&i| self.ask(i, at, pair, out, seen, depth + 1)),
        };
        if !out.contains(&need) {
            out.push(need);
        }
        // Its mask may be made from a picture too.
        n.inputs.iter().flatten().for_each(|&i| self.ask(i, at, pair, out, seen, depth + 1));
    }

    /// Whether a Time Stretcher makes pictures between the frames of its input `i`. After another one there are none: that
    /// one gives the exact moment.
    fn fills(&self, node: &Node, i: u32) -> bool {
        matches!(node.op, Op::Stretch { fill, .. } if fill != Fill::Nearest) && !self.leads_to_stretch(i)
    }

    /// `render` from the pictures of `needs(target, now)`, `w`×`h`; one that's missing is clear. `t`: the time everything else
    /// goes by, which is the frame's own unless there's a Time Stretcher.
    pub fn render_with(&self, (w, h): (usize, usize), pics: Vec<Pic>, now: i64, t: i64, target: Option<u32>) -> Img {
        let Some(id) = self.shown_by(target) else { return pics.into_iter().next().map_or_else(|| Img::new(w, h), |p| Rc::unwrap_or_clone(p.img.img(w, h))) };
        let mut given = Given { w, h, pics };
        let mut done = self.pictures(&given, id, now, false, false, t);
        if let Some(d) = done.get_mut(&id) {
            d.1 += 1;
        }
        if !self.stretches(target) {
            given.pics.clear(); // so nodes can work on them in place
        }
        Rc::unwrap_or_clone(self.eval(id, &given, t, &mut done, 0))
    }

    /// The Inspector and what comes after it, first to last, if the Inspector moves the picture and all the others only
    /// move or fade it, or do the same wherever it is (`anywhere`).
    fn placed(&self) -> Option<Vec<&Node>> {
        let (mut all, mut id) = (Vec::new(), self.node(self.output()?)?.inputs[0]);
        while all.len() < 64 {
            let n = self.node(id?)?;
            id = n.inputs.first().copied().flatten();
            match &n.op {
                Op::Inspector(f) if !n.off => {
                    all.push(n);
                    all.reverse();
                    return (!f.xform.is_still() || PLACING.iter().any(|k| n.anim.contains_key(*k))).then_some(all);
                }
                _ if n.off => {}
                Op::Transform(_) | Op::Fade(_) => all.push(n),
                _ if n.anywhere() => all.push(n),
                _ => return None,
            }
        }
        None
    }

    /// The Edit page's position, zoom or rotation is used: on a timeline of another shape the clip then needs the whole frame.
    pub fn is_placed(&self) -> bool {
        self.placed().is_some()
    }

    /// `render_with` for a timeline of another shape: the Inspector moves and scales the whole clip in the timeline's frame, `out`, instead
    /// of inside the clip's own. None if it doesn't move it.
    pub fn render_placed(&self, (w, h): (usize, usize), pics: Vec<Pic>, now: i64, t: i64, out: (usize, usize)) -> Option<Img> {
        let nodes = self.placed()?;
        // Behind a Time Stretcher, things are where they were at the moment it shows.
        let time = |n: &Node| nodes.iter().rev().take_while(|m| m.id != n.id).fold(t, |t, m| self.moment(m, t));
        let op = nodes[0].op_at(time(nodes[0]));
        let (Some(i), Op::Inspector(f)) = (nodes[0].inputs[0].filter(|&i| self.gives(i, 0)), &*op) else { return Some(Img::new(out.0, out.1)) };
        // What doesn't mind where the picture is comes first, on the clip's own frame.
        let (mut own, mut last) = (std::borrow::Cow::Borrowed(self), i);
        for n in nodes.iter().filter(|n| n.anywhere()) {
            if let Some(m) = own.to_mut().node_mut(n.id) {
                m.inputs[0] = Some(last);
            }
            last = n.id;
        }
        let mut src = cropped(own.render_with((w, h), pics, now, t, Some(last)), f);
        let spot = Spot::fit((w, h), out);
        let moves: Vec<&Node> = nodes.iter().copied().filter(|n| !matches!(n.op, Op::Fade(_)) && !n.anywhere()).collect();
        // `k`: how far through each one's exposure.
        let at = |k: f64, (sw, sh): (usize, usize)| {
            let all = moves.iter().fold(IDENTITY, |m, n| mul(&self.placement(n, if n.shutter > 0 { n.open(time(n), k) } else { time(n) }, w, h).0, &m));
            let frame = [spot.w as f64, 0., spot.x as f64 - 0.5, 0., spot.h as f64, spot.y as f64 - 0.5, 0., 0., 1.];
            mul(&frame, &mul(&all, &invert(&track::to_pixels(sw, sh)).unwrap()))
        };
        // Shrunk first, averaging, or fine detail shimmers.
        let m = at(0.5, (w, h));
        let k = (m[0] * m[4] - m[1] * m[3]).abs().sqrt();
        if k < 1.0 {
            src = src.fit(((w as f64 * k).ceil() as usize).max(1), ((h as f64 * k).ceil() as usize).max(1));
        }
        let size = (src.w, src.h);
        let mut img = if moves.iter().any(|n| n.shutter > 0) { motion::expose_onto(src, |k| at(k, size), out, Edge::Clear) } else { motion::onto(&src, &at(0.5, size), out, Edge::Clear) };
        let fade: f32 = nodes.iter().map(|n| if let Op::Fade(f) = n.op { crate::timeline::fade_gain(time(n), f) } else { 1.0 }).product();
        if fade < 1.0 {
            par_rows(&mut img.px, out.0, |_, row| row.iter_mut().for_each(|p| *p = p.map(|c| c * fade)));
        }
        Some(img)
    }

    /// The whole composition as one movement of the clip's `w`×`h` picture at `t`, if it does no more than move, crop and fade it
    /// (also on: whether it moves). Far quicker than `render`, and looks the same. `room`: as `render_placed`, into a frame that big.
    pub fn lay(&self, (w, h): (usize, usize), t: i64, room: Option<(usize, usize)>) -> Option<motion::Lay> {
        let (mut steps, mut id) = (Vec::new(), self.output()?);
        while steps.len() < 64 {
            let n = self.node(id)?;
            match &n.op {
                Op::MediaIn if n.is_bare() => break,
                _ if n.off => {}
                Op::MediaOut => {}
                // A shutter only matters while something moves.
                Op::Inspector(_) | Op::Transform(_) | Op::Fade(_) if n.shutter == 0 || n.anim.is_empty() => steps.push(n),
                _ => return None,
            }
            id = n.inputs.first().copied().flatten()?;
        }
        let (mut out, mut m, mut inspected) = (motion::Lay::still((w, h)), IDENTITY, false);
        for n in steps.iter().rev() {
            let op = n.op_at(t);
            let still = match &*op {
                Op::Fade(f) => {
                    out.fade *= crate::timeline::fade_gain(t, *f);
                    true
                }
                Op::Inspector(f) => {
                    if f.crop != [0.0; 4] {
                        if out.moved || inspected {
                            return None;
                        }
                        out.crop = crop_px(f, w, h);
                    }
                    inspected = true;
                    out.fade *= f.opacity.clamp(0.0, 1.0);
                    f.xform.is_still()
                }
                Op::Transform(x) => x.is_still(),
                _ => return None,
            };
            if !still {
                // In its own frame, the first movement cuts off what leaves it; in a bigger one only what's before the Inspector.
                if out.moved && room.is_none() || room.is_some() && !inspected {
                    return None;
                }
                m = mul(&self.placement(n, t, w, h).0, &m);
                out.moved = true;
            }
        }
        if let Some(room) = room {
            let spot = Spot::fit((w, h), room);
            let frame = [spot.w as f64, 0., spot.x as f64 - 0.5, 0., spot.h as f64, spot.y as f64 - 0.5, 0., 0., 1.];
            out.px = mul(&frame, &mul(&m, &invert(&track::to_pixels(w, h))?));
            out.moved = true;
        } else if out.moved {
            out.px = track::norm_to_px(&m, w, h);
        }
        Some(out)
    }

    /// The pictures of the Media Ins behind node `id` at `at`, cut out by their masks as they are at `t`; `second`: the
    /// frames after those.
    fn pictures(&self, given: &Given, id: u32, at: i64, pair: bool, second: bool, t: i64) -> Done {
        let of = |node: Option<u32>| {
            let mut all = given.pics.iter().filter(move |p| p.node == node);
            // A clip that isn't from a file (titles, adjustment clips) looks the same at any time.
            all.clone().find(|p| (p.at, p.pair) == (at, pair)).or_else(|| all.next().filter(|_| node.is_none()))
        };
        self.nodes.iter().filter(|n| self.depends(id, n.id)).filter_map(|n| {
            let p = match n.op {
                Op::MediaIn => of(None),
                Op::Clip { .. } => of(Some(n.id)),
                _ => None,
            }?;
            let img = p.next.as_ref().filter(|_| second).map_or(&p.img, |n| &n.0);
            let mut img = img.img(given.w, given.h);
            if let Some(i) = n.inputs.first().copied().flatten().filter(|&i| self.gives(i, 0)) {
                let mask = self.eval(i, given, t, &mut self.pictures(given, i, at, pair, second, t), 0);
                img = Rc::new(masked(&Img::new(given.w, given.h), Rc::unwrap_or_clone(img), Some(&mask)));
            }
            Some((n.id, (img, self.uses(n.id))))
        }).collect()
    }

    /// What a Time Stretcher gives at `t`.
    fn stretched(&self, node: &Node, given: &Given, t: i64, depth: usize) -> Img {
        let (Some(i), Op::Stretch { fill, .. }) = (node.inputs[0].filter(|&i| self.gives(i, 0)), &node.op) else { return Img::new(given.w, given.h) };
        let (at, pair) = (self.moment(node, t), self.fills(node, i));
        let get = |t: i64, second: bool| self.eval(i, given, t, &mut self.pictures(given, i, at, pair, second, t), depth + 1);
        // shortcut: files with other frame rates than the clip's own go by its frames; pair them one by one if that's seen.
        let pic = self.fed(given, i, at, pair);
        // Straight from the file: no need to turn both frames into numbers first.
        if let Some(Pic { img: Source::Raw(a), next: Some((Source::Raw(b), _, k)), .. }) = pic
            && self.node(i).is_some_and(|n| matches!(n.op, Op::MediaIn | Op::Clip { .. }) && n.inputs.iter().all(Option::is_none))
            && [a, b].iter().all(|f| (f.width, f.height) == (given.w, given.h))
        {
            return flow::between(*a, *b, *k, *fill);
        }
        match pic.map(|p| (p.start, &p.next)) {
            None => Rc::unwrap_or_clone(get(at, false)),
            Some((start, None)) => Rc::unwrap_or_clone(get(start, false)),
            Some((start, Some((_, next, k)))) => flow::between(&*get(start, false), &*get(*next, true), *k, *fill),
        }
    }

    /// The picture at `at` that node `i` is made from. None behind a node that needs the exact moment.
    fn fed<'a, 'b>(&self, given: &'a Given<'b>, i: u32, at: i64, pair: bool) -> Option<&'a Pic<'b>> {
        let from = |p: &&Pic| self.nodes.iter().any(|n| (if p.node.is_none() { n.op == Op::MediaIn } else { p.node == Some(n.id) }) && self.depends(i, n.id));
        given.pics.iter().filter(|p| (p.at, p.pair) == (at, pair) && !self.leads_to_stretch(i)).filter(from).min_by_key(|p| p.node)
    }

    /// What Trails gives at `t`.
    fn trails(&self, node: &Node, op: &Op, given: &Given, t: i64, depth: usize) -> Img {
        let mut out = Img::new(given.w, given.h);
        let (Some(i), Op::Trails { strength, mix, .. }) = (node.inputs[0].filter(|&i| self.gives(i, 0)), op) else { return out };
        let (w, mut sum) = (given.w, 0.0);
        for (k, m) in past(op, t).enumerate() {
            // Its look goes by that frame's own start, as it did when it was the newest.
            let start = self.fed(given, i, m, false).map_or(m, |p| p.start);
            let img = self.eval(i, given, start, &mut self.pictures(given, i, m, false, false, start), depth + 1);
            let (s, px) = (strength.clamp(0.0, 1.0).powi(k as i32), &img.px);
            par_rows(&mut out.px, w, |y, row| {
                for (o, p) in row.iter_mut().zip(&px[y * w..]) {
                    let left = 1.0 - o[3];
                    *o = std::array::from_fn(|c| match mix {
                        Mix::Average => o[c] + p[c] * s,
                        Mix::Lighten => o[c].max(p[c] * s),
                        Mix::Behind => o[c] + p[c] * s * left,
                    });
                }
            });
            sum += s;
        }
        if *mix == Mix::Average {
            par_rows(&mut out.px, given.w, |_, row| row.iter_mut().for_each(|p| *p = p.map(|v| v / sum)));
        }
        out
    }

    /// What arrives at input `k` of node `id`: what a tracker sees.
    pub fn input_image(&self, id: u32, k: usize, media: &Img, t: i64) -> Img {
        match self.node(id).and_then(|n| n.inputs.get(k).copied().flatten()) {
            Some(src) => self.render(media.clone(), t, Some(src)),
            None => media.clone(),
        }
    }

    /// How many inputs take `id`'s picture.
    fn uses(&self, id: u32) -> usize {
        self.nodes.iter().flat_map(|n| &n.inputs).filter(|i| **i == Some(id)).count()
    }

    /// Where `node` puts the picture it moves at time `t` (which may lie between two frames).
    fn placement(&self, node: &Node, t: i64, w: usize, h: usize) -> (Mat3, Edge) {
        let planar = |p: &Planar| tween(&p.track, t).unwrap_or(IDENTITY);
        let m = match &*node.op_at(t) {
            Op::Transform(x) | Op::Merge { xform: x, .. } | Op::Inspector(ClipFx { xform: x, .. }) => x.matrix(w, h),
            Op::Text(x) => Xform { center: x.center, size: x.size, ..Xform::default() }.matrix(w, h),
            Op::Fx(f) => return fx::placement(f, t, w as f32 / h.max(1) as f32).unwrap_or((IDENTITY, Edge::Clear)),
            Op::Tracker(p) => {
                let (pos, home) = (tween(&p.path, t).unwrap_or(p.center.map(f64::from)), p.home().map(f64::from));
                let d = [pos[0] - home[0], pos[1] - home[1]];
                if p.operation == PointOp::Stabilize { translate(-d[0], -d[1]) } else { translate(d[0], d[1]) }
            }
            Op::PlanarTracker(p) if p.operation == PlanarOp::Steady => invert(&planar(p)).unwrap_or(IDENTITY),
            Op::PlanarTracker(p) => {
                let quad = p.polygon.map(|q| apply(&planar(p), q.map(f64::from)));
                track::fit(Motion::Perspective, &[[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]], &quad).unwrap_or(IDENTITY)
            }
            Op::PlanarTransform { tracker, invert: inv } => match tracker.and_then(|id| self.node(id)).map(|n| &n.op) {
                Some(Op::PlanarTracker(p)) if *inv => invert(&planar(p)).unwrap_or(IDENTITY),
                Some(Op::PlanarTracker(p)) => planar(p),
                _ => IDENTITY,
            },
            _ => IDENTITY,
        };
        (m, Edge::Clear)
    }

    /// `src` where `node` puts it, blurred by the movement while its shutter is open.
    fn moved(&self, node: &Node, src: Rc<Img>, t: i64) -> Img {
        let (w, h) = (src.w, src.h);
        let (m, edge) = self.placement(node, t, w, h);
        if node.shutter > 0 {
            return motion::expose(Rc::unwrap_or_clone(src), |k| self.placement(node, node.open(t, k), w, h).0, edge);
        }
        if m == IDENTITY { Rc::unwrap_or_clone(src) } else { motion::warp(&src, &m, edge) }
    }

    /// Whether anything comes out of a node. A generator or mask that's switched off counts as unplugged: no
    /// foreground, no mask.
    fn gives(&self, id: u32, depth: usize) -> bool {
        self.node(id).is_none_or(|n| !n.off || depth < 64 && !n.op.is_source() && n.inputs.first().copied().flatten().is_some_and(|i| self.gives(i, depth + 1)))
    }

    fn eval(&self, id: u32, given: &Given, t: i64, done: &mut Done, depth: usize) -> Rc<Img> {
        let (w, h) = (given.w, given.h);
        // A picture is handed over at its last use, so the node can work on it in place instead of on a copy.
        if let Some((img, left)) = done.remove(&id) {
            if left > 1 {
                done.insert(id, (img.clone(), left - 1));
            }
            return img;
        }
        let blank = || Img::new(w, h);
        let Some(node) = self.node(id).filter(|_| depth < 64) else { return Rc::new(blank()) };
        let plugged = |i: &u32| self.gives(*i, 0);
        // What comes into these is from other moments.
        let taken = if node.op.other_times() && !node.off { &[] } else { &node.inputs[..] };
        let mut inputs: Vec<Option<Rc<Img>>> = taken.iter().map(|i| i.filter(plugged).map(|i| self.eval(i, given, t, done, depth + 1))).collect();
        let mut input = |k: usize| inputs.get_mut(k).and_then(Option::take);
        // Input 0 is always connected or blank.
        let first = input(0);
        let fed = first.is_some();
        let take = || first.map_or_else(blank, Rc::unwrap_or_clone);
        let op = node.op_at(t);
        let out = match &*op {
            Op::MediaIn | Op::Clip { .. } => blank(), // `render_with` put it in `done`
            _ if node.off => take(),
            Op::MediaOut => take(),
            Op::Stretch { .. } => self.stretched(node, given, t, depth),
            Op::Trails { .. } => self.trails(node, &op, given, t, depth),
            Op::Fx(f) if node.inputs.is_empty() => fx::render(f, &blank(), t),
            Op::Fx(f) => {
                filtered(take(), input(1), |src| if node.shutter > 0 && op.moves() { self.moved(node, Rc::new(src), t) } else { fx::render(f, &src, t) })
            }
            Op::Text(x) if x.text.contains("{time}") || x.rate.is_some() => {
                let s = t.max(0) / (crate::timeline::SEC / 100);
                let clock = format!("{:02}:{:02}:{:02}.{:02}", s / 360_000, s / 6000 % 60, s / 100 % 60, s % 100);
                let mut text = x.text.replace("{time}", &clock);
                if let Some(fps) = x.rate {
                    text = text.replace("{timecode}", &fps.timecode(t + crate::timeline::SEC / 2000)); // a frame may start a tick early
                }
                crate::text::render(&crate::text::Text { text, ..x.clone() }, w, h)
            }
            // shortcut: what's outside the frame isn't drawn, so it can't smear in; draw with a margin if titles flying in show it.
            Op::Text(x) if node.shutter > 0 => {
                let here = invert(&self.placement(node, t, w, h).0).unwrap_or(IDENTITY);
                motion::expose(crate::text::render(x, w, h), |k| mul(&self.placement(node, node.open(t, k), w, h).0, &here), Edge::Clear)
            }
            Op::Text(x) => crate::text::render_at(x, t, w, h),
            Op::Background { color } => {
                let a = color[3];
                Img { w, h, px: vec![[color[0] * a, color[1] * a, color[2] * a, a]; w * h] }
            }
            Op::Merge { mode, blend, .. } => match input(1) {
                None => take(),
                Some(fg) => merge(take(), &self.moved(node, fg, t), *mode, *blend, input(2).as_deref()),
            },
            Op::Transform(_) => self.moved(node, Rc::new(take()), t),
            Op::ColorSpace(c) => filtered(take(), input(1), |mut out| {
                let t = c.prepare();
                par_rows(&mut out.px, w, |_, row| {
                    for p in row.iter_mut() {
                        if p[3] > 0.0 {
                            let a = p[3];
                            let o = t.apply([p[0] / a, p[1] / a, p[2] / a]);
                            *p = [o[0] * a, o[1] * a, o[2] * a, a];
                        }
                    }
                });
                out
            }),
            Op::Invert => filtered(take(), input(1), |mut out| {
                par_rows(&mut out.px, w, |_, row| row.iter_mut().for_each(|p| *p = [p[3] - p[0], p[3] - p[1], p[3] - p[2], p[3]]));
                out
            }),
            Op::Sharpen { amount, size } => {
                filtered(take(), input(1), |mut out| {
                    let r = (size * h as f32 / 1080.0).round().max(1.0) as usize;
                    let b = blur(&out, r, r);
                    par_rows(&mut out.px, w, |y, row| {
                        for (o, b) in row.iter_mut().zip(&b.px[y * w..]) {
                            for c in 0..3 {
                                o[c] = (o[c] + amount * (o[c] - b[c])).max(0.0);
                            }
                        }
                    });
                    out
                })
            }
            Op::Glow { size, threshold, gain } => {
                filtered(take(), input(1), |mut out| {
                let mut bright = out.clone();
                par_rows(&mut bright.px, w, |_, row| {
                    for p in row.iter_mut() {
                        let k = smoothstep(*threshold, 1.0, luma(*p));
                        *p = [p[0] * k, p[1] * k, p[2] * k, 0.0];
                    }
                });
                let r = (size * h as f32 / 1080.0 / 2.0).round() as usize;
                let b = blur(&bright, r, r);
                par_rows(&mut out.px, w, |y, row| {
                    for (o, b) in row.iter_mut().zip(&b.px[y * w..]) {
                        for c in 0..3 {
                            o[c] += gain * b[c];
                        }
                    }
                });
                out
                })
            }
            Op::Gradient { start, end, radial, angle } => {
                let mut out = Img::new(w, h);
                let (ca, sa) = (angle.to_radians().cos(), angle.to_radians().sin());
                let aspect = w as f32 / h.max(1) as f32;
                par_rows(&mut out.px, w, |y, row| {
                    for (x, p) in row.iter_mut().enumerate() {
                        let (u, v) = ((x as f32 + 0.5) / w as f32 - 0.5, (y as f32 + 0.5) / h as f32 - 0.5);
                        let k = if *radial { ((u * aspect).hypot(v) / (0.5 * aspect.hypot(1.0))).min(1.0) } else { (u * ca - v * sa + 0.5).clamp(0.0, 1.0) };
                        let c: [f32; 4] = std::array::from_fn(|i| start[i] + (end[i] - start[i]) * k);
                        *p = [c[0] * c[3], c[1] * c[3], c[2] * c[3], c[3]];
                    }
                });
                out
            }
            Op::ChromaKey { key, tolerance, softness, spill } => {
                let mut out = take();
                let dom = (0..3).max_by(|&a, &b| key[a].total_cmp(&key[b])).unwrap_or(1);
                par_rows(&mut out.px, w, |_, row| {
                    for p in row.iter_mut() {
                        let a = p[3];
                        if a <= 0.0 {
                            continue;
                        }
                        let mut c = [p[0] / a, p[1] / a, p[2] / a];
                        let d = ((c[0] - key[0]).powi(2) + (c[1] - key[1]).powi(2) + (c[2] - key[2]).powi(2)).sqrt() / 3f32.sqrt();
                        let k = smoothstep(*tolerance, tolerance + softness, d);
                        let others = (0..3).filter(|&i| i != dom).map(|i| c[i]).fold(0.0, f32::max);
                        c[dom] -= spill * (c[dom] - others).max(0.0);
                        let na = a * k;
                        *p = [c[0] * na, c[1] * na, c[2] * na, na];
                    }
                });
                out
            }
            Op::LumaKey { low, high, invert } => {
                let mut out = take();
                par_rows(&mut out.px, w, |_, row| {
                    for p in row.iter_mut() {
                        let a = p[3];
                        let l = if a > 0.0 { luma(*p) / a } else { 0.0 };
                        let k = smoothstep(*low, *high, l);
                        let k = if *invert { 1.0 - k } else { k };
                        *p = p.map(|v| v * k);
                    }
                });
                out
            }
            Op::Vignette { amount, size, softness } => filtered(take(), input(1), |mut out| {
                par_rows(&mut out.px, w, |y, row| {
                    for (x, p) in row.iter_mut().enumerate() {
                        let (u, v) = ((x as f32 + 0.5) / w as f32 * 2.0 - 1.0, (y as f32 + 0.5) / h as f32 * 2.0 - 1.0);
                        let k = 1.0 - amount * smoothstep(*size, size + softness, u.hypot(v) / 2f32.sqrt());
                        p[0] *= k;
                        p[1] *= k;
                        p[2] *= k;
                    }
                });
                out
            }),
            Op::Grain { amount, size } => filtered(take(), input(1), |mut out| {
                let (cell, seed) = ((size * h as f32 / 1080.0).max(1.0), (t / 100_000) as u32); // a new pattern every 10 ms of source time
                par_rows(&mut out.px, w, |y, row| {
                    for (x, p) in row.iter_mut().enumerate() {
                        let n = amount * noise((x as f32 / cell) as u32, (y as f32 / cell) as u32, seed) * p[3];
                        for c in 0..3 {
                            p[c] = (p[c] + n).max(0.0);
                        }
                    }
                });
                out
            }),
            Op::Dissolve { mix } => match input(1) {
                None => take(),
                Some(fg) => {
                    let (mut out, fg): (Img, &Img) = (take(), &fg);
                    let k = mix.clamp(0.0, 1.0);
                    par_rows(&mut out.px, w, |y, row| {
                        for (o, f) in row.iter_mut().zip(&fg.px[y * w..]) {
                            *o = std::array::from_fn(|i| o[i] + (f[i] - o[i]) * k);
                        }
                    });
                    out
                }
            },
            Op::Fade(f) => {
                let mut src = take();
                let k = crate::timeline::fade_gain(t, *f);
                if k < 1.0 {
                    par_rows(&mut src.px, w, |_, row| row.iter_mut().for_each(|p| *p = p.map(|c| c * k)));
                }
                src
            }
            Op::Inspector(f) => self.moved(node, Rc::new(cropped(take(), f)), t),
            Op::Blur { size, lock } => {
                let r = |s: f32| (s.max(0.0) * h as f32 / 1080.0 / 2.0).round() as usize;
                filtered(take(), input(1), |src| blur(&src, r(size[0]), r(if *lock { size[0] } else { size[1] })))
            }
            Op::ColorCorrect { lift, gamma, gain, contrast, saturation } => filtered(take(), input(1), |mut out| {
                let (lift, gamma, gain, contrast, sat) = (*lift, gamma.max(0.01), *gain, *contrast, *saturation);
                par_rows(&mut out.px, w, |_, row| {
                    for p in row.iter_mut() {
                        let a = p[3];
                        if a <= 0.0 {
                            continue;
                        }
                        let mut c = [p[0] / a, p[1] / a, p[2] / a];
                        for v in &mut c {
                            *v = *v * gain + lift * (1.0 - *v);
                            *v = (*v - 0.5) * contrast + 0.5;
                            // Kept within a generous HDR range: extreme settings would otherwise overflow to inf/NaN.
                            *v = v.clamp(0.0, 16.0).powf(1.0 / gamma).min(16.0);
                        }
                        let l = 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
                        *p = [(l + (c[0] - l) * sat) * a, (l + (c[1] - l) * sat) * a, (l + (c[2] - l) * sat) * a, a];
                    }
                });
                out
            }),
            Op::Smart(m) => {
                let mut img = take();
                // Straight brightness: the picture may already have see-through parts.
                if let Some(k) = m.coverage(t, w, h, |i| luma(img.px[i]) / img.px[i][3].max(1e-3)) {
                    img.px.iter_mut().zip(k).for_each(|(p, k)| *p = p.map(|v| v * k));
                }
                img
            }
            Op::Polygon(p) if p.open && fed => take(), // still being drawn
            Op::Rectangle(_) | Op::Ellipse(_) | Op::Polygon(_) => {
                let mut out = if let Op::Polygon(_) = &*op { node.polygon(t, w, h) } else { node.shape(t, w, h) };
                if fed {
                    let before = take();
                    par_rows(&mut out.px, w, |y, row| row.iter_mut().zip(&before.px[y * w..]).for_each(|(p, b)| *p = [node.combine.of(b[3], p[3]); 4]));
                }
                out
            }
            Op::Tracker(PointTrack { operation: PointOp::None, .. }) | Op::PlanarTracker(Planar { operation: PlanarOp::Track, .. }) => take(),
            Op::Tracker(PointTrack { operation: PointOp::Stabilize, .. }) | Op::PlanarTracker(Planar { operation: PlanarOp::Steady, .. }) | Op::PlanarTransform { .. } => self.moved(node, Rc::new(take()), t),
            // Match Move and Corner Pin put the foreground over the background.
            Op::Tracker(_) | Op::PlanarTracker(_) => match input(1) {
                None => take(),
                Some(fg) => merge(take(), &self.moved(node, fg, t), Blend::Normal, 1.0, None),
            },
        };
        let (out, left) = (Rc::new(out), self.uses(id));
        if left > 1 {
            done.insert(id, (out.clone(), left - 1));
        }
        out
    }
}

/// `Img::graded` for bytes, multiplied by their alpha before and after.
pub fn grade_bytes(rgba: &mut [u8], w: usize, g: &Grade, spot: Spot, t: i64) {
    let clear = std::sync::atomic::AtomicBool::new(false);
    par_chunks(rgba, w * 4, |_, row| {
        if row.chunks_exact(4).any(|p| p[3] < 255) {
            clear.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    });
    let old = clear.into_inner().then(|| rgba.to_vec());
    if let Some(old) = &old {
        par_chunks(rgba, w * 4, |y, row| {
            for (p, o) in row.chunks_exact_mut(4).zip(old[y * w * 4..].chunks_exact(4)) {
                let a = (o[3] as u32).max(1);
                (0..3).for_each(|c| p[c] = ((o[c] as u32 * 255 + a / 2) / a).min(255) as u8);
                p[3] = 255;
            }
        });
    }
    g.apply_cut(rgba, w, spot, t);
    if old.is_some() || g.cuts() {
        par_chunks(rgba, w * 4, |y, row| {
            for (x, p) in row.chunks_exact_mut(4).enumerate() {
                let a = (p[3] as u32 * old.as_ref().map_or(255, |o| o[(y * w + x) * 4 + 3] as u32) + 127) / 255;
                (0..3).for_each(|c| p[c] = ((p[c] as u32 * a + 127) / 255) as u8);
                p[3] = a as u8;
            }
        });
    }
}

/// A clip's look over one decoded frame (straight RGBA bytes): composition (at `view`, or its output), then grade.
pub fn process(rgba: Cow<[u8]>, w: usize, h: usize, t: i64, comp: Option<&Comp>, view: Option<u32>, grade: Option<&Grade>) -> Vec<u8> {
    let (comp, grade) = (comp.filter(|c| !c.is_passthrough(view)), grade.filter(|g| !g.is_identity()));
    let Some(c) = comp else {
        let mut out = rgba.into_owned();
        if let Some(g) = grade {
            g.apply_rgba(&mut out, w, t);
        }
        return out;
    };
    // Graded before it lies over black, as a layer is: what's clear or faded out stays black.
    // Detail looks around each pixel, also beside the picture's edges: `Img::graded` sees to that.
    let detail = grade.is_some_and(|g| g.nodes().any(|n| n.detail != 0.0 && !n.off));
    let Some(lay) = Some(c).filter(|_| view.is_none() && !detail).and_then(|c| c.lay((w, h), t, None)) else {
        let img = c.render(Img::from_rgba(&rgba, w, h), t, view);
        return if let Some(g) = grade { img.graded(g, Spot::all(w, h), t) } else { img }.to_rgba();
    };
    let mut out = [0, 0, 0, if grade.is_some() { 0 } else { 255 }].repeat(w * h);
    lay.over(&rgba, w, &mut out, w);
    if let Some(g) = grade {
        grade_bytes(&mut out, w, g, Spot::all(w, h), t);
        par_chunks(&mut out, w * 4, |_, row| row.chunks_exact_mut(4).for_each(|p| p[3] = 255));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(w: usize, h: usize, c: [f32; 4]) -> Img {
        Img { w, h, px: vec![c; w * h] }
    }

    /// A dark 100x10 frame with one white column at `x`; and where the brightest column ended up.
    fn column(x: usize) -> Img {
        let mut img = solid(100, 10, [0.0, 0.0, 0.0, 1.0]);
        for y in 0..10 {
            img.px[y * 100 + x] = [1.0; 4];
        }
        img
    }
    fn brightest(img: &Img) -> usize {
        (0..100).max_by(|&a, &b| img.px[5 * 100 + a][0].total_cmp(&img.px[5 * 100 + b][0])).unwrap()
    }

    /// Every tracker operation renders the motion it tracked (paths made by hand: 0.1 to the right at t=1).
    #[test]
    #[ignore]
    fn blur_parts_speed() {
        let rgba: Vec<u8> = (0..1920 * 1080 * 4).map(|i| (i * 7 % 251) as u8).collect();
        for threads in [0, 5] {
            set_threads(threads);
            let mid = |name: &str, f: &mut dyn FnMut()| {
                let mut v: Vec<f64> = (0..15).map(|_| { let t = std::time::Instant::now(); f(); t.elapsed().as_secs_f64() * 1000.0 }).collect();
                v.sort_by(f64::total_cmp);
                println!("{threads:2} threads, {name}: {:.1} ms", v[7]);
            };
            let img = Img::from_rgba(&rgba, 1920, 1080);
            mid("empty picture", &mut || { std::hint::black_box(Img::new(1920, 1080)); });
            mid("copy", &mut || { std::hint::black_box(img.clone()); });
            mid("from bytes", &mut || { std::hint::black_box(Img::from_rgba(&rgba, 1920, 1080)); });
            mid("to bytes", &mut || { std::hint::black_box(img.to_rgba()); });
            mid("moved", &mut || { std::hint::black_box(motion::warp(&img, &Xform { size: 1.1, ..Default::default() }.matrix(1920, 1080), Edge::Clear)); });
            for r in [4, 12, 24] { mid(&format!("blur {r}"), &mut || { std::hint::black_box(blur(&img, r, r)); }); }
            mid("smaller", &mut || { std::hint::black_box(coarse(&img, 2, 2)); });
            let small = coarse(&img, 2, 2);
            mid("larger", &mut || { std::hint::black_box(fine(&small, 1920, 1080, 2, 2)); });
            mid("small blurred", &mut || { std::hint::black_box(boxes(&small, (6, 0.5), (6, 0.5))); });
        }
        set_threads(0);
    }

    /// Wide blurs are made on a smaller picture; nobody can tell.
    /// A mask on a Media In cuts the picture out before anything else, wherever it goes from there.
    #[test]
    fn media_ins_take_a_mask() {
        let (w, h) = (64, 36);
        let red = || Img { w, h, px: vec![[1.0, 0.0, 0.0, 1.0]; w * h] };
        let mut c = Comp::new();
        let (media, out) = (c.nodes[0].id, c.output().unwrap());
        let mask = c.add(Op::Rectangle(Shape { size: [0.5, 0.5], ..Default::default() }), [0.0; 2]);
        assert_eq!(c.best_input(mask, media), Some(0));
        assert!(c.is_opaque() && c.is_passthrough(None) && c.lay((w, h), 0, None).is_some());
        assert!(c.connect(mask, media, 0));
        assert!(!c.is_opaque() && !c.is_passthrough(None) && !c.is_passthrough(Some(media)) && c.lay((w, h), 0, None).is_none());
        assert_eq!(c.chain(), [media, out], "the mask isn't a step of the picture");
        let ends = |c: &Comp| { let i = c.render(red(), 0, None); (i.px[0], i.px[h / 2 * w + w / 2]) };
        let cut = ([0.0; 4], [1.0, 0.0, 0.0, 1.0]);
        assert_eq!(ends(&c), cut);
        // Taken by two nodes it's cut out once for both.
        let m = c.merge_over(media, media);
        c.connect(media, m, 0);
        c.connect(media, m, 1);
        assert_eq!(ends(&c), cut);
        // Behind a Time Stretcher too. A mask that's off is none.
        let mut s = Comp::new();
        let (media, out) = (s.nodes[0].id, s.output().unwrap());
        let mask = s.add(Op::Rectangle(Shape { size: [0.5, 0.5], ..Default::default() }), [0.0; 2]);
        s.connect(mask, media, 0);
        let st = s.add(Op::Stretch { frame: 0.0, fill: Fill::Flow, count: None }, [0.0; 2]);
        s.connect(media, st, 0);
        s.connect(st, out, 0);
        s.settle((0, crate::timeline::SEC), false, Fps(30, 1));
        assert_eq!(ends(&s), cut);
        s.node_mut(mask).unwrap().off = true;
        assert_eq!(ends(&s).0, [1.0, 0.0, 0.0, 1.0]);
        // Another file's node works alike, needs what its mask is made from, and gives nothing of its mask when it's off or goes.
        let mut c = Comp::new();
        let out = c.output().unwrap();
        let own = c.nodes[0].id;
        let file = c.add(Op::Clip { path: "b.mp4".into(), shift: 0 }, [0.0; 2]);
        let key = c.add(Op::LumaKey { low: 0.1, high: 0.2, invert: false }, [0.0; 2]);
        c.connect(own, key, 0);
        c.connect(key, file, 0);
        c.connect(file, out, 0);
        assert_eq!(c.needs(None, 0).len(), 2);
        assert!(!c.fits_wire(file, own));
        c.node_mut(file).unwrap().off = true;
        assert_eq!(ends(&c).1, [0.0; 4]);
        c.remove(file);
        assert_eq!(c.node(out).unwrap().inputs[0], None);
    }

    #[test]
    fn wide_blurs_look_like_exact_ones() {
        for (w, h) in [(320, 180), (199, 149)] {
            // Hard edges, a cut-out, and single dots (not at the border, which counts on and on in an exact one).
            let img = Img { w, h, px: (0..w * h).map(|i| {
                let (x, y) = (i % w, i / w);
                let a = if (x / 40 + y / 30) % 3 == 0 { 0.0 } else { 1.0 };
                [((x / 25) % 2) as f32 * a, if i % 997 == 0 && (4..w - 4).contains(&x) && (4..h - 4).contains(&y) { a } else { 0.2 * a }, x as f32 / w as f32 * a, a]
            }).collect() };
            for (rx, ry) in [(1, 1), (3, 0), (0, 4), (4, 9), (11, 11), (12, 12), (17, 17), (24, 24), (40, 40), (30, 0), (5, 26)] {
                // Three plain averages each way.
                let mut exact = img.clone();
                for (r, down) in [(rx, false), (ry, true)].into_iter().flat_map(|k| [k; 3]) {
                    let was = exact.clone();
                    let get = |i: usize, d: isize| {
                        let (x, y) = ((i % w) as isize + if down { 0 } else { d }, (i / w) as isize + if down { d } else { 0 });
                        was.px[y.clamp(0, h as isize - 1) as usize * w + x.clamp(0, w as isize - 1) as usize]
                    };
                    let r = r as isize;
                    for (i, o) in exact.px.iter_mut().enumerate() {
                        *o = (-r..=r).map(|d| get(i, d)).fold([0.0; 4], |s, p| std::array::from_fn(|c| s[c] + p[c])).map(|v| v / (2 * r + 1) as f32);
                    }
                }
                let (worst, at) = blur(&img, rx, ry).px.iter().zip(&exact.px).enumerate().map(|(i, (a, b))| ((0..4).map(|c| (a[c] - b[c]).abs()).fold(0.0, f32::max), (i % w, i / w)))
                    // Within a blur's reach of the border what lies past it counts, and that's made up either way.
                    .map(|(off, (x, y))| (if x.min(w - 1 - x) < 2 * rx || y.min(h - 1 - y) < 2 * ry { off / 4.0 } else { off }, (x, y)))
                    .max_by(|a, b| a.0.total_cmp(&b.0)).unwrap();
                assert!(worst < 1.5 / 255.0, "{w}x{h} {rx} {ry}: {} levels off at {at:?}", worst * 255.0);
            }
        }
    }

    /// A picture lower or narrower than the shares work is handed out in is done all the same.
    #[test]
    fn thin_pictures_are_blurred_too() {
        for (w, h) in [(200, 10), (10, 200), (3, 3)] {
            let img = Img { w, h, px: (0..w * h).map(|i| [(i % 7) as f32 / 7.0, 0.5, 0.2, 1.0]).collect() };
            let many = blur(&img, 2, 2);
            set_threads(1);
            let one = blur(&img, 2, 2);
            set_threads(0);
            assert!(many == one && many.px[w * h / 2][3] > 0.99, "{w}x{h}");
        }
    }

    /// A new Time Stretcher changes nothing, not even beyond the clip's ends (a transition shows some of that); a copy in a clip
    /// with another frame rate shows the same moments by that clip's numbers.
    #[test]
    fn a_new_stretcher_changes_nothing() {
        let frame = |n: i64| Fps(30, 1).time_of(n);
        for back in [false, true] {
            let mut c = Comp::new();
            let (media, slow) = (c.nodes[0].id, c.add(Op::Stretch { frame: 0.0, fill: Fill::Flow, count: None }, [0.0; 2]));
            c.insert_after(media, slow);
            c.settle((frame(10), frame(50)), back, Fps(30, 1));
            for n in 2..60 {
                let at = if back { frame(n + 1) - SEC / 1000 } else { frame(n) };
                assert!((c.shown_at(at) - frame(n)).abs() < 100, "{back} {n}: {}", c.shown_at(at));
            }
            let keys = &mut c.node_mut(slow).unwrap().anim.get_mut(FRAME).unwrap().keys;
            keys[1].v = 20.0;
            let was: Vec<i64> = (10..60).map(|n| c.shown_at(frame(n))).collect();
            assert!((40..49).all(|i| was[i] == was[40]), "an end that was changed holds");
            c.settle((frame(10), frame(50)), back, Fps(60, 1));
            assert_eq!(c.node(slow).unwrap().anim[FRAME].keys[1].v, 40.0);
            if !back {
                assert!((10..60).all(|n| (c.shown_at(frame(n)) - was[n as usize - 10]).abs() < 100));
            }
        }
    }

    /// The frame that's on screen, on whatever input its Time Stretcher sits.
    #[test]
    fn a_stretched_foreground_tells_its_moment() {
        let mut c = Comp::new();
        let (media, out) = (c.nodes[0].id, c.output().unwrap());
        let slow = c.stretch(0.5, Fill::Flow);
        let back = c.add(Op::catalog().into_iter().find(|o| o.1.label() == "Background").unwrap().1, [0.0; 2]);
        c.connect(media, slow, 0);
        c.merge_into(back, slow, out, 0);
        assert!((c.shown_at(SEC) - SEC / 2).abs() < SEC / 1000 && Comp::new().shown_at(500) == 500);
    }

    #[test]
    fn wires_find_their_input_and_nodes_move_between_wires() {
        let mut c = Comp::new();
        let (media, out) = (c.nodes.iter().find(|n| n.op == Op::MediaIn).unwrap().id, c.output().unwrap());
        let shape = c.add(Op::Rectangle(Shape::default()), [0.0; 2]);
        let blur = c.add(Op::Blur { size: [1.0; 2], lock: true }, [0.0; 2]);
        let merge = c.add(Op::Merge { mode: Blend::Normal, blend: 1.0, xform: Xform::default() }, [0.0; 2]);
        // Background, then foreground, then the background again; shapes to the mask, also when blurred.
        assert_eq!(c.best_input(media, merge), Some(0));
        assert!(c.connect(media, merge, 0));
        assert_eq!(c.best_input(media, merge), Some(1));
        assert!(c.connect(media, merge, 1));
        assert_eq!((c.best_input(media, merge), c.best_input(shape, merge)), (Some(0), Some(2)));
        assert!(c.connect(shape, blur, 0));
        assert_eq!((c.best_input(blur, merge), c.best_input(shape, out), c.best_input(media, shape)), (Some(2), Some(0), None));

        // Media In → Merge → Media Out: taken out, the chain closes and the merge keeps its foreground.
        assert!(c.connect(merge, out, 0));
        c.detach(merge);
        assert_eq!((c.node(out).unwrap().inputs[0], &c.node(merge).unwrap().inputs[..]), (Some(media), &[None, Some(media), None][..]));
        assert!(c.insert_into(merge, media, out, 0));
        assert_eq!((c.node(out).unwrap().inputs[0], c.node(merge).unwrap().inputs[0]), (Some(merge), Some(media)));
        // A generator has no way in, and a node can't go upstream of what feeds it: nothing changes.
        c.detach(merge);
        let before = c.clone();
        assert!(!c.insert_into(shape, media, out, 0));
        let filter = c.add(Op::Invert, [0.0; 2]);
        assert!(c.connect(media, filter, 0) && c.connect(filter, merge, 1));
        let with = c.clone();
        assert!(!c.insert_into(merge, media, filter, 0));
        assert!(c == with && before.nodes.len() + 1 == c.nodes.len());
    }

    /// Every node that moves something smears it while its shutter is open, and only while it moves.
    #[test]
    fn motion_blur_smears_what_moves() {
        let width = |img: &Img| (0..img.w).filter(|&x| img.px[img.w * (img.h / 2) + x][..].iter().any(|v| *v > 0.1 && *v < 0.95)).count();
        let sec = crate::timeline::SEC;
        // Half the frame a second from left to right, the shutter open for a tenth of a second: 10 of 200 pixels.
        let slide = |op: Op, media: bool| {
            let mut c = Comp::new();
            let id = c.add(op, [0.0; 2]);
            let src = c.nodes[0].id;
            match c.node(id).unwrap().inputs.len() {
                _ if c.is_shape(id) => drop(c.connect(id, c.output().unwrap(), 0)),
                0 => drop(c.connect(id, c.output().unwrap(), 0)),
                n => {
                    c.insert_after(src, id);
                    if n > 1 && media {
                        let bg = c.add(Op::Background { color: [0.0, 0.0, 0.0, 1.0] }, [0.0; 2]);
                        c.connect(bg, id, 0);
                        c.connect(src, id, 1);
                    }
                }
            }
            let n = c.node_mut(id).unwrap();
            if n.op.values().iter().any(|v| v.0 == "Center X") {
                n.anim.insert("Center X".into(), Curve { keys: [(0, 0.25), (sec, 0.75)].map(|(t, v)| crate::anim::Key { t, v, interp: crate::anim::Interp::Linear, bend: [None; 2] }).into() });
            }
            (c, id)
        };
        let track: BTreeMap<i64, [f32; 2]> = (0..=30).map(|i| (i * sec / 30, [0.25 + i as f32 / 60.0, 0.5])).collect();
        let plane = Planar { operation: PlanarOp::CornerPin, polygon: [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]], track: (0..=30).map(|i| (i * sec / 30, translate(i as f64 / 60.0 - 0.25, 0.0))).collect(), ..Planar::default() };
        for (op, media) in [
            (Op::Transform(Xform::default()), false),
            (Op::Merge { mode: Blend::Normal, blend: 1.0, xform: Xform::default() }, true),
            (Op::Inspector(ClipFx::default()), false),
            (Op::Rectangle(Shape { size: [0.2, 0.4], softness: 0.0, ..Shape::default() }), false),
            (Op::Text(crate::text::Text { text: "I".into(), size: 0.6, ..Default::default() }), false),
            (Op::Tracker(PointTrack { operation: PointOp::MatchMove, center: [0.5, 0.5], path: track, ..PointTrack::default() }), true),
            (Op::PlanarTracker(plane), true),
        ] {
            let (mut c, id) = slide(op, media);
            let mut img = Img::new(200, 112);
            (0..112).for_each(|y| (90..110).for_each(|x| img.px[y * 200 + x] = [1.0; 4]));
            let name = c.node(id).unwrap().op.label();
            assert!(c.node(id).unwrap().op.moves(), "{name}");
            let still = width(&c.render(img.clone(), sec / 2, None));
            c.node_mut(id).unwrap().shutter = sec / 10;
            let blurred = width(&c.render(img.clone(), sec / 2, None));
            assert!(blurred >= still + 12 && blurred <= still + 24, "{name}: {still} then {blurred}");
            if !c.node(id).unwrap().anim.is_empty() {
                let after = width(&c.render(img, 2 * sec, None));
                assert!(after <= still + 2, "{name}: it stands still by then, {after}");
            }
        }
        // The shake comes with it; saved projects without the setting have none.
        let mut c = Comp::new();
        let id = c.add_effect(Op::Fx(Fx::named("Camera Shake")));
        assert_eq!(c.node(id).unwrap().shutter, SHUTTER);
        let text = serde_json::to_string(&c).unwrap();
        assert!(serde_json::from_str::<Comp>(&text).unwrap() == c);
        assert_eq!(serde_json::from_str::<Comp>(&text.replace(&format!(",\"shutter\":{SHUTTER}"), "")).unwrap().node(id).unwrap().shutter, 0);
    }

    #[test]
    fn tracker_operations_move_the_picture() {
        let one = |op: Op, fg: bool| {
            let mut c = Comp::new();
            let id = c.add(op, [0.0, 0.0]);
            let src = c.nodes[0].id; // Media In
            c.insert_after(src, id);
            if fg {
                let bg = c.add(Op::Background { color: [0.0, 0.0, 0.0, 1.0] }, [0.0, 0.0]);
                c.connect(bg, id, 0);
                c.connect(src, id, 1); // the clip is the foreground
            }
            c
        };
        let point = |op| {
            let mut p = PointTrack { operation: op, reference: Some(0), ..PointTrack::default() };
            p.path.insert(0, [0.5, 0.5]);
            p.path.insert(1, [0.6, 0.5]);
            Op::Tracker(p)
        };
        // Stabilize: a feature that moved to x=60 is put back at its home, x=50.
        assert_eq!(brightest(&one(point(PointOp::Stabilize), false).render(column(60), 1, None)), 50);
        // Match Move: the foreground follows the point, 50 → 60.
        assert_eq!(brightest(&one(point(PointOp::MatchMove), true).render(column(50), 1, None)), 60);

        let planar = |op| {
            let mut p = Planar { operation: op, reference: Some(0), ..Planar::default() };
            p.track.insert(0, IDENTITY);
            p.track.insert(1, translate(0.1, 0.0));
            p
        };
        // Steady: undoes the surface's motion.
        assert_eq!(brightest(&one(Op::PlanarTracker(planar(PlanarOp::Steady)), false).render(column(60), 1, None)), 50);
        // Corner Pin: the foreground (whole frame) is pinned into the tracked quad, which moved 0.1.
        let mut pin = planar(PlanarOp::CornerPin);
        pin.polygon = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
        assert_eq!(brightest(&one(Op::PlanarTracker(pin), true).render(column(50), 1, None)), 60);
        // Planar Transform: moves its input like the tracked surface (and back when inverted).
        for (inv, want) in [(false, 60), (true, 40)] {
            let mut c = one(Op::PlanarTracker(planar(PlanarOp::Track)), false);
            let tracker = c.nodes.last().unwrap().id;
            let pt = c.add(Op::PlanarTransform { tracker: Some(tracker), invert: inv }, [0.0, 0.0]);
            c.insert_after(tracker, pt);
            assert_eq!(brightest(&c.render(column(50), 1, None)), want, "invert {inv}");
        }
    }

    /// Every outline, pills and thin slivers included, is convex with no tiny edges (egui spikes on those).
    #[test]
    fn rounded_outlines_have_no_spikes() {
        assert!(rounded_outline(-0.75, 20.0, 3.0, 4.0, 10).iter().all(|p| p[0] == 0.0), "thinner than nothing");
        for (hw, hh, r) in [(1.5, 6.0, 1.5), (6.0, 1.5, 1.5), (1.5, 1.5, 1.5), (40.0, 10.0, 10.0), (40.0, 30.0, 8.0), (2.0, 9.0, 0.0), (5.0, 5.0, 99.0)] {
            let pts = rounded_outline(hw, hh, r, 4.0, 10);
            let n = pts.len();
            for i in 0..n {
                let (a, b, c) = (pts[i], pts[(i + 1) % n], pts[(i + 2) % n]);
                assert!((b[0] - a[0]).hypot(b[1] - a[1]) > 0.01, "{hw}x{hh} r{r}: tiny edge at {i}");
                let cross = (b[0] - a[0]) * (c[1] - b[1]) - (b[1] - a[1]) * (c[0] - b[0]);
                assert!(cross >= -1e-4, "{hw}x{hh} r{r}: turns back at {i}: {a:?} {b:?} {c:?}");
                assert!(a[0].abs() <= hw + 1e-3 && a[1].abs() <= hh + 1e-3);
            }
        }
    }

    #[test]
    fn clip_fx_resets_one_part_and_its_keys() {
        let mut c = Comp::new();
        let id = c.inspector();
        let n = c.node_mut(id).unwrap();
        if let Op::Inspector(f) = &mut n.op {
            f.xform.center = [0.2, 0.7];
            f.xform.size = 2.0;
            f.xform.flip_h = true;
            f.crop = [0.1, 0.0, 0.2, 0.0];
            f.opacity = 0.5;
        }
        let mut k = crate::anim::Curve::default();
        k.set(0, 1.5);
        n.anim.insert("Size".into(), k.clone());
        n.anim.insert("Crop Left".into(), k);
        assert!(c.reset_clip_fx(FxPart::Transform));
        let n = c.node(id).unwrap();
        let Op::Inspector(f) = &n.op else { panic!() };
        assert_eq!(f.xform, Xform::default(), "position, zoom, rotation and flips are back");
        assert_eq!((f.crop, f.opacity), ([0.1, 0.0, 0.2, 0.0], 0.5), "crop and opacity untouched");
        assert_eq!(n.anim.keys().collect::<Vec<_>>(), ["Crop Left"], "the zoom keys went, the crop's stayed");
        assert!(!c.reset_clip_fx(FxPart::Transform), "nothing left to reset");
        assert!(c.reset_clip_fx(FxPart::Crop) && c.reset_clip_fx(FxPart::Opacity));
        assert!(c.is_passthrough(None), "all reset: the clip renders untouched");
    }

    #[test]
    fn squircle_corners_sit_between_square_and_round() {
        // Points of the outline lie on |x|^n + |y|^n = r^n around their corner centre.
        let pts = rounded_outline(10.0, 5.0, 4.0, 4.0, 8);
        assert_eq!(pts.len(), 36);
        let p = pts[4]; // halfway round the top-right corner, centred at (6, -1)
        let (dx, dy) = (p[0] - 6.0, p[1] + 1.0);
        assert!((dx.abs().powi(4) + dy.abs().powi(4) - 4f32.powi(4)).abs() < 1e-2, "{p:?}");
        // A squircle mask covers more of the corner than a circular one, less than a square.
        let cover = |sq: bool, corner: f32| {
            let s = Shape { size: [1.0, 1.0], corner, squircle: sq, softness: 0.0, ..Shape::default() };
            s.render(100, 100, false).px.iter().filter(|p| p[3] > 0.5).count()
        };
        let (round, squircle, square) = (cover(false, 0.3), cover(true, 0.3), cover(false, 0.0));
        assert!(round < squircle && squircle < square, "{round} < {squircle} < {square}");
    }

    /// Every node, with every value at its minimum, maximum, zero and far outside, on tiny and odd-sized frames:
    /// no panics, and only finite pixels come out (a NaN would blank the frame or a whole render).
    /// The usual formulas, on solid colours, and nothing changes where the picture on top is clear.
    #[test]
    fn blend_modes_match_their_formulas() {
        let px = |c: [f32; 4]| Img { w: 1, h: 1, px: vec![c] };
        let (b, f) = ([0.2, 0.6, 0.9, 1.0], [0.5, 0.25, 0.8, 1.0]);
        for (mode, want) in [
            (Blend::Overlay, [0.2, 0.4, 0.96]),
            (Blend::HardLight, [0.2, 0.3, 0.96]),
            (Blend::SoftLight, [0.2, 0.48, 0.929_210]),
            (Blend::ColorDodge, [0.4, 0.8, 1.0]),
            (Blend::ColorBurn, [0.0, 0.0, 0.875]),
            (Blend::Subtract, [0.0, 0.35, 0.1]),
        ] {
            let o = merge(px(b), &px(f), mode, 1.0, None).px[0];
            assert!((0..3).all(|i| (o[i] - want[i]).abs() < 1e-4), "{mode:?}: {o:?}");
        }
        for mode in Blend::ALL {
            assert_eq!(merge(px(b), &px([0.0; 4]), mode, 1.0, None).px[0], b);
            let o = merge(px([0.0; 4]), &px(f), mode, 1.0, None).px[0];
            assert!((0..4).all(|i| (o[i] - f[i]).abs() < 1e-5), "{mode:?} over nothing: {o:?}");
        }
    }

    #[test]
    fn polygons_cover_what_they_go_round() {
        let (w, h) = (200, 100);
        let square = Polygon { points: vec![[0.25, 0.25], [0.75, 0.25], [0.75, 0.75], [0.25, 0.75]], open: false, ..Default::default() };
        let area = |p: &Polygon, shutter: i64, anim: &[(&str, Curve)]| {
            let mut c = Comp::new();
            let id = c.add(Op::Polygon(p.clone()), [0.0; 2]);
            let n = c.node_mut(id).unwrap();
            n.shutter = shutter;
            n.anim = anim.iter().map(|(k, v)| (k.to_string(), v.clone())).collect();
            let img = n.polygon(crate::timeline::SEC, w, h);
            (img.px.iter().map(|p| p[3]).sum::<f32>() / (w * h) as f32, img)
        };
        assert!((area(&square, 0, &[]).0 - 0.25).abs() < 1e-4);
        assert!((area(&Polygon { invert: true, ..square.clone() }, 0, &[]).0 - 0.75).abs() < 1e-4);
        assert!((area(&Polygon { softness: 0.2, ..square.clone() }, 0, &[]).0 - 0.25).abs() < 0.01, "a soft edge keeps the size");
        assert!((area(&Polygon { xform: Xform { size: 0.5, ..Default::default() }, ..square.clone() }, 0, &[]).0 - 0.0625).abs() < 1e-3);
        let round = area(&Polygon { smooth: true, ..square.clone() }, 0, &[]).0;
        let soft = area(&Polygon { smooth: true, spline: true, ..square.clone() }, 0, &[]).0;
        assert!(soft > 0.0 && soft < area(&square, 0, &[]).0 && soft < round, "{soft} {round}");
        assert!(round > 0.26 && round < 0.4, "curves bulge past the straight sides: {round}");
        assert_eq!(area(&Polygon { open: true, ..square.clone() }, 0, &[]).0, 1.0, "nothing is hidden while it's drawn");
        // Moving, its edges smear and its size stays.
        let mut go = Curve::default();
        go.set(0, 0.2);
        go.set(2 * crate::timeline::SEC, 0.8);
        let (size, img) = area(&square, crate::timeline::SEC / 5, &[("Center X", go)]);
        assert!((size - 0.25).abs() < 1e-3 && img.px[50 * w + 50][3] > 0.2 && img.px[50 * w + 50][3] < 0.8, "{size} {:?}", img.px[50 * w + 50]);
    }

    #[test]
    fn every_node_survives_extreme_settings() {
        let mut bad = Vec::new();
        for (_, op) in Op::catalog() {
            // 3 and 4: far outside the slider, as typed numbers or overshooting Smooth keyframes can give.
            for setting in 0..5 {
                let mut op = op.clone();
                for p in op.params() {
                    *p.value = match setting {
                        0 => *p.range.start(),
                        1 => *p.range.end(),
                        2 => 0.0,
                        3 => p.range.end() * 10.0 + 5.0,
                        _ => -(p.range.end().abs() * 10.0 + 5.0),
                    };
                }
                for (w, h) in [(1, 1), (2, 1), (1, 3), (7, 5), (33, 17)] {
                    let mut comp = Comp::new();
                    let id = comp.add(op.clone(), [0.0, 0.0]);
                    let src = comp.nodes[0].id;
                    comp.insert_after(src, id);
                    comp.node_mut(id).unwrap().shutter = if setting % 2 == 0 { crate::timeline::SEC } else { 0 };
                    let label = format!("{} setting {setting} at {w}x{h}", op.label());
                    let out = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| comp.render(solid(w, h, [0.6, 0.3, 0.1, 1.0]), 12_345_678, None)));
                    match out {
                        Err(_) => bad.push(format!("{label}: panicked")),
                        Ok(img) if img.px.iter().flatten().any(|v| !v.is_finite()) => bad.push(format!("{label}: non-finite pixels")),
                        Ok(img) if img.px.len() != w * h => bad.push(format!("{label}: {} pixels", img.px.len())),
                        _ => {}
                    }
                }
            }
        }
        assert!(bad.is_empty(), "{}", bad.join("\n"));
    }

    #[test]
    fn new_nodes_do_what_they_say() {
        // One node between Media In and Out, over a 20x10 frame of `c`.
        let run = |op: Op, c: [f32; 4]| {
            let mut comp = Comp::new();
            let id = comp.add(op, [0.0, 0.0]);
            let src = comp.nodes[0].id;
            comp.insert_after(src, id);
            comp.render(solid(20, 10, c), 0, None)
        };
        let close = |a: [f32; 4], b: [f32; 4]| a.iter().zip(&b).all(|(x, y)| (x - y).abs() < 0.02);
        assert!(close(run(Op::Invert, [0.2, 0.5, 1.0, 1.0]).px[0], [0.8, 0.5, 0.0, 1.0]));
        let green = [0.1, 0.9, 0.1, 1.0];
        let key = Op::ChromaKey { key: [0.0, 1.0, 0.0], tolerance: 0.3, softness: 0.1, spill: 0.5 };
        assert_eq!(run(key.clone(), green).px[0][3], 0.0, "green is keyed out");
        assert_eq!(run(key, [0.9, 0.2, 0.2, 1.0]).px[0][3], 1.0, "red stays");
        let lk = Op::LumaKey { low: 0.3, high: 0.4, invert: false };
        assert_eq!(run(lk.clone(), [0.1, 0.1, 0.1, 1.0]).px[0][3], 0.0);
        assert_eq!(run(lk, [0.9, 0.9, 0.9, 1.0]).px[0][3], 1.0);
        let v = run(Op::Vignette { amount: 1.0, size: 0.2, softness: 0.3 }, [1.0; 4]);
        assert!(v.px[0][0] < 0.2 && v.px[5 * 20 + 10][0] > 0.95, "dark corner, bright middle");
        let g = run(Op::Gradient { start: [0.0, 0.0, 0.0, 1.0], end: [1.0, 1.0, 1.0, 1.0], radial: false, angle: 0.0 }, [0.0; 4]);
        assert!(g.px[0][0] < 0.1 && g.px[19][0] > 0.9, "black on the left to white on the right");
        let flat = run(Op::Sharpen { amount: 2.0, size: 3.0 }, [0.5, 0.5, 0.5, 1.0]);
        assert!(close(flat.px[25], [0.5, 0.5, 0.5, 1.0]), "nothing to sharpen in a flat frame");
        let glow = run(Op::Glow { size: 4.0, threshold: 0.5, gain: 1.0 }, [0.9, 0.9, 0.9, 1.0]);
        assert!(glow.px[25][0] > 0.9, "bright frames glow brighter");
        let grain = run(Op::Grain { amount: 0.2, size: 1.0 }, [0.5, 0.5, 0.5, 1.0]);
        assert!(grain.px.iter().any(|p| p[0] > 0.55) && grain.px.iter().any(|p| p[0] < 0.45), "noise both ways");

        let mut c = Comp::new();
        let d = c.add(Op::Dissolve { mix: 0.25 }, [0.0, 0.0]);
        let bg = c.add(Op::Background { color: [1.0, 0.0, 0.0, 1.0] }, [0.0, 0.0]);
        let src = c.nodes[0].id;
        c.insert_after(src, d);
        c.connect(bg, d, 0);
        c.connect(src, d, 1);
        assert!(close(c.render(solid(4, 4, [0.0, 0.0, 1.0, 1.0]), 0, None).px[0], [0.75, 0.0, 0.25, 1.0]));
    }

    #[test]
    fn inspector_node_crops_fades_and_is_free_when_untouched() {
        let mut c = Comp::new();
        let id = c.inspector();
        assert_eq!(c.inspector(), id, "one per clip");
        assert!(c.is_passthrough(None), "untouched: no processing");
        let Op::Inspector(f) = &mut c.node_mut(id).unwrap().op else { panic!() };
        f.crop[0] = 0.5;
        f.opacity = 0.5;
        assert!(!c.is_passthrough(None));
        let out = c.render(solid(4, 2, [1.0, 1.0, 1.0, 1.0]), 0, None);
        assert_eq!(out.px[0], [0.0; 4], "left half cropped away");
        assert!((out.px[3][0] - 0.5).abs() < 0.01, "right half at half opacity: {:?}", out.px[3]);
    }

    #[test]
    fn animated_values_render_and_edit_as_keys() {
        use crate::timeline::SEC;
        let mut c = Comp::new();
        let bg = c.add(Op::Background { color: [0.0, 0.0, 0.0, 1.0] }, [0.0, 0.0]);
        c.connect(bg, c.output().unwrap(), 0);
        let n = c.node_mut(bg).unwrap();
        n.split_group("Color"); // Red animates on its own
        n.toggle_key("Red", 0);
        let mut at_end = n.op_at(SEC).into_owned();
        at_end.set("Red", 1.0);
        n.edit_at(SEC, at_end); // the Red curve exists, so this adds a key
        n.anim.get_mut("Red").unwrap().keys[0].interp = crate::anim::Interp::Linear;
        let mut green = n.op_at(SEC).into_owned();
        green.set("Green", 0.25);
        n.edit_at(SEC, green); // Green isn't animated: a plain setting
        assert_eq!(n.anim["Red"].keys.len(), 2);
        let px = |t| c.render(solid(4, 4, [0.0; 4]), t, None).px[0];
        assert_eq!(px(SEC / 2), [0.5, 0.25, 0.0, 1.0]);
        assert_eq!(px(5 * SEC), [1.0, 0.25, 0.0, 1.0]);
        // Removing the last key leaves the value it had there.
        let n = c.node_mut(bg).unwrap();
        n.toggle_key("Red", 0);
        n.toggle_key("Red", SEC);
        assert!(n.anim.is_empty() && n.op.values()[0] == ("Red", 1.0));
    }

    #[test]
    fn multi_part_values_key_together_until_split() {
        let mut c = Comp::new();
        let tr = c.add(Op::Transform(Xform::default()), [0.0, 0.0]);
        let n = c.node_mut(tr).unwrap();
        n.toggle_key("Center X", 0);
        assert_eq!(n.anim.keys().collect::<Vec<_>>(), ["Center X", "Center Y"], "one key for the whole point");
        let mut moved = n.op_at(10).into_owned();
        moved.set("Center Y", 0.9); // only Y changes, but the point gets one key
        n.edit_at(10, moved);
        assert_eq!((n.anim["Center X"].keys.len(), n.anim["Center Y"].keys.len()), (2, 2));
        // Split: each part keys alone.
        n.split_group("Center");
        let mut moved = n.op_at(20).into_owned();
        moved.set("Center X", 0.1);
        n.edit_at(20, moved);
        assert_eq!((n.anim["Center X"].keys.len(), n.anim["Center Y"].keys.len()), (3, 2));
        // Joining again lines the keys back up.
        n.join_group("Center");
        assert_eq!(n.anim["Center Y"].keys.iter().map(|k| k.t).collect::<Vec<_>>(), [0, 10, 20]);
        assert!((n.anim["Center Y"].value(20).unwrap() - 0.9).abs() < 1e-6, "without changing the motion");
        n.toggle_key("Center Y", 20);
        assert_eq!((n.anim["Center X"].keys.len(), n.anim["Center Y"].keys.len()), (2, 2), "removed as one");
    }

    /// A Merge takes the background's place in what it fed, and nothing goes round in a loop.
    #[test]
    fn merging_over_a_node_keeps_the_wires_whole() {
        let mut c = Comp::new();
        let (media, out) = (c.nodes[0].id, c.output().unwrap());
        let blur = c.add(Op::Blur { size: [1.0; 2], lock: true }, [0.0; 2]);
        c.insert_after(media, blur);
        let text = c.add(Op::Text(Default::default()), [0.0; 2]);
        let m = c.merge_over(blur, text);
        assert_eq!((&c.node(m).unwrap().inputs[..], c.node(out).unwrap().inputs[0]), (&[Some(blur), Some(text), None][..], Some(m)));
        // The background feeds the foreground: that wire stays.
        let m2 = c.merge_over(media, blur);
        assert_eq!((&c.node(m2).unwrap().inputs[..], c.node(blur).unwrap().inputs[0]), (&[Some(media), Some(blur), None][..], Some(media)));
        for (i, a) in c.nodes.iter().enumerate() {
            assert!(!a.inputs.iter().flatten().any(|&i| c.depends(i, a.id)), "a loop through {}", a.name);
            assert!(c.nodes[..i].iter().all(|b| a.pos != b.pos || [&a.name, &b.name].iter().all(|n| *n != "Merge1" && *n != "Merge2")));
        }
    }

    /// Another file's picture in a composition: fitted into the frame, laid over just the wire it was put on, clear when missing.
    #[test]
    fn other_clips_run_along() {
        let mut c = Comp::new();
        let (media, out) = (c.nodes[0].id, c.output().unwrap());
        let file = c.add(Op::Clip { path: "b.mp4".into(), shift: 7 }, [0.0; 2]);
        c.merge_into(file, media, out, 0);
        assert_eq!(c.clips().map(|c| (c.0, c.2)).collect::<Vec<_>>(), [(file, 7)]);
        let (red, blue) = (solid(40, 20, [1.0, 0.0, 0.0, 1.0]), solid(10, 10, [0.0, 0.0, 1.0, 1.0]));
        let pic = |node, img: &Img| Pic { node, at: 0, pair: false, img: Source::Made(Rc::new(img.clone())), start: 0, next: None };
        let img = c.render_with((40, 20), vec![pic(None, &red), pic(Some(file), &blue)], 0, 0, None);
        assert_eq!((img.px[10 * 40 + 20], img.px[10 * 40 + 2]), ([0.0, 0.0, 1.0, 1.0], [1.0, 0.0, 0.0, 1.0]), "square, so there's clip left beside it");
        assert_eq!(c.render(red, 0, None).px[10 * 40 + 20], [1.0, 0.0, 0.0, 1.0]);
        assert!(c.is_opaque() && !c.is_passthrough(None));
        c.node_mut(file).unwrap().off = true;
        assert_eq!(c.clips().count(), 0);
    }

    /// A polygon's points move from key to key, and a point added or removed is so in all of them.
    #[test]
    fn polygon_shapes_move_between_keys() {
        let mut c = Comp::new();
        let square = |x: f32| vec![[x, 0.2], [x + 0.2, 0.2], [x + 0.2, 0.8], [x, 0.8]];
        let id = c.add(Op::Polygon(Polygon { points: square(0.1), open: false, ..Default::default() }), [0.0; 2]);
        let n = c.node_mut(id).unwrap();
        fn poly(n: &mut Node) -> &mut Polygon { if let Op::Polygon(p) = &mut n.op { p } else { unreachable!() } }
        let x = |n: &Node, t| if let Op::Polygon(p) = &*n.op_at(t) { p.points[0][0] } else { unreachable!() };
        poly(n).move_point(0, [0.0, 0.2], 50);
        assert_eq!((x(n, 0), x(n, 90), n.animated()), (0.0, 0.0, false), "still, as in older projects");
        poly(n).move_point(0, [0.1, 0.2], 0);
        n.toggle_key(SHAPE, 100);
        for i in 0..4 {
            poly(n).move_point(i, square(0.7)[i], 200);
        }
        assert!((x(n, 0) - 0.1).abs() < 1e-6 && (x(n, 150) - 0.4).abs() < 1e-6 && (x(n, 999) - 0.7).abs() < 1e-6);
        // Looking at it in the inspector changes nothing; a setting changed there leaves the shapes alone.
        let was = n.clone();
        n.edit_at(150, n.op_at(150).into_owned());
        assert_eq!(*n, was);
        poly(n).add_point(3, 0.5);
        assert!(poly(n).keys.values().all(|s| s.len() == 5) && (poly(n).keys[&200][4][1] - 0.5).abs() < 1e-6);
        poly(n).remove_point(0);
        assert!(poly(n).keys.values().all(|s| s.len() == 4) && poly(n).points.len() == 4);
        n.shift(-100, (0, false), (-100, false));
        assert_eq!(poly(n).keys.keys().copied().collect::<Vec<_>>(), [0, 100]);
        let saved: Node = serde_json::from_str(&serde_json::to_string(&*n).unwrap()).unwrap();
        assert_eq!(saved, *n);
        let last = poly(n).keys[&100].clone();
        n.toggle_key(SHAPE, 0);
        n.toggle_key(SHAPE, 100);
        assert_eq!((n.animated(), &poly(n).points), (false, &last), "the last one stays as it is");
    }

    /// Masks wired one into the next add up, cut each other away or keep what they share.
    #[test]
    fn masks_combine() {
        let mut c = Comp::new();
        let rect = |x: f32, open| Op::Polygon(Polygon { points: vec![[x, 0.0], [x + 0.5, 0.0], [x + 0.5, 1.0], [x, 1.0]], open, ..Default::default() });
        let media = c.nodes[0].id;
        let (a, b) = (c.add(rect(0.0, false), [0.0; 2]), c.add(rect(0.25, false), [0.0; 2]));
        let inv = c.add(Op::Invert, [0.0; 2]);
        c.insert_after(media, inv);
        assert_eq!((c.best_input(a, b), c.best_input(media, b), c.best_input(a, inv)), (Some(0), None, Some(1)));
        assert!(c.connect(a, b, 0) && c.connect(b, inv, 1) && !c.connect(b, a, 0));
        // Which quarters of the frame the inverting reaches.
        let quarters = |c: &Comp| { let img = c.render(solid(80, 8, [0.0, 0.0, 0.0, 1.0]), 0, None); [10, 30, 50, 70].map(|x| img.px[4 * 80 + x][0].round() as u8) };
        assert_eq!(quarters(&c), [1, 1, 1, 0]);
        c.node_mut(b).unwrap().combine = Combine::Subtract;
        assert_eq!(quarters(&c), [1, 0, 0, 0]);
        c.node_mut(b).unwrap().combine = Combine::Intersect;
        assert_eq!(quarters(&c), [0, 1, 0, 0]);
        // Off, or not yet closed, a mask leaves the one before it alone; with all of them off there's no mask.
        c.node_mut(b).unwrap().off = true;
        assert_eq!(quarters(&c), [1, 1, 0, 0]);
        c.node_mut(a).unwrap().off = true;
        assert_eq!(quarters(&c), [1, 1, 1, 1]);
        (c.node_mut(a).unwrap().off, c.node_mut(b).unwrap().off) = (false, false);
        c.node_mut(b).unwrap().op = rect(0.25, true);
        assert_eq!(quarters(&c), [1, 1, 0, 0]);
    }

    #[test]
    fn copied_nodes_keep_their_wires() {
        let mut c = Comp::new();
        let media = c.nodes[0].id;
        let blur = c.add_effect(Op::Blur { size: [9.0; 2], lock: true });
        let text = c.add(Op::Text(Default::default()), [0.0; 2]);
        let m = c.merge_over(blur, text);
        c.node_mut(blur).unwrap().toggle_key("Size", 5);
        let board = c.copy(&[media, blur, text, m]);
        assert_eq!(board.len(), 3, "Media In stays");
        for target in [&mut c.clone(), &mut Comp::new()] {
            let had = target.nodes.len();
            let ids = target.paste(&board, [24.0, 24.0]);
            let more = target.paste(&board, [24.0, 24.0]);
            assert_eq!(target.nodes.len(), had + 6);
            let n = |id: u32| target.node(id).unwrap();
            assert_eq!((&n(ids[0]).inputs[..], &n(ids[2]).inputs[..]), (&[None, None][..], &[Some(ids[0]), Some(ids[1]), None][..]));
            assert!(n(ids[0]).anim.contains_key("Size") && n(ids[0]).pos != n(more[0]).pos);
            let names: BTreeSet<_> = target.nodes.iter().map(|n| (&n.name, n.id)).collect();
            assert_eq!(names.iter().map(|n| n.0).collect::<BTreeSet<_>>().len(), target.nodes.len(), "{names:?}");
        }
    }

    /// Switched off, a filter passes its input on; a generator or mask is as good as unplugged.
    #[test]
    fn nodes_switched_off_drop_out() {
        let mut c = Comp::new();
        let (media, out) = (c.nodes[0].id, c.output().unwrap());
        let (white, half) = (solid(8, 4, [1.0; 4]), solid(8, 4, [0.5, 0.5, 0.5, 1.0]));
        let bg = c.add(Op::Background { color: [1.0; 4] }, [0.0; 2]);
        let m = c.add(Op::Merge { mode: Blend::Normal, blend: 1.0, xform: Xform::default() }, [0.0; 2]);
        let mask = c.add(Op::Ellipse(Shape { center: [-3.0; 2], ..Default::default() }), [0.0; 2]);
        for (a, b, k) in [(media, m, 0), (bg, m, 1), (mask, m, 2), (m, out, 0)] {
            assert!(c.connect(a, b, k));
        }
        assert_eq!(c.render(half.clone(), 0, None), half, "masked away");
        c.node_mut(mask).unwrap().off = true;
        assert_eq!(c.render(half.clone(), 0, None), white, "no mask");
        c.node_mut(bg).unwrap().off = true;
        assert_eq!(c.render(half.clone(), 0, None), half, "no foreground");
        assert_eq!(c.render(half.clone(), 0, Some(bg)), Img::new(8, 4));
    }

    #[test]
    fn graph_wiring_refuses_loops_and_cleans_up() {
        let mut c = Comp::new();
        assert!(c.is_passthrough(None));
        let (input, out) = (c.nodes[0].id, c.output().unwrap());
        let blur = c.add(Op::Blur { size: [4.0, 4.0], lock: true }, [0.0, 0.0]);
        let tr = c.add(Op::Transform(Xform::default()), [0.0, 0.0]);
        assert!(c.connect(input, blur, 0) && c.connect(blur, tr, 0) && c.connect(tr, out, 0));
        assert!(!c.connect(tr, blur, 0), "a loop");
        assert!(!c.is_passthrough(None));
        assert_eq!(c.node(blur).unwrap().name, "Blur1");
        c.remove(blur);
        assert_eq!(c.node(tr).unwrap().inputs, vec![Some(input)], "the chain closes up");
        c.remove(tr);
        assert!(c.is_passthrough(None), "back to the plain clip, not black");
        // Inserting after Media In puts the node between it and whatever used it.
        let mut c = Comp::new();
        let cc = c.add(Op::Blur { size: [1.0, 1.0], lock: true }, [0.0, 0.0]);
        c.insert_after(c.nodes[0].id, cc);
        let out = c.output().unwrap();
        assert_eq!((c.node(out).unwrap().inputs[0], c.node(cc).unwrap().inputs[0]), (Some(cc), Some(c.nodes[0].id)));
    }

    #[test]
    fn nodes_render_what_they_should() {
        let mut c = Comp::new();
        let out = c.output().unwrap();
        let media = solid(64, 36, [0.2, 0.4, 0.6, 1.0]);
        // Half-transparent red merged over the clip.
        let bg = c.add(Op::Background { color: [1.0, 0.0, 0.0, 0.5] }, [0.0, 0.0]);
        let m = c.add(Op::Merge { mode: Blend::Normal, blend: 1.0, xform: Xform::default() }, [0.0, 0.0]);
        c.connect(c.nodes[0].id, m, 0);
        c.connect(bg, m, 1);
        c.connect(m, out, 0);
        let p = c.render(media.clone(), 0, None).px[100];
        assert!((p[0] - 0.6).abs() < 1e-5 && (p[1] - 0.2).abs() < 1e-5 && (p[3] - 1.0).abs() < 1e-5, "{p:?}");
        // Viewing a node shows that node.
        assert_eq!(c.render(media.clone(), 0, Some(bg)).px[0], [0.5, 0.0, 0.0, 0.5]);

        // Transform: moving the centre a quarter to the right moves a dot by 16 px.
        let mut dot = Img::new(64, 36);
        dot.px[18 * 64 + 20] = [1.0; 4];
        let x = Xform { center: [0.75, 0.5], ..Xform::default() };
        let moved = motion::warp(&dot, &x.matrix(64, 36), Edge::Clear);
        assert_eq!(moved.px[18 * 64 + 36], [1.0; 4]);
        // Blur spreads the dot but keeps its energy.
        let b = blur(&dot, 2, 2);
        let total: f32 = b.px.iter().map(|p| p[3]).sum();
        assert!((total - 1.0).abs() < 1e-3 && b.px[18 * 64 + 20][3] < 0.5);
        // Ellipse mask: inside opaque, outside clear; inverted is the reverse.
        let e = Shape { size: [0.5, 0.5], ..Shape::default() };
        let img = e.render(64, 36, true);
        assert_eq!((img.px[18 * 64 + 32][3], img.px[0][3]), (1.0, 0.0));
        assert_eq!(Shape { invert: true, ..e.clone() }.render(64, 36, true).px[0][3], 1.0);
        // Without any size it covers nothing.
        for size in [[0.0, 0.0], [0.0, 0.5]] {
            assert!(Shape { size, ..e.clone() }.render(64, 36, true).px.iter().all(|p| p[3] < 0.01), "{size:?}");
        }
    }

    #[test]
    fn trackers_stabilise_and_pin() {
        let mut dot = Img::new(40, 40);
        dot.px[20 * 40 + 24] = [1.0; 4];
        // The point moved 4 px right by t=10: stabilising moves the picture back.
        let mut p = PointTrack { operation: PointOp::Stabilize, reference: Some(0), ..PointTrack::default() };
        p.path.insert(0, [20.5 / 40.0, 20.5 / 40.0]);
        p.path.insert(10, [24.5 / 40.0, 20.5 / 40.0]);
        let mut c = Comp::new();
        let (input, out) = (c.nodes[0].id, c.output().unwrap());
        let t = c.add(Op::Tracker(p), [0.0, 0.0]);
        c.connect(input, t, 0);
        c.connect(t, out, 0);
        let r = c.render(dot.clone(), 10, None);
        assert!(r.px[20 * 40 + 20][3] > 0.99, "{:?}", r.px[20 * 40 + 20]);
        assert_eq!(at(&c.node(t).unwrap().op.clone().tracker().unwrap().path, 5), Some([20.5 / 40.0, 20.5 / 40.0]));

        // Corner pin puts a solid foreground exactly inside the tracked quad.
        let planar = Planar { operation: PlanarOp::CornerPin, polygon: [[0.25, 0.25], [0.75, 0.25], [0.75, 0.75], [0.25, 0.75]], ..Planar::default() };
        let mut c = Comp::new();
        let (input, out) = (c.nodes[0].id, c.output().unwrap());
        let pt = c.add(Op::PlanarTracker(planar), [0.0, 0.0]);
        let fg = c.add(Op::Background { color: [0.0, 1.0, 0.0, 1.0] }, [0.0, 0.0]);
        c.connect(input, pt, 0);
        c.connect(fg, pt, 1);
        c.connect(pt, out, 0);
        let r = c.render(Img::new(40, 40), 0, None);
        assert_eq!(r.px[20 * 40 + 20], [0.0, 1.0, 0.0, 1.0]);
        assert_eq!(r.px[2 * 40 + 2], [0.0; 4]);
    }

    #[test]
    fn nv12_of_white_and_black() {
        // Another shape is letterboxed: a wide white picture in a square frame has black rows above and below.
        let boxed = solid(4, 2, [1.0; 4]).to_nv12(4, 4);
        assert_eq!((boxed[0], boxed[4], boxed[8], boxed[12]), (16, 235, 235, 16));
        let white = solid(4, 4, [1.0; 4]).to_nv12(4, 4);
        assert_eq!((white[0], white[16]), (235, 128));
        let black = solid(4, 4, [0.0, 0.0, 0.0, 1.0]).to_nv12(4, 4);
        assert_eq!(black[0], 16);
    }

    impl Op {
        fn tracker(self) -> Option<PointTrack> {
            if let Op::Tracker(p) = self { Some(p) } else { None }
        }
    }

    /// Size and aspect, or X and Y: the picture and its keys stay the same whichever is used, and old files load.
    #[test]
    fn sizes_change_over_without_changing_the_picture() {
        let old: Xform = serde_json::from_str(r#"{"center":[0.5,0.5],"size":2.0,"angle":0.0,"flip_h":false,"flip_v":false}"#).unwrap();
        assert_eq!((old.scale(), old.is_still()), ([2.0; 2], false));
        assert!(Xform { sizes: Some([1.0; 2]), ..Default::default() }.is_still());
        let key = |t, v| Key { t, v, interp: Interp::Linear, bend: [None; 2] };
        let mut c = Comp::new();
        let id = c.add(Op::Transform(Xform { size: 0.5, aspect: 2.0, angle: 30.0, ..Default::default() }), [0.0; 2]);
        let n = c.node_mut(id).unwrap();
        n.anim.insert("Size".into(), Curve { keys: vec![key(0, 0.5), key(100, 1.5)] });
        let was = n.clone();
        let place = |n: &Node, t| if let Op::Transform(x) = &*n.op_at(t) { x.scale() } else { panic!() };
        n.use_sizes(true);
        assert_eq!(n.anim.keys().collect::<Vec<_>>(), ["Size X", "Size Y"]);
        for t in [0, 30, 100] {
            assert_eq!(place(n, t), place(&was, t));
        }
        n.use_sizes(false);
        assert_eq!(n.anim, was.anim);
        assert_eq!(place(n, 30), place(&was, 30));
        // Both animated: the same at every key.
        n.anim.insert("Aspect".into(), Curve { keys: vec![key(50, 1.0), key(100, 3.0)] });
        let was = n.clone();
        n.use_sizes(true);
        for t in [0, 50, 100] {
            assert!(place(n, t).iter().zip(place(&was, t)).all(|(a, b)| (a - b).abs() < 1e-5), "{t}");
        }
        // Filling a frame: no bars, the middle kept, whole pixels where nothing is scaled.
        let img = Img { w: 8, h: 4, px: (0..32).map(|i| [(i % 8) as f32 / 8.0, 0.0, 0.0, 1.0]).collect() };
        assert_eq!(img.clone().fill(4, 4).px[..4].iter().map(|p| p[0] * 8.0).collect::<Vec<_>>(), [2.0, 3.0, 4.0, 5.0]);
        assert!(img.fill(9, 16).px.iter().all(|p| p[3] == 1.0));
    }

    /// On a timeline of another shape a clip is scaled as a whole. Where its own frame is, nothing is different from before.
    #[test]
    fn scaling_goes_past_the_clips_own_frame() {
        let (w, h, out) = (90, 160, (320, 180));
        let wave = |v: usize, n: f32| 0.5 + 0.4 * (v as f32 / n).sin();
        let img = Img { w, h, px: (0..w * h).map(|i| [wave(i % w, 20.0), wave(i / w, 30.0), 0.3, 1.0]).collect() };
        let pics = |t| vec![Pic { node: None, at: t, pair: false, img: Source::Made(Rc::new(img.clone())), start: t, next: None }];
        let spot = Spot::fit((w, h), out);
        assert_eq!(spot, Spot { x: 109, y: 0, w: 101, h: 180 });
        let window = Grade { gain: [0.0, 0.0, 0.0, -0.6], window: Some(crate::grade::Window::new(true)), ..Grade::default() };
        for (size, center, angle, shutter) in [(2.0, [0.5, 0.5], 0.0, 0), (1.3, [0.7, 0.4], 20.0, 0), (0.6, [0.3, 0.5], 0.0, 0), (1.5, [0.5, 0.5], 0.0, 400_000)] {
            let mut c = Comp::new();
            assert!(!c.is_placed());
            let id = c.inspector();
            assert!(!c.is_placed(), "untouched");
            let n = c.node_mut(id).unwrap();
            let Op::Inspector(f) = &mut n.op else { panic!() };
            f.xform = Xform { size, center, angle, ..Xform::default() };
            n.shutter = shutter;
            if shutter > 0 {
                let keys = [(0, 0.5), (SEC, 1.5)].map(|(t, v)| Key { t, v, interp: Interp::Linear, bend: [None; 2] }).into();
                n.anim.insert("Center X".into(), Curve { keys });
            }
            let c = c.with_fade([0, 0, 0, 0]);
            let t = if shutter > 0 { SEC / 5 } else { 0 };
            let new = c.render_placed((w, h), pics(t), t, t, out).unwrap();
            let old = c.render(img.clone(), t, None);
            let covered = |i: &Img| i.px.iter().filter(|p| p[3] > 0.5).count();
            let same = |a: &Img, b: &Img, what: &str| {
                // A few pixels in from the edges: those are where the old one ended.
                for y in 4..out.1 - 4 {
                    for x in spot.x + 4..spot.x + spot.w - 4 {
                        let (a, b) = (a.px[y * out.0 + x], b.px[y * out.0 + x]);
                        if (a[3] - b[3]).abs() < 0.01 && b[3] > 0.99 {
                            assert!((0..3).all(|i| (a[i] - b[i]).abs() < 0.03), "{what} {size} at {x},{y}: {a:?} {b:?}");
                        }
                    }
                }
            };
            let boxed = old.clone().fit(out.0, out.1);
            same(&new, &boxed, "picture");
            if size > 1.0 {
                assert!(covered(&new) as f32 > covered(&boxed) as f32 * 1.1, "{size}: {} {}", covered(&new), covered(&boxed));
            }
            // After the Inspector: a Time Stretcher showing this moment all the time, one that's off, and a colour node.
            let mut slow = c.clone();
            let count = Count { from: 0, last: SEC, fps: (30, 1) };
            let frame = t as f32 * 30.0 / SEC as f32;
            for (op, off) in [(Op::Stretch { frame, fill: Fill::Nearest, count: Some(count) }, false), (Op::Blur { size: [9.0; 2], lock: true }, true), (Op::Invert, false), (Op::Invert, false)] {
                let n = slow.add(op, [0.0; 2]);
                slow.node_mut(n).unwrap().off = off;
                slow.insert_after(id, n);
            }
            let slowed = slow.render_placed((w, h), pics(t), SEC, SEC, out).expect("still scaled as a whole");
            assert!(slowed.px.iter().zip(&new.px).all(|(a, b)| a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-3)), "{size}");
            same(&new.graded(&window, spot, t), &old.graded(&window, Spot::all(w, h), t).fit(out.0, out.1), "window");
        }
    }

    /// A step whose mask is made from the step before it can't go in front of that one.
    #[test]
    fn swapped_steps_never_form_a_loop() {
        let mut c = Comp::default();
        let (input, out) = (c.nodes[0].id, c.output().unwrap());
        let [a, b, key] = ["Blur", "Glow", "Luma Key"].map(|n| {
            let op = Op::catalog().into_iter().map(|g| g.1).find(|o| o.label() == n).unwrap();
            c.add(op, [0.0; 2])
        });
        let mut wire = |to: u32, slot: usize, from: u32| c.node_mut(to).unwrap().inputs[slot] = Some(from);
        (wire(a, 0, input), wire(b, 0, a), wire(key, 0, a), wire(out, 0, b));
        let mut free = c.clone();
        free.swap_steps(a, b);
        assert_eq!(free.chain()[1..3], [b, a]);
        c.node_mut(b).unwrap().inputs.resize(2, None);
        c.node_mut(b).unwrap().inputs[1] = Some(key);
        let was = c.clone();
        c.swap_steps(a, b);
        assert!(c == was);
    }
}
