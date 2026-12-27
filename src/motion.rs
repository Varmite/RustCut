//! Moving a picture by a matrix, and motion blur. Everything that moves something (Transform, Merge, the Inspector,
//! trackers, titles, Camera Shake ...) says where it puts the picture at any moment; `expose` holds a shutter open
//! over that movement, as a camera does: the light of every position in that time adds up.

use crate::comp::{Img, par_rows};
use crate::track::{self, IDENTITY, Mat3, apply, invert, mul, translate};

/// What lies outside the moved picture.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Edge {
    Clear,
    /// The edge pixels, repeated.
    Repeat,
}

/// Most positions added up for one frame. Past 380 pixels of movement they are more than a pixel and a half apart.
const MOST: usize = 256;

/// Where a picture without any size comes from: outside.
const NOWHERE: Mat3 = [0., 0., -1e6, 0., 0., -1e6, 0., 0., 1.];

/// Bilinear sample.
#[inline(always)]
fn tap(src: &Img, x: f32, y: f32, edge: Edge) -> [f32; 4] {
    let (x, y) = match edge {
        Edge::Clear => (x, y),
        Edge::Repeat => (x.clamp(0.0, (src.w as f32 - 1.001).max(0.0)), y.clamp(0.0, (src.h as f32 - 1.001).max(0.0))),
    };
    if !(x > -1.0 && y > -1.0 && x < src.w as f32 && y < src.h as f32) {
        return [0.0; 4];
    }
    // Shifted by one so that truncating rounds down for -1..0 as well.
    let (x0, y0) = ((x + 1.0) as usize, (y + 1.0) as usize);
    let (fx, fy) = (x + 1.0 - x0 as f32, y + 1.0 - y0 as f32);
    if x0 >= 1 && y0 >= 1 && x0 < src.w && y0 < src.h {
        return mix(src, (y0 - 1) * src.w + x0 - 1, fx, fy);
    }
    let get = |x: usize, y: usize| if x < 1 || y < 1 || x > src.w || y > src.h { [0.0; 4] } else { src.px[(y - 1) * src.w + x - 1] };
    let (a, b, c, d) = (get(x0, y0), get(x0 + 1, y0), get(x0, y0 + 1), get(x0 + 1, y0 + 1));
    let (ka, kb, kc, kd) = ((1.0 - fx) * (1.0 - fy), fx * (1.0 - fy), (1.0 - fx) * fy, fx * fy);
    std::array::from_fn(|i| a[i] * ka + b[i] * kb + c[i] * kc + d[i] * kd)
}

/// Row `y` of the picture moved by a matrix, whose inverse in pixels is `m`.
#[inline(always)]
fn sweep(src: &Img, m: &Mat3, y: usize, width: usize, edge: Edge, mut put: impl FnMut(usize, [f32; 4])) {
    let y = y as f64;
    let start = [m[1] * y + m[2], m[4] * y + m[5], m[7] * y + m[8]];
    if m[6].abs() < 1e-12 && m[7].abs() < 1e-12 {
        // No perspective: a straight line of evenly spaced samples.
        let (x0, y0, dx, dy) = (start[0] / m[8], start[1] / m[8], m[0] / m[8], m[3] / m[8]);
        // The stretch of it well inside the picture needs no checks for the edges.
        let (mut lo, mut hi) = (0.0f64, width as f64);
        for (p, d, end) in [(x0, dx, src.w as f64 - 1.01), (y0, dy, src.h as f64 - 1.01)] {
            let (a, b) = ((0.01 - p) / d, (end - p) / d);
            if d.abs() < 1e-9 {
                if !(0.01..end).contains(&p) {
                    hi = 0.0;
                }
            } else {
                (lo, hi) = (lo.max(a.min(b)), hi.min(a.max(b)));
            }
        }
        let (lo, hi) = (lo.ceil() as usize, hi.floor().max(0.0) as usize);
        let (lo, hi) = if lo < hi { (lo.min(width), hi.min(width)) } else { (0, 0) };
        let (x0, y0, dx, dy) = (x0 as f32, y0 as f32, dx as f32, dy as f32);
        let at = |x: usize| (x0 + dx * x as f32, y0 + dy * x as f32);
        for x in (0..lo).chain(hi..width) {
            let (u, v) = at(x);
            put(x, tap(src, u, v, edge));
        }
        for x in lo..hi {
            let (u, v) = at(x);
            // Through i32: a single instruction each way, unlike usize.
            let (ui, vi) = (u as i32, v as i32);
            put(x, mix(src, vi as usize * src.w + ui as usize, u - ui as f32, v - vi as f32));
        }
    } else {
        for x in 0..width {
            let q: [f64; 3] = std::array::from_fn(|i| start[i] + m[i * 3] * x as f64);
            // Behind the eye there's nothing to see.
            put(x, if q[2] > 1e-6 { tap(src, (q[0] / q[2]) as f32, (q[1] / q[2]) as f32, edge) } else { [0.0; 4] });
        }
    }
}

