//! Fine edges for Smart Mask's Best model: hair, fur and soft outlines at the video's own resolution.
//! ViTMatte (Apache 2.0) looks only at small squares along the outline the other model found, so the time goes by how
//! much outline there is, not by the size of the picture. What it finds is kept in a file per frame, named after its
//! contents; the mask in the project holds that name (`text#name`).

use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use windows::AI::MachineLearning::{LearningModelDevice, LearningModelDeviceKind};
use windows::Win32::Foundation::E_FAIL;
use windows::Win32::Storage::Compression::*;
use windows::core::{Error, Result};

use crate::carry::{self, Motion, Shot};
use crate::comp::par_chunks;
use crate::smart::{In, N, Net, box_mean, read, resize, spread};

/// Side of the squares it looks at, and what neighbours share at least.
pub const TILE: usize = 384;
const SHARED: usize = 64;
/// How far inside and outside the outline it looks, in picture heights: hair stands off outside.
const BAND: [f32; 2] = [0.02, 0.035];

pub struct Edges(Net);

impl Edges {
    pub fn load(file: &Path) -> Result<Self> {
        LearningModelDevice::Create(LearningModelDeviceKind::DirectXHighPerformance)
            .and_then(|gpu| Self::on(file, &gpu, true))
            .or_else(|_| Self::on(file, &LearningModelDevice::Create(LearningModelDeviceKind::Cpu)?, false))
    }

    fn on(file: &Path, device: &LearningModelDevice, half: bool) -> Result<Self> {
        let damaged = || Error::new(E_FAIL, "the fine edges model is damaged");
        let file = std::fs::read(file).map_err(|e| Error::new(E_FAIL, e.to_string()))?;
        let mut file = crate::onnx::no_einsum(&file).ok_or_else(damaged)?;
        if half {
            file = crate::onnx::to_half(&file).ok_or_else(damaged)?;
        }
        let side = TILE as u32;
        Ok(Self(Net::sized(&file, device, half, &[("batch_size", 1), ("num_channels", 4), ("height", side), ("width", side)])?))
    }

    /// How much of each pixel belongs to the object (0..255), where `known` doesn't say. `ready`: a square (left, top,
    /// side) that's known some other way.
    pub fn find(&self, rgba: &[u8], w: usize, h: usize, known: &[u8], ready: impl Fn([usize; 3]) -> Option<Vec<f32>>) -> Result<Vec<u8>> {
        let mut input = vec![0f32; 4 * TILE * TILE];
        let mut found = Vec::new();
        for (x0, y0) in tiles(known, w, h) {
            if let Some(v) = ready([x0, y0, TILE]) {
                found.push((x0, y0, v));
                continue;
            }
            // Past the picture's edge (it can be smaller than a square) its last pixels go on.
            let at = |i: usize| (y0 + i / TILE % TILE).min(h - 1) * w + (x0 + i % TILE).min(w - 1);
            par_chunks(&mut input, TILE, |row, out| {
                let (c, first) = (row / TILE, row % TILE * TILE);
                out.iter_mut().enumerate().for_each(|(x, o)| {
                    let i = at(first + x);
                    *o = if c < 3 { rgba[i * 4 + c] as f32 / 127.5 - 1.0 } else { known[i] as f32 / 255.0 };
                });
            });
            let side = TILE as i64;
            found.push((x0, y0, read(&self.0.run(&[("pixel_values", In::Data(&[1, 4, side, side], &input))], &["alphas"])?["alphas"])?));
        }
        let mut out = known.to_vec();
        par_chunks(&mut out, w, |y, row| {
            let here: Vec<_> = found.iter().filter(|f| (f.1..f.1 + TILE).contains(&y)).collect();
            for (x, o) in row.iter_mut().enumerate().filter(|o| *o.1 == UNKNOWN) {
                let (mut sum, mut weight) = (0.0, 0.0);
                for (x0, y0, v) in here.iter().filter(|f| (f.0..f.0 + TILE).contains(&x)) {
                    let (x, y) = (x - x0, y - y0);
                    // Squares fade into each other where they overlap.
                    let k = x.min(TILE - 1 - x).min(y.min(TILE - 1 - y)).min(SHARED / 2) as f32 + 0.1;
                    sum += v[y * TILE + x] * k;
                    weight += k;
                }
                if weight > 0.0 {
                    *o = (sum / weight * 255.0).round() as u8;
                }
            }
        });
        Ok(out)
    }
}

