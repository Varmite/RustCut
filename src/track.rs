//! Tracking maths: grayscale pyramids, corner features (Shi–Tomasi), pyramidal Lucas–Kanade flow,
//! normalised cross-correlation template matching, and robust (RANSAC) motion estimation from
//! translation up to full perspective. Pixel coordinates: integer (x, y) is the centre of that pixel.

use serde::{Deserialize, Serialize};

/// Row-major 3×3 matrix (a homography or one of its special cases).
pub type Mat3 = [f64; 9];
pub const IDENTITY: Mat3 = [1., 0., 0., 0., 1., 0., 0., 0., 1.];

pub fn mul(a: &Mat3, b: &Mat3) -> Mat3 {
    let mut r = [0.; 9];
    for i in 0..3 {
        for j in 0..3 {
            r[i * 3 + j] = (0..3).map(|k| a[i * 3 + k] * b[k * 3 + j]).sum();
        }
    }
    r
}

pub fn apply(m: &Mat3, p: [f64; 2]) -> [f64; 2] {
    let w = m[6] * p[0] + m[7] * p[1] + m[8];
    [(m[0] * p[0] + m[1] * p[1] + m[2]) / w, (m[3] * p[0] + m[4] * p[1] + m[5]) / w]
}

pub fn invert(m: &Mat3) -> Option<Mat3> {
    let c = [
        m[4] * m[8] - m[5] * m[7],
        m[2] * m[7] - m[1] * m[8],
        m[1] * m[5] - m[2] * m[4],
        m[5] * m[6] - m[3] * m[8],
        m[0] * m[8] - m[2] * m[6],
        m[2] * m[3] - m[0] * m[5],
        m[3] * m[7] - m[4] * m[6],
        m[1] * m[6] - m[0] * m[7],
        m[0] * m[4] - m[1] * m[3],
    ];
    let det = m[0] * c[0] + m[1] * c[3] + m[2] * c[6];
    (det.abs() > 1e-12).then(|| c.map(|v| v / det))
}

pub fn translate(dx: f64, dy: f64) -> Mat3 {
    [1., 0., dx, 0., 1., dy, 0., 0., 1.]
}

/// Normalised image coordinates (0..1) to pixel coordinates of a `w`×`h` image.
pub fn to_pixels(w: usize, h: usize) -> Mat3 {
    [w as f64, 0., -0.5, 0., h as f64, -0.5, 0., 0., 1.]
}

/// A motion expressed in pixels of a `w`×`h` image, re-expressed in normalised coordinates.
pub fn px_to_norm(m: &Mat3, w: usize, h: usize) -> Mat3 {
    let s = to_pixels(w, h);
    mul(&invert(&s).unwrap(), &mul(m, &s))
}