/// The four pixels from index `i` right and down, mixed.
#[inline(always)]
fn mix(src: &Img, i: usize, fx: f32, fy: f32) -> [f32; 4] {
    let (Some([a, b]), Some([c, d])) = (src.px.get(i..i + 2), src.px.get(i + src.w..i + src.w + 2)) else { return [0.0; 4] };
    let (ka, kb, kc, kd) = ((1.0 - fx) * (1.0 - fy), fx * (1.0 - fy), (1.0 - fx) * fy, fx * fy);
    let mut o = [0.0; 4];
    for i in 0..4 {
        o[i] = a[i] * ka + b[i] * kb + c[i] * kc + d[i] * kd;
    }
    o
}

/// `src` moved by `m` (in normalised coordinates).
pub fn warp(src: &Img, m: &Mat3, edge: Edge) -> Img {
    if *m == IDENTITY {
        return src.clone();
    }
    onto(src, &track::norm_to_px(m, src.w, src.h), (src.w, src.h), edge)
}

/// `src` put into a `w`×`h` picture by `px`, from its pixels to that one's.
pub fn onto(src: &Img, px: &Mat3, (w, h): (usize, usize), edge: Edge) -> Img {
    let mut out = Img::new(w, h);
    if let Some(inv) = invert(px) {
        par_rows(&mut out.px, w, |y, row| sweep(src, &inv, y, w, edge, |x, c| row[x] = c));
    }
    out
}

/// How far (pixels) anything in a `w`×`h` picture travels during the exposure. `at`: from its pixels to the result's.
fn travel(at: &impl Fn(f64) -> Mat3, w: usize, h: usize) -> f64 {
    let spots = |k: f64| {
        let m = at(k);
        [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0], [0.5, 0.5]].map(|p| apply(&m, [p[0] * w as f64 - 0.5, p[1] * h as f64 - 0.5]))
    };
    let mut far = [0.0f64; 5];
    let mut last = spots(0.0);
    for i in 1..=8 {
        let now = spots(i as f64 / 8.0);
        (0..5).for_each(|j| far[j] += (now[j][0] - last[j][0]).hypot(now[j][1] - last[j][1]));
        last = now;
    }
    far.into_iter().fold(0.0, f64::max)
}

/// Positions needed to cover `far` pixels without gaps.
pub fn steps(far: f64) -> usize {
    ((far / 1.5).ceil() as usize).clamp(3, MOST)
}

/// `src` as a camera sees it while it moves: `at(0..1)` is where it is during the exposure.
pub fn expose(src: Img, at: impl Fn(f64) -> Mat3, edge: Edge) -> Img {
    let (w, h) = (src.w, src.h);
    expose_onto(src, |k| track::norm_to_px(&at(k), w, h), (w, h), edge)
}

/// The same into a `w`×`h` picture; `px` goes from the pixels of `src` to that one's.
pub fn expose_onto(mut src: Img, px: impl Fn(f64) -> Mat3, (w, h): (usize, usize), edge: Edge) -> Img {
    let far = travel(&px, src.w, src.h);
    if far < 0.5 {
        let m = px(0.5);
        return if m == IDENTITY && (src.w, src.h) == (w, h) { src } else { onto(&src, &m, (w, h), edge) };
    }
    let sw = src.w;
    par_rows(&mut src.px, sw, |_, row| row.iter_mut().for_each(|p| *p = light(*p)));
    let back = |k: f64| invert(&px(k)).unwrap_or(NOWHERE);
    let n = steps(far);
    let spread = |parts: usize| (0..parts).map(move |i| (i as f64 + 0.5) / parts as f64);
    if n <= 12 {
        return add_up(&src, &spread(n).map(back).collect::<Vec<_>>(), (w, h), edge, pixel);
    }
    // A long movement goes in two rounds: the picture is put down at a few places along the way, then all of that is
    // smeared over the distance between two of them. That takes about 2√n samples instead of n, for the same picture as
    // long as the speed doesn't change much within one exposure.
    let parts = (n as f64).sqrt().ceil() as usize;
    // Room for what the second round brings in from past the edges.
    let pad = ((far / parts as f64).ceil() as usize + 1).min(w.max(h) / 4);
    let (out, inn) = (translate(-(pad as f64), -(pad as f64)), translate(pad as f64, pad as f64));
    let places: Vec<Mat3> = spread(parts).map(|k| mul(&back(k), &out)).collect();
    let src = add_up(&src, &places, (w + 2 * pad, h + 2 * pad), edge, |q| q);
    let smear: Vec<Mat3> = spread(n.div_ceil(parts)).map(|k| mul(&inn, &mul(&px(0.5), &back(0.5 + (k - 0.5) / parts as f64)))).collect();
    add_up(&src, &smear, (w, h), Edge::Clear, pixel)
}