/// Fine edges of one frame after the other. The network looks at every few frames; what it found is carried to those
/// between, except to squares where the picture changed in a way that doesn't say where the edges went.
pub struct Following<'a> {
    edges: &'a Edges,
    size: [usize; 2],
    /// The latest frame the network looked at, and its edges.
    last: Option<(Arc<Shot>, Vec<u8>)>,
    wait: Vec<(Arc<Shot>, Arc<str>)>,
}

/// It looks at one frame in this many.
const EVERY: usize = 2;

type Finished = Vec<(Arc<Shot>, Arc<str>, Vec<u8>)>;

impl<'a> Following<'a> {
    pub fn new(edges: &'a Edges, size: [usize; 2]) -> Self {
        Self { edges, size, last: None, wait: Vec::new() }
    }

    /// The next frame and its rough outline (None: there are no more); the frames that are finished now.
    pub fn next(&mut self, frame: Option<(Arc<Shot>, Arc<str>)>) -> Result<Finished> {
        let more = frame.is_some();
        self.wait.extend(frame);
        if self.wait.is_empty() || more && self.last.is_some() && self.wait.len() < EVERY {
            return Ok(Vec::new());
        }
        let [w, h] = self.size;
        let (shot, mask) = self.wait.pop().unwrap();
        let known = regions(&crate::smart::unpack(&mask), w, h);
        let alpha = self.edges.find(&shot.rgba, w, h, &known, |_| None)?;
        let mut out = Vec::new();
        let n = self.wait.len() + 1;
        for (i, (s, m)) in std::mem::take(&mut self.wait).into_iter().enumerate() {
            let known = regions(&crate::smart::unpack(&m), w, h);
            let near = |q: f32| match (&self.last, &s.planes, &shot.planes) {
                (Some((before, old)), Some(here), Some(after)) => before.planes.as_ref().map(|b| (here, [(b, &old[..], 1.0 - q), (after, &alpha[..], q)])),
                _ => None,
            };
            let near = near((i + 1) as f32 / n as f32).map(|(here, near)| {
                let need = carry::blocks(&known, UNKNOWN, w, h);
                (here, near.map(|(there, alpha, q)| (there, Motion::find(here, there).finer(here, there, &need), alpha, q)))
            });
            let ready = |square| near.as_ref().and_then(|(here, [a, b])| carry::edges(here, [(a.0, &a.1, a.2, a.3), (b.0, &b.1, b.2, b.3)], &known, UNKNOWN, square));
            let alpha = self.edges.find(&s.rgba, w, h, &known, ready)?;
            out.push((s, m, alpha));
        }
        out.push((shot.clone(), mask, alpha.clone()));
        self.last = Some((shot, alpha));
        Ok(out)
    }
}

const UNKNOWN: u8 = 128;

/// 255 well inside the outline, 0 well outside, `UNKNOWN` near it.
pub fn regions(mask: &[f32], w: usize, h: usize) -> Vec<u8> {
    // Where the model isn't sure its answer is speckled, cell by cell.
    let mask = &box_mean(mask, N, N, 1);
    let moved = |out: bool| {
        let r = BAND[out as usize] * N as f32;
        resize(&spread(&spread(mask, r * h as f32 / w.max(1) as f32, 1, out), r, N, out), N, N, w, h)
    };
    moved(false).iter().zip(moved(true)).map(|(inner, outer)| if *inner > 0.0 { 255 } else if outer < 0.0 { 0 } else { UNKNOWN }).collect()
}

/// Corners of squares that cover everything unknown.
pub fn tiles(known: &[u8], w: usize, h: usize) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let step = TILE - SHARED;
    let row_has = |y: usize| known[y * w..(y + 1) * w].contains(&UNKNOWN);
    let mut y = 0;
    while let Some(top) = (y..h).find(|&y| row_has(y)) {
        let y0 = top.saturating_sub(SHARED / 2).min(h.saturating_sub(TILE));
        let end = if y0 + TILE >= h { h } else { y0 + step + SHARED / 2 };
        let mut x = 0;
        while let Some(left) = (x..w).find(|&x| (top..end).any(|y| known[y * w + x] == UNKNOWN)) {
            let x0 = left.saturating_sub(SHARED / 2).min(w.saturating_sub(TILE));
            out.push((x0, y0));
            x = if x0 + TILE >= w { w } else { x0 + step + SHARED / 2 };
        }
        y = end;
    }
    out
}

// ---- keeping them ----------------------------------------------------------------------------