pub fn norm_to_px(m: &Mat3, w: usize, h: usize) -> Mat3 {
    let s = to_pixels(w, h);
    mul(&s, &mul(m, &invert(&s).unwrap()))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Channel {
    Luma,
    Red,
    Green,
    Blue,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Motion {
    Translation,
    TranslationRotation,
    TranslationRotationScale,
    Affine,
    Perspective,
}

impl Motion {
    pub const ALL: [Motion; 5] = [Motion::Translation, Motion::TranslationRotation, Motion::TranslationRotationScale, Motion::Affine, Motion::Perspective];

    pub fn label(self) -> &'static str {
        match self {
            Motion::Translation => "Translation",
            Motion::TranslationRotation => "Translation, Rotation",
            Motion::TranslationRotationScale => "Translation, Rotation, Scale",
            Motion::Affine => "Affine",
            Motion::Perspective => "Perspective",
        }
    }

    fn min_points(self) -> usize {
        match self {
            Motion::Translation => 1,
            Motion::TranslationRotation | Motion::TranslationRotationScale => 2,
            Motion::Affine => 3,
            Motion::Perspective => 4,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Gray {
    pub w: usize,
    pub h: usize,
    pub px: Vec<f32>,
}

impl Gray {
    pub fn new(w: usize, h: usize) -> Self {
        Self { w, h, px: vec![0.; w * h] }
    }

    /// From straight RGBA bytes.
    pub fn from_rgba(rgba: &[u8], w: usize, h: usize, ch: Channel) -> Self {
        let px = rgba
            .chunks_exact(4)
            .map(|p| {
                let [r, g, b] = [p[0], p[1], p[2]].map(|v| v as f32 / 255.0);
                match ch {
                    Channel::Luma => 0.2126 * r + 0.7152 * g + 0.0722 * b,
                    Channel::Red => r,
                    Channel::Green => g,
                    Channel::Blue => b,
                }
            })
            .collect();
        Self { w, h, px }
    }

    fn at(&self, x: usize, y: usize) -> f32 {
        self.px[y * self.w + x]
    }

    /// Bilinear sample, clamped to the edge.
    pub fn sample(&self, x: f32, y: f32) -> f32 {
        let x = x.clamp(0.0, (self.w - 1) as f32);
        let y = y.clamp(0.0, (self.h - 1) as f32);
        let (x0, y0) = (x as usize, y as usize);
        let (x1, y1) = ((x0 + 1).min(self.w - 1), (y0 + 1).min(self.h - 1));
        let (fx, fy) = (x - x0 as f32, y - y0 as f32);
        let top = self.at(x0, y0) * (1.0 - fx) + self.at(x1, y0) * fx;
        let bottom = self.at(x0, y1) * (1.0 - fx) + self.at(x1, y1) * fx;
        top * (1.0 - fy) + bottom * fy
    }

    /// [1 2 1] blur in both directions: tames noise before gradients.
    fn smooth(&self) -> Gray {
        let (w, h) = (self.w, self.h);
        let mut tmp = Gray::new(w, h);
        for y in 0..h {
            for x in 0..w {
                tmp.px[y * w + x] = (self.at(x.saturating_sub(1), y) + 2.0 * self.at(x, y) + self.at((x + 1).min(w - 1), y)) * 0.25;
            }
        }
        let mut out = Gray::new(w, h);
        for y in 0..h {
            for x in 0..w {
                out.px[y * w + x] = (tmp.at(x, y.saturating_sub(1)) + 2.0 * tmp.at(x, y) + tmp.at(x, (y + 1).min(h - 1))) * 0.25;
            }
        }
        out
    }

    fn half(&self) -> Gray {
        let (w, h) = (self.w / 2, self.h / 2);
        let mut out = Gray::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let (sx, sy) = (x * 2, y * 2);
                out.px[y * w + x] = (self.at(sx, sy) + self.at(sx + 1, sy) + self.at(sx, sy + 1) + self.at(sx + 1, sy + 1)) * 0.25;
            }
        }
        out
    }
}

/// Smoothed level 0 plus halvings, down to about 40 px.
pub fn pyramid(g: &Gray, levels: usize) -> Vec<Gray> {
    let mut v = vec![g.smooth()];
    while v.len() < levels && v.last().unwrap().w >= 80 && v.last().unwrap().h >= 80 {
        let next = v.last().unwrap().half();
        v.push(next);
    }
    v
}

/// Crossing-number point-in-polygon test.
pub fn inside(poly: &[[f32; 2]], p: [f32; 2]) -> bool {
    let mut c = false;
    let mut j = poly.len() - 1;
    for i in 0..poly.len() {
        let (a, b) = (poly[i], poly[j]);
        if (a[1] > p[1]) != (b[1] > p[1]) && p[0] < (b[0] - a[0]) * (p[1] - a[1]) / (b[1] - a[1]) + a[0] {
            c = !c;
        }
        j = i;
    }
    c
}

/// Strongest corners (smallest structure-tensor eigenvalue), at least `min_dist` apart.
pub fn features(g: &Gray, keep: impl Fn([f32; 2]) -> bool, max: usize, min_dist: f32, quality: f32) -> Vec<[f32; 2]> {
    const R: usize = 3;
    const MARGIN: usize = 10;
    let (w, h) = (g.w, g.h);
    if w < 2 * MARGIN + 2 || h < 2 * MARGIN + 2 || max == 0 {
        return Vec::new();
    }
    // Integral images of the gradient products, for O(1) window sums.
    let iw = w + 1;
    let mut sums = vec![[0f64; 3]; iw * (h + 1)];
    for y in 0..h {
        let mut row = [0f64; 3];
        for x in 0..w {
            let (ix, iy) = if x > 0 && x + 1 < w && y > 0 && y + 1 < h {
                (((g.at(x + 1, y) - g.at(x - 1, y)) * 0.5) as f64, ((g.at(x, y + 1) - g.at(x, y - 1)) * 0.5) as f64)
            } else {
                (0.0, 0.0)
            };
            row[0] += ix * ix;
            row[1] += ix * iy;
            row[2] += iy * iy;
            let above = sums[y * iw + x + 1];
            sums[(y + 1) * iw + x + 1] = [above[0] + row[0], above[1] + row[1], above[2] + row[2]];
        }
    }
    let window = |x: usize, y: usize, k: usize| {
        let (x0, y0, x1, y1) = (x - R, y - R, x + R + 1, y + R + 1);
        sums[y1 * iw + x1][k] - sums[y0 * iw + x1][k] - sums[y1 * iw + x0][k] + sums[y0 * iw + x0][k]
    };
    let mut score = vec![0f32; w * h];
    let mut best = 0f32;
    for y in MARGIN..h - MARGIN {
        for x in MARGIN..w - MARGIN {
            if !keep([x as f32, y as f32]) {
                continue;
            }
            let (a, b, c) = (window(x, y, 0), window(x, y, 1), window(x, y, 2));
            let l = ((a + c) / 2.0 - (((a - c) / 2.0).powi(2) + b * b).sqrt()) as f32;
            score[y * w + x] = l;
            best = best.max(l);
        }
    }
    if best <= 1e-7 {
        return Vec::new();
    }
    let floor = best * quality;
    let mut cands: Vec<(f32, usize, usize)> = Vec::new();
    for y in MARGIN..h - MARGIN {
        for x in MARGIN..w - MARGIN {
            let s = score[y * w + x];
            // Local maxima only.
            if s > floor && (0..9).all(|k| (k == 4) || score[(y + k / 3 - 1) * w + x + k % 3 - 1] <= s) {
                cands.push((s, x, y));
            }
        }
    }
    cands.sort_by(|a, b| b.0.total_cmp(&a.0));
    let cell = min_dist.max(1.0);
    let (gw, gh) = ((w as f32 / cell) as usize + 1, (h as f32 / cell) as usize + 1);
    let mut grid: Vec<Vec<[f32; 2]>> = vec![Vec::new(); gw * gh];
    let mut out = Vec::new();
    for (_, x, y) in cands {
        let p = [x as f32, y as f32];
        let (cx, cy) = ((p[0] / cell) as usize, (p[1] / cell) as usize);
        let near = (cy.saturating_sub(1)..=(cy + 1).min(gh - 1))
            .flat_map(|yy| (cx.saturating_sub(1)..=(cx + 1).min(gw - 1)).map(move |xx| (xx, yy)))
            .any(|(xx, yy)| grid[yy * gw + xx].iter().any(|q| (q[0] - p[0]).powi(2) + (q[1] - p[1]).powi(2) < min_dist * min_dist));
        if !near {
            grid[cy * gw + cx].push(p);
            out.push(p);
            if out.len() >= max {
                break;
            }
        }
    }
    out
}

/// Pyramidal Lucas–Kanade: where `p` in image `a` went to in image `b`.
pub fn lk(a: &[Gray], b: &[Gray], p: [f32; 2]) -> Option<[f32; 2]> {
    const WIN: i32 = 7;
    let top = a.len().min(b.len()) - 1;
    let mut g = [0f32; 2];
    let mut tpl = Vec::with_capacity(((2 * WIN + 1) * (2 * WIN + 1)) as usize);
    for l in (0..=top).rev() {
        let s = (1u32 << l) as f32;
        let (pa, ia, ib) = ([p[0] / s, p[1] / s], &a[l], &b[l]);
        tpl.clear();
        let (mut gxx, mut gxy, mut gyy) = (0f32, 0f32, 0f32);
        for dy in -WIN..=WIN {
            for dx in -WIN..=WIN {
                let (x, y) = (pa[0] + dx as f32, pa[1] + dy as f32);
                let ix = (ia.sample(x + 1.0, y) - ia.sample(x - 1.0, y)) * 0.5;
                let iy = (ia.sample(x, y + 1.0) - ia.sample(x, y - 1.0)) * 0.5;
                tpl.push((ia.sample(x, y), ix, iy));
                gxx += ix * ix;
                gxy += ix * iy;
                gyy += iy * iy;
            }
        }
        let det = gxx * gyy - gxy * gxy;
        if det < 1e-10 {
            return None; // flat or edge-only patch: the motion is ambiguous
        }
        let mut v = [0f32; 2];
        for _ in 0..30 {
            let (mut bx, mut by) = (0f32, 0f32);
            let mut k = 0;
            for dy in -WIN..=WIN {
                for dx in -WIN..=WIN {
                    let (i, ix, iy) = tpl[k];
                    k += 1;
                    let d = i - ib.sample(pa[0] + dx as f32 + g[0] + v[0], pa[1] + dy as f32 + g[1] + v[1]);
                    bx += d * ix;
                    by += d * iy;
                }
            }
            let (ex, ey) = ((gyy * bx - gxy * by) / det, (gxx * by - gxy * bx) / det);
            v[0] += ex;
            v[1] += ey;
            if ex * ex + ey * ey < 1e-4 {
                break;
            }
        }
        g = if l > 0 { [2.0 * (g[0] + v[0]), 2.0 * (g[1] + v[1])] } else { [g[0] + v[0], g[1] + v[1]] };
    }
    let q = [p[0] + g[0], p[1] + g[1]];
    let (w, h) = (b[0].w as f32, b[0].h as f32);
    (q[0] >= 0.0 && q[1] >= 0.0 && q[0] < w && q[1] < h && q.iter().all(|v| v.is_finite())).then_some(q)
}

/// The `(2*half+1)` window around `c`, sampled bilinearly.
pub fn template(img: &Gray, c: [f32; 2], half: [usize; 2]) -> Gray {
    let (w, h) = (2 * half[0] + 1, 2 * half[1] + 1);
    let mut t = Gray::new(w, h);
    for j in 0..h {
        for i in 0..w {
            t.px[j * w + i] = img.sample(c[0] + i as f32 - half[0] as f32, c[1] + j as f32 - half[1] as f32);
        }
    }
    t
}

/// Best normalised cross-correlation of `tpl` within `search` pixels of `guess`, refined to sub-pixel.
/// Returns the new centre and the match score (1.0 is perfect).
pub fn match_template(img: &Gray, tpl: &Gray, guess: [f32; 2], search: [usize; 2]) -> Option<([f32; 2], f32)> {
    let (hw, hh) = ((tpl.w / 2) as i64, (tpl.h / 2) as i64);
    let n = (tpl.w * tpl.h) as f64;
    let mean = tpl.px.iter().map(|&v| v as f64).sum::<f64>() / n;
    let t: Vec<f64> = tpl.px.iter().map(|&v| v as f64 - mean).collect();
    let tt: f64 = t.iter().map(|v| v * v).sum();
    if tt < 1e-9 {
        return None;
    }
    let (gx, gy) = (guess[0].round() as i64, guess[1].round() as i64);
    let (sx, sy) = (search[0] as i64, search[1] as i64);
    let (cols, rows) = ((2 * sx + 1) as usize, (2 * sy + 1) as usize);
    let mut scores = vec![f64::NAN; cols * rows];
    let mut best: Option<(usize, usize, f64)> = None;
    for oy in 0..rows {
        for ox in 0..cols {
            let (cx, cy) = (gx - sx + ox as i64, gy - sy + oy as i64);
            if cx - hw < 0 || cy - hh < 0 || cx + hw >= img.w as i64 || cy + hh >= img.h as i64 {
                continue;
            }
            let (mut si, mut sii, mut sti) = (0f64, 0f64, 0f64);
            let mut k = 0;
            for j in 0..tpl.h {
                let row = (cy - hh) as usize + j;
                let base = row * img.w + (cx - hw) as usize;
                for i in 0..tpl.w {
                    let v = img.px[base + i] as f64;
                    si += v;
                    sii += v * v;
                    sti += t[k] * v;
                    k += 1;
                }
            }
            let var = sii - si * si / n;
            let s = if var > 1e-12 { sti / (tt * var).sqrt() } else { 0.0 };
            scores[oy * cols + ox] = s;
            if best.is_none_or(|b| s > b.2) {
                best = Some((ox, oy, s));
            }
        }
    }
    let (bx, by, s) = best?;
    let peak = |a: f64, b: f64, c: f64| {
        let d = a - 2.0 * b + c;
        if a.is_nan() || c.is_nan() || d.abs() < 1e-12 { 0.0 } else { ((a - c) / (2.0 * d)).clamp(-0.5, 0.5) }
    };
    let at = |x: usize, y: usize| scores[y * cols + x];
    let dx = if bx > 0 && bx + 1 < cols { peak(at(bx - 1, by), s, at(bx + 1, by)) } else { 0.0 };
    let dy = if by > 0 && by + 1 < rows { peak(at(bx, by - 1), s, at(bx, by + 1)) } else { 0.0 };
    let c = [(gx - sx + bx as i64) as f64 + dx, (gy - sy + by as i64) as f64 + dy];
    Some(([c[0] as f32, c[1] as f32], s as f32))
}

/// Gauss–Jordan solve of `a x = b` (n×n, row-major).
fn solve(mut a: Vec<f64>, mut b: Vec<f64>) -> Option<Vec<f64>> {
    let n = b.len();
    for col in 0..n {
        let piv = (col..n).max_by(|&i, &j| a[i * n + col].abs().total_cmp(&a[j * n + col].abs()))?;
        if a[piv * n + col].abs() < 1e-12 {
            return None;
        }
        for k in 0..n {
            a.swap(col * n + k, piv * n + k);
        }
        b.swap(col, piv);
        for r in 0..n {
            if r != col {
                let f = a[r * n + col] / a[col * n + col];
                for k in col..n {
                    a[r * n + k] -= f * a[col * n + k];
                }
                b[r] -= f * b[col];
            }
        }
    }
    Some((0..n).map(|i| b[i] / a[i * n + i]).collect())
}

/// Least-squares motion of the given type taking `src` onto `dst`.
pub fn fit(m: Motion, src: &[[f64; 2]], dst: &[[f64; 2]]) -> Option<Mat3> {
    let n = src.len();
    if n < m.min_points() {
        return None;
    }
    let centroid = |v: &[[f64; 2]]| {
        let s = v.iter().fold([0.0, 0.0], |a, p| [a[0] + p[0], a[1] + p[1]]);
        [s[0] / n as f64, s[1] / n as f64]
    };
    let (cs, cd) = (centroid(src), centroid(dst));
    match m {
        Motion::Translation => Some(translate(cd[0] - cs[0], cd[1] - cs[1])),
        Motion::TranslationRotation | Motion::TranslationRotationScale => {
            let (mut sxx, mut sxy, mut norm) = (0.0, 0.0, 0.0);
            for (s, d) in src.iter().zip(dst) {
                let (a, b) = ([s[0] - cs[0], s[1] - cs[1]], [d[0] - cd[0], d[1] - cd[1]]);
                sxx += a[0] * b[0] + a[1] * b[1];
                sxy += a[0] * b[1] - a[1] * b[0];
                norm += a[0] * a[0] + a[1] * a[1];
            }
            if norm < 1e-12 {
                return None;
            }
            let (mut a, mut b) = (sxx / norm, sxy / norm);
            if m == Motion::TranslationRotation {
                let len = a.hypot(b);
                if len < 1e-12 {
                    return None;
                }
                (a, b) = (a / len, b / len);
            }
            let (tx, ty) = (cd[0] - (a * cs[0] - b * cs[1]), cd[1] - (b * cs[0] + a * cs[1]));
            Some([a, -b, tx, b, a, ty, 0., 0., 1.])
        }
        Motion::Affine => {
            let mut ata = vec![0.0; 9];
            let (mut bx, mut by) = (vec![0.0; 3], vec![0.0; 3]);
            for (s, d) in src.iter().zip(dst) {
                let r = [s[0] - cs[0], s[1] - cs[1], 1.0];
                for i in 0..3 {
                    for j in 0..3 {
                        ata[i * 3 + j] += r[i] * r[j];
                    }
                    bx[i] += r[i] * (d[0] - cd[0]);
                    by[i] += r[i] * (d[1] - cd[1]);
                }
            }
            let x = solve(ata.clone(), bx)?;
            let y = solve(ata, by)?;
            // Fitted on centred points: undo the centring.
            let local = [x[0], x[1], x[2], y[0], y[1], y[2], 0., 0., 1.];
            Some(mul(&translate(cd[0], cd[1]), &mul(&local, &translate(-cs[0], -cs[1]))))
        }
        Motion::Perspective => {
            // Normalised DLT with h33 = 1 (Hartley): centre and scale both point sets first.
            let norm = |v: &[[f64; 2]], c: [f64; 2]| {
                let d = v.iter().map(|p| (p[0] - c[0]).hypot(p[1] - c[1])).sum::<f64>() / n as f64;
                let s = if d > 1e-12 { std::f64::consts::SQRT_2 / d } else { 1.0 };
                [s, 0., -s * c[0], 0., s, -s * c[1], 0., 0., 1.]
            };
            let (ts, td) = (norm(src, cs), norm(dst, cd));
            let mut ata = vec![0.0; 64];
            let mut atb = vec![0.0; 8];
            for (s, d) in src.iter().zip(dst) {
                let (p, q) = (apply(&ts, *s), apply(&td, *d));
                let rows = [
                    ([p[0], p[1], 1., 0., 0., 0., -p[0] * q[0], -p[1] * q[0]], q[0]),
                    ([0., 0., 0., p[0], p[1], 1., -p[0] * q[1], -p[1] * q[1]], q[1]),
                ];
                for (r, rhs) in rows {
                    for i in 0..8 {
                        for j in 0..8 {
                            ata[i * 8 + j] += r[i] * r[j];
                        }
                        atb[i] += r[i] * rhs;
                    }
                }
            }
            let h = solve(ata, atb)?;
            let hn = [h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7], 1.0];
            let out = mul(&invert(&td)?, &mul(&hn, &ts));
            (out[8].abs() > 1e-12).then(|| out.map(|v| v / out[8]))
        }
    }
}

/// Robust fit: try minimal samples, keep the one most points agree with (within `threshold` px), refit on those.
pub fn ransac(m: Motion, src: &[[f64; 2]], dst: &[[f64; 2]], threshold: f64, iterations: usize) -> Option<(Mat3, usize)> {
    let (n, k) = (src.len(), m.min_points());
    if n < k {
        return None;
    }
    let inliers = |h: &Mat3| -> Vec<usize> {
        (0..n)
            .filter(|&i| {
                let p = apply(h, src[i]);
                (p[0] - dst[i][0]).hypot(p[1] - dst[i][1]) < threshold
            })
            .collect()
    };
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let mut best: Vec<usize> = Vec::new();
    for _ in 0..iterations {
        let mut pick: Vec<usize> = Vec::with_capacity(k);
        while pick.len() < k {
            let i = (next() % n as u64) as usize;
            if !pick.contains(&i) {
                pick.push(i);
            }
        }
        let s: Vec<_> = pick.iter().map(|&i| src[i]).collect();
        let d: Vec<_> = pick.iter().map(|&i| dst[i]).collect();
        if let Some(h) = fit(m, &s, &d) {
            let inl = inliers(&h);
            if inl.len() > best.len() {
                best = inl;
                if best.len() == n {
                    break;
                }
            }
        }
    }
    if best.len() < k {
        return None;
    }
    let s: Vec<_> = best.iter().map(|&i| src[i]).collect();
    let d: Vec<_> = best.iter().map(|&i| dst[i]).collect();
    let h = fit(m, &s, &d)?;
    let count = inliers(&h).len();
    Some((h, count))
}

#[derive(Clone, Copy, Debug)]
pub struct PlanarParams {
    pub motion: Motion,
    pub max_features: usize,
    pub min_distance: f32,
    pub quality: f32,
    pub precision: f32,
}

/// How the plane inside `region` (pixels, image `a`) moved from `a` to `b`, in pixels.
/// Returns the motion and the inlier feature positions in `b`.
pub fn planar_step(a: &[Gray], b: &[Gray], region: &[[f32; 2]], p: &PlanarParams) -> Result<(Mat3, Vec<[f32; 2]>), String> {
    let pts = features(&a[0], |q| inside(region, q), p.max_features, p.min_distance, p.quality);
    let need = (p.motion.min_points() * 2).max(6);
    if pts.len() < need {
        return Err(format!("Not enough detail inside the tracked area ({} features)", pts.len()));
    }
    let (mut src, mut dst) = (Vec::new(), Vec::new());
    for q in pts {
        // Forward then back again: a point that doesn't return to where it started is unreliable.
        if let Some(f) = lk(a, b, q)
            && let Some(back) = lk(b, a, f)
            && (back[0] - q[0]).hypot(back[1] - q[1]) < 1.0
        {
            src.push([q[0] as f64, q[1] as f64]);
            dst.push([f[0] as f64, f[1] as f64]);
        }
    }
    if src.len() < need {
        return Err("Lost the track (too few points could be followed)".into());
    }
    let (h, count) = ransac(p.motion, &src, &dst, p.precision as f64, 400).ok_or("Lost the track")?;
    if count < need {
        return Err("Lost the track (points disagree about the motion)".into());
    }
    let inl = dst.iter().zip(&src).filter(|(d, s)| {
        let q = apply(&h, **s);
        (q[0] - d[0]).hypot(q[1] - d[1]) < p.precision as f64
    });
    Ok((h, inl.map(|(d, _)| [d[0] as f32, d[1] as f32]).collect()))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Smooth random texture: value noise at two scales.
    pub(crate) fn texture(w: usize, h: usize, seed: u64) -> Gray {
        let mut s = seed | 1;
        let mut rnd = || {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            (s % 1000) as f32 / 1000.0
        };
        let layer = |cell: usize, rnd: &mut dyn FnMut() -> f32| {
            let (gw, gh) = (w / cell + 2, h / cell + 2);
            let grid: Vec<f32> = (0..gw * gh).map(|_| rnd()).collect();
            let g = Gray { w: gw, h: gh, px: grid };
            (0..w * h).map(|i| g.sample((i % w) as f32 / cell as f32, (i / w) as f32 / cell as f32)).collect::<Vec<f32>>()
        };
        let a = layer(9, &mut rnd);
        let b = layer(4, &mut rnd);
        Gray { w, h, px: a.iter().zip(&b).map(|(a, b)| 0.7 * a + 0.3 * b).collect() }
    }

    /// `img` seen through motion `m`: out(p) = img(m⁻¹ p).
    pub(crate) fn warp(img: &Gray, m: &Mat3) -> Gray {
        let inv = invert(m).unwrap();
        let mut out = Gray::new(img.w, img.h);
        for y in 0..img.h {
            for x in 0..img.w {
                let q = apply(&inv, [x as f64, y as f64]);
                out.px[y * img.w + x] = img.sample(q[0] as f32, q[1] as f32);
            }
        }
        out
    }

    fn close(a: &Mat3, b: &Mat3, pts: &[[f64; 2]], tol: f64) -> bool {
        pts.iter().all(|&p| {
            let (x, y) = (apply(a, p), apply(b, p));
            (x[0] - y[0]).hypot(x[1] - y[1]) < tol
        })
    }

    #[test]
    fn fit_recovers_every_motion_type_and_ransac_ignores_outliers() {
        let src: Vec<[f64; 2]> = (0..30).map(|i| [(i * 37 % 200) as f64, (i * 53 % 150) as f64]).collect();
        let (c, s) = (0.2f64.cos(), 0.2f64.sin());
        let cases = [
            (Motion::Translation, translate(5.0, -3.0)),
            (Motion::TranslationRotation, [c, -s, 4.0, s, c, 2.0, 0., 0., 1.]),
            (Motion::TranslationRotationScale, [1.1 * c, -1.1 * s, 4.0, 1.1 * s, 1.1 * c, 2.0, 0., 0., 1.]),
            (Motion::Affine, [1.1, 0.2, 3.0, -0.1, 0.9, 7.0, 0., 0., 1.]),
            (Motion::Perspective, [1.05, 0.1, 3.0, -0.05, 0.95, 7.0, 0.0004, -0.0003, 1.]),
        ];
        for (m, truth) in cases {
            let mut dst: Vec<[f64; 2]> = src.iter().map(|&p| apply(&truth, p)).collect();
            let h = fit(m, &src, &dst).unwrap();
            assert!(close(&h, &truth, &src, 1e-6), "{m:?}");
            for d in dst.iter_mut().step_by(4) {
                d[0] += 40.0; // a quarter of the matches are wrong
            }
            let (h, n) = ransac(m, &src, &dst, 1.0, 300).unwrap();
            assert!(close(&h, &truth, &src, 1e-6), "ransac {m:?}");
            assert_eq!(n, 30 - 8);
        }
    }

    #[test]
    fn lk_and_template_match_find_subpixel_shifts() {
        let a = texture(240, 180, 7);
        let b = warp(&a, &translate(6.3, -4.6));
        let (pa, pb) = (pyramid(&a, 4), pyramid(&b, 4));
        // Away from the border, where the shifted image has no real content.
        for p in features(&pa[0], |p| (20.0..220.0).contains(&p[0]) && (20.0..160.0).contains(&p[1]), 40, 12.0, 0.05) {
            let q = lk(&pa, &pb, p).unwrap();
            assert!((q[0] - p[0] - 6.3).abs() < 0.1 && (q[1] - p[1] + 4.6).abs() < 0.1, "{p:?} -> {q:?}");
        }
        let c = [120.0, 90.0];
        let tpl = template(&a, c, [12, 12]);
        let (found, score) = match_template(&b, &tpl, c, [15, 15]).unwrap();
        assert!(score > 0.95, "{score}");
        assert!((found[0] - 126.3).abs() < 0.2 && (found[1] - 85.4).abs() < 0.2, "{found:?}");
    }

    #[test]
    fn planar_step_follows_a_perspective_move() {
        let a = texture(320, 240, 11);
        let truth: Mat3 = [1.02, 0.03, 4.0, -0.02, 0.99, -3.0, 0.00012, -0.00008, 1.0];
        let b = warp(&a, &truth);
        let region = [[60.0, 50.0], [260.0, 50.0], [260.0, 190.0], [60.0, 190.0]];
        let params = PlanarParams { motion: Motion::Perspective, max_features: 150, min_distance: 8.0, quality: 0.02, precision: 1.0 };
        let (h, inliers) = planar_step(&pyramid(&a, 4), &pyramid(&b, 4), &region, &params).unwrap();
        assert!(inliers.len() > 30, "{}", inliers.len());
        let corners: Vec<[f64; 2]> = region.iter().map(|p| [p[0] as f64, p[1] as f64]).collect();
        assert!(close(&h, &truth, &corners, 0.5));
        // A flat area has nothing to track.
        let flat = Gray { w: 320, h: 240, px: vec![0.5; 320 * 240] };
        assert!(planar_step(&pyramid(&flat, 4), &pyramid(&flat, 4), &region, &params).is_err());
    }
}