/// A pixel as light. Light adds up in proportion to its strength, not to the pixel's number, so highlights stay bright
/// as they smear.
/// shortcut: squares stand in for the exact curve (2.4 on most footage); use its real one if anyone sees it.
#[inline(always)]
pub fn light(p: [f32; 4]) -> [f32; 4] {
    if p[3] <= 0.0 {
        return [0.0; 4];
    }
    let l = |v: f32| v.max(0.0).powi(2) / p[3];
    [l(p[0]), l(p[1]), l(p[2]), p[3]]
}

/// And back.
#[inline(always)]
pub fn pixel(q: [f32; 4]) -> [f32; 4] {
    [(q[0] * q[3]).sqrt(), (q[1] * q[3]).sqrt(), (q[2] * q[3]).sqrt(), q[3]]
}

/// The mean of `src` seen through each of `moves` (result pixel → source pixel), finished off by `f`.
fn add_up(src: &Img, moves: &[Mat3], (w, h): (usize, usize), edge: Edge, f: impl Fn([f32; 4]) -> [f32; 4] + Sync) -> Img {
    let mut out = Img::new(w, h);
    let k = 1.0 / moves.len().max(1) as f32;
    par_rows(&mut out.px, w, |y, row| {
        for m in moves {
            sweep(src, m, y, w, edge, |x, c| {
                for i in 0..4 {
                    row[x][i] += c[i];
                }
            });
        }
        row.iter_mut().for_each(|p| *p = f(p.map(|v| v * k)));
    });
    out
}

/// A picture that's only moved, scaled, turned, cropped and faded: from its bytes to the result's in one go.
#[derive(Clone, Debug, PartialEq)]
pub struct Lay {
    /// From its pixels to the result's. No perspective.
    pub px: Mat3,
    /// What's left of it: left, right, top and bottom, in its pixels.
    pub crop: [usize; 4],
    pub fade: f32,
    /// It's moved: its edges are soft, as `warp` makes them. Otherwise it only fits the frame and ends sharply.
    pub moved: bool,
}

impl Lay {
    /// As it is.
    pub fn still((w, h): (usize, usize)) -> Self {
        Self { px: IDENTITY, crop: [0, w, 0, h], fade: 1.0, moved: false }
    }