/// One frame's edges.
pub struct Fine {
    w: usize,
    h: usize,
    alpha: Vec<u8>,
}

fn folder() -> PathBuf {
    if cfg!(test) {
        return std::env::temp_dir().join("rustcut-test").join("edges");
    }
    crate::project::Library::default_root().join("Fine Edges")
}

fn place(name: &str) -> PathBuf {
    folder().join(name)
}

fn is_name(s: &str) -> bool {
    s.len() == 24 && s.bytes().all(|c| c.is_ascii_hexdigit())
}

/// Keep a frame's edges on disk; its name.
pub fn keep(alpha: &[u8], w: usize, h: usize) -> std::io::Result<String> {
    // 64 steps are plenty for an edge, and take a third less room.
    let even: Vec<u8> = alpha.iter().map(|&a| ((a as u32 + 2) / 4 * 4).min(255) as u8).collect();
    let mut file = [(w as u32).to_le_bytes(), (h as u32).to_le_bytes()].concat();
    file.extend(squeeze(&even)?);
    let name = crate::smart::sha256(&file)[..24].to_string();
    let to = place(&name);
    if !to.exists() {
        std::fs::create_dir_all(folder())?;
        let part = to.with_extension("part");
        std::fs::write(&part, file)?;
        std::fs::rename(part, to)?;
    }
    Ok(name)
}

fn squeeze(data: &[u8]) -> Result<Vec<u8>> {
    unsafe {
        let mut c = COMPRESSOR_HANDLE::default();
        CreateCompressor(COMPRESS_ALGORITHM_XPRESS_HUFF, None, &mut c)?;
        let (mut out, mut n) = (vec![0u8; data.len() + data.len() / 8 + 4096], 0);
        let done = Compress(c, Some(data.as_ptr().cast()), data.len(), Some(out.as_mut_ptr().cast()), out.len(), &mut n);
        let _ = CloseCompressor(c);
        done?;
        out.truncate(n);
        Ok(out)
    }
}

fn open(name: &str) -> Option<Fine> {
    let file = std::fs::read(place(name)).ok()?;
    let size = |i: usize| Some(u32::from_le_bytes(file.get(i..i + 4)?.try_into().ok()?) as usize);
    let (w, h) = (size(0)?, size(4)?);
    if w == 0 || h == 0 || w > 16384 || h > 16384 {
        return None;
    }
    let (mut alpha, mut n) = (vec![0u8; w * h], 0);
    unsafe {
        let mut d = DECOMPRESSOR_HANDLE::default();
        CreateDecompressor(COMPRESS_ALGORITHM_XPRESS_HUFF, None, &mut d).ok()?;
        let done = Decompress(d, Some(file[8..].as_ptr().cast()), file.len() - 8, Some(alpha.as_mut_ptr().cast()), alpha.len(), Some(&mut n));
        let _ = CloseDecompressor(d);
        done.ok()?;
    }
    (n == w * h).then_some(Fine { w, h, alpha })
}

/// The frames used last, also those that aren't there. A 4K one takes 8 MB.
static OPEN: Mutex<VecDeque<(String, Option<Arc<Fine>>)>> = Mutex::new(VecDeque::new());

/// The edges a mask points to, if it has any and they're on this PC.
pub fn of(mask: &str) -> Option<Arc<Fine>> {
    let name = mask.split_once('#').map(|m| m.1).filter(|n| is_name(n))?;
    if let Some(f) = OPEN.lock().unwrap().iter().find(|f| f.0 == name) {
        return f.1.clone();
    }
    let fine = open(name).map(Arc::new);
    let mut held = OPEN.lock().unwrap();
    held.push_front((name.into(), fine.clone()));
    held.truncate(16);
    fine
}

impl Fine {
    /// At most `most` wide.
    pub fn small(&self, most: usize) -> ([usize; 2], Vec<f32>) {
        let w = self.w.min(most);
        let h = (self.h * w / self.w).max(1);
        ([w, h], self.at(w, h))
    }

    /// 0..1 for a `w`×`h` picture.
    pub fn at(&self, w: usize, h: usize) -> Vec<f32> {
        if w > self.w || h > self.h {
            let whole: Vec<f32> = self.alpha.iter().map(|&a| a as f32 / 255.0).collect();
            return resize(&whole, self.w, self.h, w, h);
        }
        shrink(|i| self.alpha[i] as f32 / 255.0, self.w, self.h, w, h)
    }
}