    /// Lay `src`, `sw` pixels wide, over `out`, `w` wide. Both are RGBA bytes, multiplied by their alpha.
    pub fn over(&self, src: &[u8], sw: usize, out: &mut [u8], w: usize) {
        let [x0, x1, y0, y1] = self.crop;
        let Some(m) = invert(&self.px).filter(|_| x1 > x0 && y1 > y0 && self.fade > 0.0) else { return };
        let m = m.map(|v| (v / m[8]) as f32);
        if self.fade == 1.0 && m == IDENTITY.map(|v| v as f32) && self.crop[..3] == [0, w, 0] && sw == w && src.len() >= out.len() && y1 * w * 4 >= out.len() {
            return crate::comp::par_chunks(out, w * 4, |y, row| put(row, &src[y * w * 4..]));
        }
        // Shrinking averages several samples per pixel, so fine detail doesn't shimmer.
        let count = |a: f32, b: f32| ((a.hypot(b) - 0.001).ceil() as usize).clamp(1, 8);
        let (nx, ny) = (count(m[0], m[3]), count(m[1], m[4]));
        let subs: Vec<(f32, f32)> = (0..nx * ny).map(|i| ((i % nx) as f32, (i / nx) as f32)).map(|(x, y)| ((x + 0.5) / nx as f32 - 0.5, (y + 0.5) / ny as f32 - 0.5)).map(|(x, y)| (m[0] * x + m[1] * y, m[3] * x + m[4] * y)).collect();
        if m[1] == 0.0 && m[3] == 0.0 {
            return self.straight(src, sw, out, w, &m, nx, ny);
        }
        let share = self.fade / subs.len() as f32;
        let (l, r, t, b) = (x0 as f32, x1 as f32, y0 as f32, y1 as f32);
        let soft = self.moved;
        // How far past its outermost pixels something of it can still show.
        let reach = |a: f32, b: f32| 1.0 + (a.abs() + b.abs()) / 2.0;
        let (rx, ry) = (reach(m[0], m[1]), reach(m[3], m[4]));
        crate::comp::par_chunks(out, w * 4, |y, row| {
            let (u0, v0) = (m[1] * y as f32 + m[2], m[4] * y as f32 + m[5]);
            let (mut lo, mut hi) = (0.0f32, w as f32);
            for (p, d, from, to) in [(u0, m[0], l - rx, r - 1.0 + rx), (v0, m[3], t - ry, b - 1.0 + ry)] {
                if d.abs() < 1e-9 {
                    if !(from..=to).contains(&p) {
                        return;
                    }
                } else {
                    let (a, b) = ((from - p) / d, (to - p) / d);
                    (lo, hi) = (lo.max(a.min(b)), hi.min(a.max(b) + 1.0));
                }
            }
            if lo >= hi {
                return;
            }
            for x in lo as usize..(hi.ceil() as usize).min(w) {
                let (u, v) = (u0 + m[0] * x as f32, v0 + m[3] * x as f32);
                let mut sum = [0.0f32; 4];
                for (du, dv) in &subs {
                    let (u, v) = (u + du, v + dv);
                    let k = if u >= l && u <= r - 1.0 && v >= t && v <= b - 1.0 {
                        1.0
                    } else if soft {
                        ((u - l + 1.0).min(r - u).clamp(0.0, 1.0)) * ((v - t + 1.0).min(b - v).clamp(0.0, 1.0))
                    } else {
                        (u >= l - 0.5 && u < r - 0.5 && v >= t - 0.5 && v < b - 0.5) as i32 as f32
                    };
                    if k <= 0.0 {
                        continue;
                    }
                    let (u, v) = (u.min(r - 1.0).max(l), v.min(b - 1.0).max(t));
                    let (ui, vi) = (u as i32 as usize, v as i32 as usize);
                    let (fx, fy) = (u - ui as f32, v - vi as f32);
                    let (i, right, down) = ((vi * sw + ui) * 4, if ui + 1 < x1 { 4 } else { 0 }, if vi + 1 < y1 { sw * 4 } else { 0 });
                    let get = |i: usize| -> [f32; 4] { src.get(i..i + 4).map_or([0.0; 4], |p| [p[0] as f32, p[1] as f32, p[2] as f32, p[3] as f32]) };
                    let (a, b, c, d) = (get(i), get(i + right), get(i + down), get(i + right + down));
                    let (kb, kc, kd) = (fx * (1.0 - fy) * k, (1.0 - fx) * fy * k, fx * fy * k);
                    let ka = k - kb - kc - kd;
                    (0..4).for_each(|n| sum[n] += a[n] * ka + b[n] * kb + c[n] * kc + d[n] * kd);
                }
                let o = &mut row[x * 4..x * 4 + 4];
                let left = 1.0 - sum[3] * share / 255.0;
                (0..4).for_each(|n| o[n] = (sum[n] * share + if left > 0.001 { o[n] as f32 * left } else { 0.0 } + 0.5) as i32 as u8);
            }
        });
    }
}

thread_local! {
    static LINE: std::cell::Cell<Vec<[f32; 4]>> = const { std::cell::Cell::new(Vec::new()) };
}

impl Lay {
    /// `over` for a picture that isn't turned: first down the columns, a whole line at once, then along the line.
    #[allow(clippy::too_many_arguments)]
    fn straight(&self, src: &[u8], sw: usize, out: &mut [u8], w: usize, m: &[f32; 9], nx: usize, ny: usize) {
        let [x0, x1, y0, y1] = self.crop;
        // Where a sample falls: its first pixel, how far to the next, and how much of it is inside.
        let tap = |p: f32, (a, b): (usize, usize)| {
            let (lo, hi) = (a as f32, b as f32);
            let k = if self.moved { (p - lo + 1.0).min(hi - p).clamp(0.0, 1.0) } else { (p >= lo - 0.5 && p < hi - 0.5) as i32 as f32 };
            let p = p.min(hi - 1.0).max(lo);
            (p as usize, p - p.floor(), k)
        };
        let part = |i: usize, n: usize| (i as f32 + 0.5) / n as f32 - 0.5;
        let taps: Vec<(usize, f32, f32)> = (0..w * nx).map(|i| tap(m[0] * ((i / nx) as f32 + part(i % nx, nx)) + m[2], (x0, x1))).map(|(i, f, k)| (i - x0, f, k)).collect();
        // Outside these there's nothing of it.
        let seen = |i: &(usize, f32, f32)| i.2 > 0.0;
        let (Some(first), Some(last)) = (taps.iter().position(seen), taps.iter().rposition(seen)) else { return };
        let share = self.fade / (nx * ny) as f32;
        let wide = x1 - x0;
        crate::comp::par_chunks(out, w * 4, |y, row| {
            // Taken from the thread's own: that many threads asking for memory line by line wait for each other.
            let mut line = LINE.take();
            line.clear();
            line.resize(wide + 1, [0.0f32; 4]); // one more, for the last pixel's next
            let mut any = false;
            for j in 0..ny {
                let (i, f, k) = tap(m[4] * (y as f32 + part(j, ny)) + m[5], (y0, y1));
                if k <= 0.0 {
                    continue;
                }
                any = true;
                let (ka, kb) = ((1.0 - f) * k * share, f * k * share);
                let at = |i: usize| src[(i * sw + x0) * 4..][..wide * 4].iter();
                for ((l, a), b) in line.as_flattened_mut().iter_mut().zip(at(i)).zip(at((i + 1).min(y1 - 1))) {
                    *l += *a as f32 * ka + *b as f32 * kb;
                }
            }
            if !any {
                LINE.set(line);
                return;
            }
            line[wide] = line[wide - 1];
            for (o, taps) in row.chunks_exact_mut(4).zip(taps.chunks_exact(nx)).take(last / nx + 1).skip(first / nx) {
                let mut sum = [0.5f32; 4];
                for &(i, f, k) in taps {
                    let [a, b] = [line[i], line[i + 1]];
                    (0..4).for_each(|n| sum[n] += (a[n] + (b[n] - a[n]) * f) * k);
                }
                let left = 1.0 - (sum[3] - 0.5) / 255.0;
                if left > 0.001 {
                    (0..4).for_each(|n| sum[n] += o[n] as f32 * left);
                }
                o.copy_from_slice(&sum.map(|v| v as i32 as u8));
            }
            LINE.set(line);
        });
    }
}