/// A smaller `w`×`h` picture of an `mw`×`mh` one: the mean of what each pixel covers.
pub fn shrink(at: impl Fn(usize) -> f32 + Sync, mw: usize, mh: usize, w: usize, h: usize) -> Vec<f32> {
    let mut out = vec![0f32; w * h];
    let span = |i: usize, n: usize, m: usize| (i * m / n, ((i + 1) * m).div_ceil(n).min(m));
    par_chunks(&mut out, w.max(1), |y, row| {
        let (y0, y1) = span(y, h, mh);
        for (x, o) in row.iter_mut().enumerate() {
            let (x0, x1) = span(x, w, mw);
            let sum: f32 = (y0..y1).map(|y| (y * mw + x0..y * mw + x1).map(&at).sum::<f32>()).sum();
            *o = sum / ((x1 - x0) * (y1 - y0)) as f32;
        }
    });
    out
}

/// The largest (or smallest) value within `r` pixels, both ways. The time doesn't depend on `r`.
pub fn widen(k: &[f32], w: usize, h: usize, r: usize, out: bool) -> Vec<f32> {
    let pick = |a: f32, b: f32| if out { a.max(b) } else { a.min(b) };
    // One axis, turned on the way: twice gives both, the right way up again.
    let pass = |k: &[f32], w: usize, h: usize| {
        let mut rows = vec![0f32; w * h];
        let size = 2 * r + 1;
        par_chunks(&mut rows, w, |y, row| {
            let line = &k[y * w..][..w];
            let get = |i: usize| line[i.saturating_sub(r).min(w - 1)];
            let n = w + 2 * r;
            // The best so far from the left, and from the right, in blocks of `size`: any window is the end of one and the start of the next.
            let (mut left, mut right) = (vec![0f32; n], vec![0f32; n]);
            for i in 0..n {
                left[i] = if i % size == 0 { get(i) } else { pick(left[i - 1], get(i)) };
            }
            for i in (0..n).rev() {
                right[i] = if i + 1 == n || (i + 1) % size == 0 { get(i) } else { pick(right[i + 1], get(i)) };
            }
            row.iter_mut().enumerate().for_each(|(x, o)| *o = pick(right[x], left[x + 2 * r]));
        });
        let mut turned = vec![0f32; w * h];
        par_chunks(&mut turned, h, |x, col| col.iter_mut().enumerate().for_each(|(y, o)| *o = rows[y * w + x]));
        turned
    };
    if r == 0 || w == 0 || h == 0 { k.to_vec() } else { pass(&pass(k, w, h), h, w) }
}