/// Lay RGBA bytes, multiplied by their alpha, over others.
pub fn put(out: &mut [u8], top: &[u8]) {
    for (o, p) in out.chunks_exact_mut(4).zip(top.chunks_exact(4)) {
        match p[3] {
            255 => o.copy_from_slice(p),
            0 => {}
            a => (0..4).for_each(|c| o[c] = (p[c] as u32 + (o[c] as u32 * (255 - a as u32) + 127) / 255).min(255) as u8),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stripe(w: usize, h: usize, x: std::ops::Range<usize>, v: f32) -> Img {
        let mut img = Img { w, h, px: vec![[0.0, 0.0, 0.0, 1.0]; w * h] };
        for y in 0..h {
            x.clone().for_each(|x| img.px[y * w + x] = [v, v, v, 1.0]);
        }
        img
    }

    #[test]
    fn exposure_adds_up_light_like_a_camera() {
        // A white stripe 10 pixels wide crossing 40 pixels while the shutter is open.
        let img = stripe(200, 8, 95..105, 1.0);
        let out = expose(img.clone(), |k| translate((k - 0.5) * 40.0 / 200.0, 0.0), Edge::Repeat);
        let light = |i: &Img| i.px[4 * 200..5 * 200].iter().map(|p| p[0].powi(2)).sum::<f32>();
        assert!((light(&out) / light(&img) - 1.0).abs() < 0.02, "no light lost: {} {}", light(&out), light(&img));
        // The middle is lit for 10 of the 40 pixels: a quarter of the light, which shows as half as bright.
        let mid: Vec<f32> = (90..110).map(|x| out.px[4 * 200 + x][0]).collect();
        assert!(mid.iter().all(|v| (v - 0.5).abs() < 0.03), "{mid:?}");
        assert!(out.px[4 * 200 + 70][0] < 0.01 && out.px[4 * 200 + 130][0] < 0.01, "nothing past where it went");

        // Standing still it's just moved, and a flat picture stays the same however it moves.
        assert_eq!(expose(img.clone(), |_| translate(0.1, 0.0), Edge::Clear), warp(&img, &translate(0.1, 0.0), Edge::Clear));
        let flat = expose(stripe(64, 64, 0..64, 0.6), |k| translate(k * 0.2, k * 0.1), Edge::Repeat);
        assert!(flat.px.iter().all(|p| (p[0] - 0.6).abs() < 1e-3 && (p[3] - 1.0).abs() < 1e-3));
    }

    #[test]
    fn a_soft_edge_keeps_its_colour() {
        // Red over nothing: where it's half there, it's still plain red.
        let img = Img { w: 100, h: 4, px: (0..400).map(|i| if (30..70).contains(&(i % 100)) { [0.8, 0.0, 0.0, 1.0] } else { [0.0; 4] }).collect() };
        let out = expose(img, |k| translate(k * 0.2, 0.0), Edge::Clear);
        let half: Vec<_> = out.px[100..200].iter().filter(|p| p[3] > 0.05 && p[3] < 0.95).collect();
        assert!(half.len() > 10 && half.iter().all(|p| (p[0] / p[3] - 0.8).abs() < 0.01), "{half:?}");
    }

    /// Two rounds look like adding up every position one by one, for a turning, zooming picture with bare edges too.
    #[test]
    fn long_movements_match_the_slow_way() {
        let (w, h) = (320, 180);
        let img = Img { w, h, px: (0..w * h).map(|i| if (i % w / 16 + i / w / 16) % 2 == 0 { [1.0, 0.5, 0.1, 1.0] } else { [0.1, 0.1, 0.4, 1.0] }).collect() };
        let at = |k: f64| crate::comp::Xform { center: [0.3 + 0.3 * k as f32, 0.45 + 0.1 * k as f32], size: 0.5 + 0.05 * k as f32, angle: 10.0 * k as f32, ..Default::default() }.matrix(w, h);
        let fast = expose(img.clone(), at, Edge::Clear);
        let mut slow = vec![[0.0f32; 4]; w * h];
        for i in 0..400 {
            let one = warp(&img, &at((i as f64 + 0.5) / 400.0), Edge::Clear);
            slow.iter_mut().zip(&one.px).for_each(|(s, p)| if p[3] > 0.0 { (0..3).for_each(|c| s[c] += p[c] * p[c] / p[3] / 400.0); s[3] += p[3] / 400.0 });
        }
        let off = |c: usize, i: usize| (fast.px[i][c] - if c < 3 { (slow[i][c] * slow[i][3]).sqrt() } else { slow[i][3] }).abs();
        let all: Vec<f32> = (0..w * h).flat_map(|i| (0..4).map(move |c| off(c, i))).collect();
        let (mean, worst) = (all.iter().sum::<f32>() / all.len() as f32, all.iter().copied().fold(0.0, f32::max));
        assert!(mean < 0.004 && worst < 0.08, "mean {mean} worst {worst}");
    }

    /// A small picture on a long way has soft ends, not steps.
    #[test]
    fn small_pictures_smear_evenly() {
        let img = Img { w: 400, h: 40, px: vec![[1.0; 4]; 400 * 40] };
        let out = expose(img, |k| crate::comp::Xform { center: [0.3 + 0.4 * k as f32, 0.5], size: 0.1, ..Default::default() }.matrix(400, 40), Edge::Clear);
        let row: Vec<f32> = out.px[20 * 400..21 * 400].iter().map(|p| p[3]).collect();
        let step = row.windows(2).map(|p| (p[1] - p[0]).abs()).fold(0.0, f32::max);
        assert!(step < 0.035 && (row.iter().sum::<f32>() - 40.0).abs() < 1.0, "{step} {}", row.iter().sum::<f32>());
    }

    /// cargo test --release motion_speed -- --ignored --nocapture
    #[test]
    #[ignore]
    fn motion_speed() {
        let img = stripe(1920, 1080, 900..1000, 1.0);
        for px in [0.0, 5.0, 20.0, 60.0, 200.0] {
            let t = std::time::Instant::now();
            (0..10).for_each(|_| drop(std::hint::black_box(expose(img.clone(), |k| translate(0.05 + k * px / 1920.0, 0.01), Edge::Repeat))));
            println!("{px:5} px of movement: {:5.1} ms at 1080p", t.elapsed().as_secs_f64() * 100.0);
        }
    }
}