/// Throw away edges no project (nor any of its backups) uses any more, a week after they were made: until then they may
/// belong to something not saved yet. If anything can't be read, all of them stay.
pub fn tidy(root: &Path) -> std::io::Result<usize> {
    let mut used = HashSet::new();
    let mut look = |file: &Path| -> std::io::Result<()> {
        let text = std::fs::read_to_string(file)?;
        used.extend(text.split('#').skip(1).filter_map(|s| s.get(..24)).filter(|s| is_name(s)).map(str::to_string));
        Ok(())
    };
    let queue = root.join("queue.json");
    if queue.exists() {
        look(&queue)?; // renders still waiting
    }
    for project in std::fs::read_dir(root)? {
        let dir = project?.path();
        if !dir.is_dir() || dir == folder() {
            continue;
        }
        let backups = dir.join("backups");
        let copies = if backups.exists() { std::fs::read_dir(backups)?.collect::<std::io::Result<Vec<_>>>()? } else { Vec::new() };
        for file in copies.iter().map(|c| c.path()).chain([dir.join("project.json")]) {
            if file.extension().is_some_and(|e| e == "json") && file.exists() {
                look(&file)?;
            }
        }
    }
    let mut gone = 0;
    for f in std::fs::read_dir(folder())? {
        let f = f?;
        let old = f.metadata()?.modified()?.elapsed().is_ok_and(|a| a.as_secs() > 7 * 24 * 3600);
        if old && f.file_name().to_str().is_some_and(|n| is_name(n) && !used.contains(n)) {
            std::fs::remove_file(f.path())?;
            gone += 1;
        }
    }
    Ok(gone)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A round thing with hair standing off it, over a busy background: the picture, how much of each pixel is the
    /// thing, and how sure the other model would be (it doesn't see the hair).
    pub(crate) fn hairy(w: usize, h: usize) -> (Vec<u8>, Vec<f32>, Vec<f32>) {
        let (cx, cy, r) = (w as f32 * 0.45, h as f32 * 0.55, h as f32 * 0.25);
        // Strands: points along a bent line, about as wide as a hair is at this size.
        let thin = h as f32 / 1080.0 * 0.8;
        let mut alpha = vec![0f32; w * h];
        for k in 0..260 {
            let (a, n) = (k as f32 / 260.0 * std::f32::consts::TAU, |s: u32| crate::comp::noise(k as u32, s, 7) - 0.5);
            let (long, bend) = (h as f32 * (0.012 + 0.012 * (n(1) + 0.5)), n(2) * 1.4);
            let steps = (long * 3.0) as usize;
            for s in 0..steps {
                let q = s as f32 / steps as f32;
                let (d, b) = (r - 2.0 + long * q, a + bend * q * long / r);
                let (x, y) = (cx + d * b.cos(), cy + d * b.sin());
                let wide = thin * (1.0 - 0.6 * q);
                for yy in (y - 3.0).max(0.0) as usize..((y + 4.0) as usize).min(h) {
                    for xx in (x - 3.0).max(0.0) as usize..((x + 4.0) as usize).min(w) {
                        let near = (wide + 0.5 - (xx as f32 + 0.5 - x).hypot(yy as f32 + 0.5 - y)).clamp(0.0, 1.0) * (2.0 * wide).min(1.0);
                        alpha[yy * w + xx] = alpha[yy * w + xx].max(near);
                    }
                }
            }
        }
        let mut px = vec![255u8; w * h * 4];
        for i in 0..w * h {
            let (x, y) = ((i % w) as f32 + 0.5, (i / w) as f32 + 0.5);
            alpha[i] = alpha[i].max((r - (x - cx).hypot(y - cy) + 0.5).clamp(0.0, 1.0));
            let n = crate::comp::noise(i as u32 % w as u32 / 9, i as u32 / w as u32 / 9, 3);
            let back = [22.0 + 20.0 * n, 54.0 + 10.0 * n, 80.0 + 60.0 * n];
            let hair = [70.0 + 20.0 * n, 42.0 + 10.0 * n, 26.0];
            (0..3).for_each(|c| px[i * 4 + c] = (hair[c] * alpha[i] + back[c] * (1.0 - alpha[i])) as u8);
        }
        let cell = |v: usize, n: usize| (v as f32 + 0.5) / N as f32 * n as f32;
        let sure = (0..N * N).map(|i| ((r - (cell(i % N, w) - cx).hypot(cell(i / N, h) - cy)) / h as f32 * 400.0).clamp(-10.0, 10.0)).collect();
        (px, alpha, sure)
    }

    /// Hair no brighter or darker than what's behind it, which the fast model's edges can't follow, at 1080p and 4K.
    #[test]
    fn single_hairs_are_found() {
        if !crate::smart::BEST.installed() {
            return eprintln!("the model isn't installed: skipped");
        }
        crate::mf::init_thread().unwrap();
        let edges = Edges::load(&crate::smart::BEST.dir().join("model.onnx")).unwrap();
        for (w, h) in [(1920, 1080), (3840, 2160)] {
            let (px, truth, sure) = hairy(w, h);
            let known = regions(&sure, w, h);
            let near: Vec<usize> = (0..w * h).filter(|&i| known[i] == UNKNOWN).collect();
            assert!((0..w * h).all(|i| known[i] == UNKNOWN || (known[i] as f32 / 255.0 - truth[i]).abs() < 0.01), "sure of something wrong");
            let off = |k: &[f32]| near.iter().map(|&i| (k[i] - truth[i]).abs()).sum::<f32>() / near.len() as f32 * 100.0;
            let luma = |i: usize| (0.2126 * px[i * 4] as f32 + 0.7152 * px[i * 4 + 1] as f32 + 0.0722 * px[i * 4 + 2] as f32) / 255.0;
            let mut mask = crate::smart::SmartMask { masks: [(0, crate::smart::pack(&sure))].into(), ..Default::default() };
            let fast = off(&mask.coverage(0, w, h, luma).unwrap());
            edges.find(&px, w, h, &regions(&sure, w, h), |_| None).unwrap();
            let t = std::time::Instant::now();
            let alpha = edges.find(&px, w, h, &regions(&sure, w, h), |_| None).unwrap();
            let took = t.elapsed();
            let name = keep(&alpha, w, h).unwrap();
            mask.masks.insert(0, format!("{}#{name}", mask.masks[&0]).into());
            let best = off(&mask.coverage(0, w, h, luma).unwrap());
            println!("{w}x{h}: off by {fast:.2}% (fast), {best:.2}% (best); {} squares in {took:?}, {} bytes", tiles(&known, w, h).len(), std::fs::metadata(place(&name)).unwrap().len());
            assert!(best < 2.5 && best < fast / 3.0, "{w}x{h}: {best} against {fast}");
        }
    }

    #[test]
    fn squares_cover_the_whole_outline() {
        for (w, h) in [(1920, 1080), (3840, 2160), (300, 200), (513, 700)] {
            let ring = |i: usize| (((i % w) as f32 - w as f32 * 0.4).hypot((i / w) as f32 - h as f32 * 0.6) - h as f32 * 0.35).abs() < 9.0;
            let known: Vec<u8> = (0..w * h).map(|i| if ring(i) || i == w * h - 1 { UNKNOWN } else { 0 }).collect();
            let found = tiles(&known, w, h);
            assert!((0..w * h).filter(|&i| known[i] == UNKNOWN).all(|i| found.iter().any(|&(x, y)| (x..x + TILE).contains(&(i % w)) && (y..y + TILE).contains(&(i / w)))));
            assert!(found.iter().all(|&(x, y)| x + TILE <= w.max(TILE) && y + TILE <= h.max(TILE)));
            assert!(found.len() <= w.div_ceil(TILE - SHARED) * h.div_ceil(TILE - SHARED), "{}", found.len());
        }
        assert!(tiles(&vec![0; 640 * 360], 640, 360).is_empty(), "nothing selected, nothing to do");
    }

    #[test]
    fn edges_are_kept_and_cleared_away() {
        let (w, h) = (640, 360);
        let alpha = |k: usize| (0..w * h).map(|i| ((i % w * k) / 7 % 256) as u8).collect::<Vec<u8>>();
        let (used, saved, spare) = (keep(&alpha(3), w, h).unwrap(), keep(&alpha(4), w, h).unwrap(), keep(&alpha(5), w, h).unwrap());
        let back = of(&format!("65536a#{used}")).unwrap().at(w, h);
        assert!(back.iter().zip(alpha(3)).all(|(b, a)| (b * 255.0 - a as f32).abs() <= 3.0));
        assert_eq!(back.iter().cloned().fold(0.0, f32::max), 1.0);
        assert_eq!(of(&format!("65536a#{used}")).unwrap().at(320, 90).len(), 320 * 90);
        assert_eq!(of(&format!("65536a#{used}")).unwrap().at(1280, 720).len(), 1280 * 720);
        assert!(of("65536a").is_none() && of("65536a#../../settings.json").is_none() && of("65536a#0123456789abcdef01234567").is_none());

        // Only what no project and no backup uses goes, and only once it's old.
        let root = std::env::temp_dir().join("rustcut-test").join("edges-library");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("p1").join("backups")).unwrap();
        std::fs::write(root.join("p1").join("project.json"), format!("{{\"masks\":{{\"0\":\"9a#{used}\"}}}}")).unwrap();
        std::fs::write(root.join("p1").join("backups").join("1.json"), format!("\"9a#{saved}\"")).unwrap();
        tidy(&root).unwrap();
        assert!(place(&spare).exists(), "it's new");
        for n in [&used, &saved, &spare] {
            let f = std::fs::File::options().write(true).open(place(n)).unwrap();
            f.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(8 * 24 * 3600)).unwrap();
        }
        tidy(&root).unwrap();
        assert_eq!([&used, &saved, &spare].map(|n| place(n).exists()), [true, true, false]);
    }

    #[test]
    fn widening_takes_the_largest_near_by() {
        let (w, h) = (37, 23);
        let k: Vec<f32> = (0..w * h).map(|i| crate::comp::noise(i as u32, 1, 2)).collect();
        for r in [0, 1, 4, 30] {
            for out in [true, false] {
                let slow = |i: usize| {
                    let near = |v: usize, n: usize| v.saturating_sub(r)..(v + r + 1).min(n);
                    near(i / w, h).flat_map(|y| near(i % w, w).map(move |x| (x, y))).map(|(x, y)| k[y * w + x]).fold(k[i], |a, b| if out { a.max(b) } else { a.min(b) })
                };
                assert_eq!(widen(&k, w, h, r, out), (0..w * h).map(slow).collect::<Vec<_>>());
            }
        }
    }
}
