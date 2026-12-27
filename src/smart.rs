//! Smart Mask: picks out a person or thing from a few strokes and follows it through a clip.
//! The model is SAM 2.1 (Meta, Apache 2.0) with its video memory, run by the AI runtime that comes with Windows
//! (Windows ML), on the graphics card where possible: Tiny, or Large with fine edges (`matte.rs`). Nothing leaves the
//! computer.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use windows::AI::MachineLearning::*;
use windows::Storage::Streams::{DataWriter, InMemoryRandomAccessStream, RandomAccessStreamReference};
use windows::Win32::Foundation::E_FAIL;
use windows::core::{Error, HSTRING, IInspectable, Interface, Result};

use crate::comp::{Img, smoothstep};
use crate::timeline::SEC;

/// Masks are `N`×`N` whatever the picture's shape, as the model makes them.
pub const N: usize = 256;
/// The model's picture size.
const SIDE: usize = 1024;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Stroke {
    /// Source time of the frame it was drawn on.
    pub t: i64,
    /// 0..1 of the picture.
    pub points: Vec<[f32; 2]>,
    /// Part of the object, or not.
    pub add: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SmartMask {
    pub strokes: Vec<Stroke>,
    /// The object's outline by source time (see `pack`), with `#` and the name of its fine edges if it has any (`matte.rs`).
    pub masks: BTreeMap<i64, Arc<str>>,
    /// Follow the picture's own edges, 0..1.
    pub refine: f32,
    /// Outwards or (negative) inwards, in picture heights.
    pub grow: f32,
    /// Blur, in pixels at 1080p.
    pub soft: f32,
    pub invert: bool,
}

impl Default for SmartMask {
    fn default() -> Self {
        Self { strokes: Vec::new(), masks: BTreeMap::new(), refine: 1.0, grow: 0.0, soft: 0.0, invert: false }
    }
}

/// The model's certainty (-7..7: outside .. inside) as text: runs of a letter, a = -7 .. o = 7.
pub fn pack(logits: &[f32]) -> Arc<str> {
    let mut s = String::new();
    let level = |v: &f32| (v.clamp(-7.0, 7.0) + 7.0).round() as u8;
    for run in logits.chunk_by(|a, b| level(a) == level(b)) {
        if run.len() > 1 {
            s += &run.len().to_string();
        }
        s.push((b'a' + level(&run[0])) as char);
    }
    s.into()
}

pub fn unpack(s: &str) -> Vec<f32> {
    let (mut out, mut n) = (Vec::with_capacity(N * N), 0usize);
    for c in s.split('#').next().unwrap_or_default().bytes() {
        match c {
            b'0'..=b'9' => n = (n * 10 + (c - b'0') as usize).min(N * N),
            b'a'..=b'o' => {
                let run = n.max(1).min(N * N - out.len());
                out.extend(std::iter::repeat_n((c - b'a') as f32 - 7.0, run));
                n = 0;
            }
            _ => {}
        }
    }
    out.resize(N * N, -7.0);
    out
}

impl SmartMask {
    /// The mask of the frame at `t`; frames not tracked yet use the nearest one.
    pub fn at(&self, t: i64) -> Option<&Arc<str>> {
        let before = self.masks.range(..=t + SEC / 1000).next_back();
        let after = self.masks.range(t..).next();
        match (before, after) {
            (Some(b), Some(a)) => Some(if t - b.0 <= a.0 - t { b.1 } else { a.1 }),
            (b, a) => b.or(a).map(|m| m.1),
        }
    }

    /// How much of each pixel of a `w`×`h` picture is selected; None selects everything (nothing picked yet).
    /// `luma` is the picture's brightness by pixel index.
    pub fn coverage(&self, t: i64, w: usize, h: usize, luma: impl Fn(usize) -> f32 + Sync) -> Option<Vec<f32>> {
        // Where the model isn't sure its answer is speckled, cell by cell: even that out.
        let mask = self.at(t)?;
        let mut m = box_mean(&unpack(mask), N, N, 1);
        if self.grow != 0.0 {
            let r = self.grow.abs() * N as f32;
            m = spread(&spread(&m, r * h as f32 / w.max(1) as f32, 1, self.grow > 0.0), r, N, self.grow > 0.0);
        }
        let mut k = resize(&m, N, N, w, h);
        crate::comp::par_chunks(&mut k, w.max(1), |_, row| row.iter_mut().for_each(|v| *v = smoothstep(-1.5, 1.5, *v)));
        if self.refine > 0.0 {
            let fine = match crate::matte::of(mask) {
                Some(f) => crate::matte::widen(&f.at(w, h), w, h, (self.grow.abs() * h as f32).round() as usize, self.grow > 0.0),
                None => guided(&k, w, h, &luma),
            };
            k.iter_mut().zip(fine).for_each(|(a, b)| *a += (b - *a) * self.refine);
        }
        if self.soft > 0.0 {
            let r = (self.soft * h as f32 / 1080.0).round() as usize;
            let img = crate::comp::blur(&Img { w, h, px: k.iter().map(|&v| [v; 4]).collect() }, r, r);
            k = img.px.iter().map(|p| p[3]).collect();
        }
        if self.invert {
            k.iter_mut().for_each(|v| *v = 1.0 - *v);
        }
        Some(k)
    }

    /// Points to ask the model with for the strokes on the frame lasting `span`: (x, y in the model's pixels, add).
    pub fn points(&self, span: (i64, i64)) -> Vec<([f32; 2], bool)> {
        const PER: usize = 4;
        let mut all: Vec<_> = self
            .strokes
            .iter()
            .filter(|s| (span.0..span.1).contains(&s.t))
            .flat_map(|s| {
                let n = s.points.len().min(PER);
                (0..n).map(move |i| (s.points[if n < 2 { 0 } else { i * (s.points.len() - 1) / (n - 1) }].map(|v| v.clamp(0.0, 1.0) * SIDE as f32), s.add))
            })
            .collect();
        all.drain(..all.len().saturating_sub(24)); // the latest say the most
        all
    }

    /// Before a correction on a frame that was tracked: points well inside what's selected there, so the model
    /// changes that selection instead of starting a new one.
    pub fn anchor(&mut self, t: i64) {
        let Some(m) = self.masks.get(&t).filter(|_| self.strokes.iter().all(|s| s.t != t)).map(|m| unpack(m)) else { return };
        // Distance to the outline, by repeatedly peeling cells (city-block).
        let mut d: Vec<i32> = m.iter().map(|v| if *v > 0.0 { N as i32 } else { 0 }).collect();
        for y in 0..N {
            for x in 0..N {
                let near = [(x > 0).then(|| d[y * N + x - 1]), (y > 0).then(|| d[(y - 1) * N + x])].map(|v| v.unwrap_or(0) + 1);
                d[y * N + x] = d[y * N + x].min(near[0]).min(near[1]);
            }
        }
        for i in (0..N * N).rev() {
            let near = [if i % N < N - 1 { d[i + 1] } else { 0 }, if i + N < N * N { d[i + N] } else { 0 }];
            d[i] = d[i].min(near[0] + 1).min(near[1] + 1);
        }
        for _ in 0..3 {
            let Some((i, &r)) = d.iter().enumerate().max_by_key(|v| v.1).filter(|v| *v.1 > 1) else { break };
            let (x, y) = ((i % N) as i32, (i / N) as i32);
            self.strokes.push(Stroke { t, points: vec![[(x as f32 + 0.5) / N as f32, (y as f32 + 0.5) / N as f32]], add: true });
            d.iter_mut().enumerate().filter(|(j, _)| ((j % N) as i32 - x).abs() + ((j / N) as i32 - y).abs() <= r).for_each(|(_, v)| *v = 0);
        }
    }
}

/// Bilinear resize of a grid, sampled at pixel centres.
pub fn resize(m: &[f32], mw: usize, mh: usize, w: usize, h: usize) -> Vec<f32> {
    let mut out = vec![0.0; w * h];
    let at = |i: usize, n: usize, m: usize| {
        let p = ((i as f32 + 0.5) * m as f32 / n as f32 - 0.5).clamp(0.0, (m - 1) as f32);
        (p as usize, (p as usize + 1).min(m - 1), p.fract())
    };
    let xs: Vec<_> = (0..w).map(|x| at(x, w, mw)).collect();
    crate::comp::par_chunks(&mut out, w, |y, row| {
        let (y0, y1, fy) = at(y, h, mh);
        for (o, &(x0, x1, fx)) in row.iter_mut().zip(&xs) {
            let line = |y: usize| m[y * mw + x0] + (m[y * mw + x1] - m[y * mw + x0]) * fx;
            *o = line(y0) + (line(y1) - line(y0)) * fy;
        }
    });
    out
}

/// The largest (or smallest) value within `r` cells along one axis (`step` 1: rows, N: columns).
pub fn spread(m: &[f32], r: f32, step: usize, out: bool) -> Vec<f32> {
    let (whole, part) = (r as isize, r.fract());
    let pick = |a: f32, b: f32| if out { a.max(b) } else { a.min(b) };
    (0..N * N)
        .map(|i| {
            let p = if step == 1 { i % N } else { i / N } as isize;
            let get = |k: isize| m[(i as isize + ((p + k).clamp(0, N as isize - 1) - p) * step as isize) as usize];
            let near = (-whole..=whole).map(get).reduce(pick).unwrap_or(m[i]);
            near + (pick(near, pick(get(-whole - 1), get(whole + 1))) - near) * part
        })
        .collect()
}

/// A guided filter: the mask reshaped to follow edges in the picture's brightness. Worked out small, applied in full.
fn guided(k: &[f32], w: usize, h: usize, luma: &(impl Fn(usize) -> f32 + Sync)) -> Vec<f32> {
    let step = (h / 270).max(1);
    let (sw, sh) = (w.div_ceil(step), h.div_ceil(step));
    let small = |f: &(dyn Fn(usize) -> f32 + Sync)| {
        let mut v = vec![0.0f32; sw * sh];
        crate::comp::par_chunks(&mut v, sw, |y, row| {
            for (x, o) in row.iter_mut().enumerate() {
                let (mut sum, mut n) = (0.0, 0.0);
                for yy in (y * step..(y + 1) * step).filter(|v| *v < h) {
                    for xx in (x * step..(x + 1) * step).filter(|v| *v < w) {
                        sum += f(yy * w + xx);
                        n += 1.0;
                    }
                }
                *o = sum / n;
            }
        });
        v
    };
    let (i, p) = (small(luma), small(&|j| k[j]));
    let r = (sh / 45).max(1);
    let mean = |v: &[f32]| box_mean(v, sw, sh, r);
    let by = |a: &[f32], b: &[f32]| a.iter().zip(b).map(|(a, b)| a * b).collect::<Vec<f32>>();
    let (mi, mp, mip, mii) = (mean(&i), mean(&p), mean(&by(&i, &p)), mean(&by(&i, &i)));
    let a: Vec<f32> = (0..i.len()).map(|j| (mip[j] - mi[j] * mp[j]) / (mii[j] - mi[j] * mi[j] + 4e-4)).collect();
    let b: Vec<f32> = (0..i.len()).map(|j| mp[j] - a[j] * mi[j]).collect();
    let (a, b) = (resize(&mean(&a), sw, sh, w, h), resize(&mean(&b), sw, sh, w, h));
    let mut out = vec![0.0; w * h];
    crate::comp::par_chunks(&mut out, w, |y, row| {
        for (x, o) in row.iter_mut().enumerate() {
            let j = y * w + x;
            // Averaging leaves a haze on both sides of the outline: stretch it away.
            *o = smoothstep(0.15, 0.85, a[j] * luma(j) + b[j]);
        }
    });
    out
}

pub fn box_mean(v: &[f32], w: usize, h: usize, r: usize) -> Vec<f32> {
    // A summed table; f64 keeps it exact enough.
    let mut s = vec![0f64; (w + 1) * (h + 1)];
    for y in 0..h {
        let mut line = 0.0;
        for x in 0..w {
            line += v[y * w + x] as f64;
            s[(y + 1) * (w + 1) + x + 1] = s[y * (w + 1) + x + 1] + line;
        }
    }
    let at = |x: usize, y: usize| s[y * (w + 1) + x];
    (0..w * h)
        .map(|i| {
            let (x, y) = (i % w, i / w);
            let (x0, x1, y0, y1) = (x.saturating_sub(r), (x + r + 1).min(w), y.saturating_sub(r), (y + r + 1).min(h));
            ((at(x1, y1) - at(x0, y1) - at(x1, y0) + at(x0, y0)) / ((x1 - x0) * (y1 - y0)) as f64) as f32
        })
        .collect()
}

// ---- the model ---------------------------------------------------------------------------------

/// One of the models to choose from.
pub struct Kit {
    folder: &'static str,
    /// Where each file comes from, its size and SHA-256. Pinned to one version, so what arrives is what was tested.
    files: &'static [(&'static str, &'static str, u64, &'static str)],
    /// How many earlier frames it compares each frame with. They were made for 7, but follow as well with 4, in half the time.
    frames: usize,
    /// Its files are in full precision: half of it is faster on a graphics card.
    whole: bool,
    /// How far its download is (0..1), or why that stopped.
    state: Mutex<Option<std::result::Result<f32, String>>>,
}

pub static FAST: Kit = Kit { folder: "sam2.1-tiny-video", files: &TINY, frames: 4, whole: true, state: Mutex::new(None) };
/// Follows better, and finds fine edges (`matte.rs`).
pub static BEST: Kit = Kit { folder: "sam2.1-large-video", files: &LARGE, frames: 4, whole: false, state: Mutex::new(None) };
/// Not for masks: Whisper, which writes down what's said (`speech.rs`).
pub static SPEECH: Kit = Kit { folder: "whisper-large-v3-turbo", files: &WHISPER, frames: 0, whole: false, state: Mutex::new(None) };

/// Makes pictures bigger (`enhance.rs`): Real-ESRGAN as AMD publishes it.
pub static UPSCALE: Kit = Kit { folder: "real-esrgan-amd", files: &ESRGAN, frames: 0, whole: true, state: Mutex::new(None) };
/// Makes the pictures between two frames (`enhance.rs`).
pub static RIFE: Kit = Kit { folder: "rife-4.25-lite", files: &RIFE_LITE, frames: 0, whole: true, state: Mutex::new(None) };
/// All of them.
pub static KITS: [&Kit; 5] = [&FAST, &BEST, &SPEECH, &UPSCALE, &RIFE];

const ESRGAN: [(&str, &str, u64, &str); 1] = [("amd/ryzenai-realesrgan/resolve/f95c7333e670897b866a22a62ba4ba3193495c31", "onnx-models/realesrgan_nchw_512x512_fp32.onnx", 7_495_660, "a062784c494e29d3c6787e2196979baeb3a8f4dc26405d19c46fc1c2bd0746c7")];
const RIFE_LITE: [(&str, &str, u64, &str); 1] = [("t9749/rife-4.25-lite-onnx/resolve/8d1488a82e19fd2f2ca5b3ee1d1bfacd6787b9df", "rife_v425lite.onnx", 22_677_513, "702802d0862ab78f2d72133c6bc3768e7e89b81756f7cd51d1055a2fe3d06577")];
const WHISPER: [(&str, &str, u64, &str); 1] = [("ggerganov/whisper.cpp/resolve/5359861c739e955e79d9a303bcbc70fb988958b1", "ggml-large-v3-turbo-q5_0.bin", 574_041_195, "394221709cd5ad1f40c46e6031ca61bce88931e6e088c188294c6d5a55ffa7e2")];
const TINY: [(&str, &str, u64, &str); 6] = [
    (TINY_AT, "onnx/vision_encoder.onnx", 134_335_567, "aa7a8542942f042e235a993a1ab0ccf5f049918500577802a7f10ec1b39bb873"),
    (TINY_AT, "onnx/mask_decoder.onnx", 17_794_355, "0461896de3db00936fe1643506f129d71cb6d5d2ae15754811756b7ea1b070c6"),
    (TINY_AT, "onnx/memory_attention.onnx", 32_259_165, "791e648ce8f5ef91ad00ba06e83066ff261ae5a645f0b042b4f46a89fd054baf"),
    (TINY_AT, "onnx/memory_encoder.onnx", 5_616_496, "580d246c109de88838f600ba7c1c0d03d1fe267f7641b06f8c88c5f0dc5834cd"),
    (TINY_AT, "onnx/pointer_tpos.onnx", 67_289, "7e71df1d75dba09bc18dd4ae745c2a2cceebdd14d84eadea2fe65d0205f101fc"),
    (TINY_AT, "constants.json", 9_922, "172edc70e892aab0aef6caedf97b8e4091fbf6c5d26dac5fd9ea69d093d927d3"),
];
const TINY_AT: &str = "square-zero-labs/sam2.1-tiny-video-onnx/resolve/3b2984dd865f6e9d2cc6aed0be6a5a5c2eb352ce";
const LARGE: [(&str, &str, u64, &str); 7] = [
    (LARGE_AT, "onnx/vision_encoder.onnx", 447_430_045, "7e085aa57b605b73a264be74d8ca4772c30b07af914e3f146b05ad69c6f7aafe"),
    (LARGE_AT, "onnx/mask_decoder.onnx", 8_910_364, "8e1d95f38f1f7e6227a0e9bf0fa32effd592bd93c039203631d0c75e5112d97d"),
    (LARGE_AT, "onnx/memory_attention.onnx", 16_175_204, "bf1a708c2ee94f5a2177933a2559f568a3f760e8a18abe392fd7ebca346b4727"),
    (LARGE_AT, "onnx/memory_encoder.onnx", 2_807_886, "c809462a85e2354437e705a70bbb5a74f9194e28db7443dd69f68b8ae4f4047d"),
    (LARGE_AT, "onnx/pointer_tpos.onnx", 34_228, "d32d040ad52cc4507b2978af8c151869179e3195759801267b59443b1ac9dcf5"),
    (LARGE_AT, "constants.json", 9_752, "87e2c0e431cc3390eadf20e9d5d454037d5355f7e771ba493cd5c2dfc7516fbb"),
    ("Xenova/vitmatte-small-composition-1k/resolve/6bc1297f6140f055a227b6d2cfe8c093281f35d2", "onnx/model.onnx", 103_885_865, "bf28d2e0be2c073286e88d60ad649d7123da2749a2d99133fd1098d5887e0225"),
];
const LARGE_AT: &str = "diffusionstudio/sam2.1-large-video-onnx-fp16/resolve/98dbd222d9b3f75d15fe63a5c2a22b0b0029eea1";

impl Kit {
    pub fn of(best: bool) -> &'static Kit {
        if best { &BEST } else { &FAST }
    }

    /// Where its files live (`RUSTCUT_MODEL`: the fast one's folder, the others beside it).
    pub fn dir(&self) -> PathBuf {
        let fast = std::env::var_os("RUSTCUT_MODEL").map_or_else(|| crate::project::app_dir("LOCALAPPDATA").join("models").join(FAST.folder), PathBuf::from);
        if self.folder == FAST.folder { fast } else { fast.with_file_name(self.folder) }
    }

    fn place(&self, file: &str) -> PathBuf {
        self.dir().join(file.rsplit('/').next().unwrap())
    }

    pub fn installed(&self) -> bool {
        self.files.iter().all(|f| std::fs::metadata(self.place(f.1)).is_ok_and(|m| m.len() == f.2))
    }

    pub fn size(&self) -> u64 {
        self.files.iter().map(|f| f.2).sum()
    }

    /// How far its download is (0..1), or why that stopped.
    pub fn download(&self) -> &Mutex<Option<std::result::Result<f32, String>>> {
        &self.state
    }

    /// The name of its first file, in `dir`.
    pub fn main_file(&self) -> &'static str {
        self.files[0].1.rsplit('/').next().unwrap()
    }
}

pub fn sha256(data: &[u8]) -> String {
    use windows::Win32::Security::Cryptography::{BCRYPT_SHA256_ALG_HANDLE, BCryptHash};
    let mut h = [0u8; 32];
    let _ = unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, data, &mut h) };
    h.iter().map(|b| format!("{b:02x}")).collect()
}

/// Download `url` to `to`, going on from what's there already; `report` gets the bytes so far. False: it didn't all come.
pub fn fetch(url: &str, to: &std::path::Path, stop: &AtomicBool, report: impl Fn(u64)) -> std::io::Result<bool> {
    use std::os::windows::process::CommandExt;
    // curl comes with Windows.
    let mut curl = std::process::Command::new("curl.exe").args(["-sfL", "-C", "-", "-o"]).arg(to).arg(url).creation_flags(0x0800_0000).spawn()?;
    loop {
        if let Some(s) = curl.try_wait()? {
            return Ok(s.success());
        }
        if stop.load(Ordering::Relaxed) {
            curl.kill()?;
            curl.wait()?;
            return Ok(false);
        }
        report(std::fs::metadata(to).map_or(0, |m| m.len()));
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
}

/// Stops the downloads of models, as the app closes.
pub static CANCEL: AtomicBool = AtomicBool::new(false);

/// Fetch a model's files (only ever because the user pressed the button). Runs until done.
pub fn download(kit: &Kit) {
    let set = |v| *kit.download().lock().unwrap() = v;
    set(Some(Ok(0.0)));
    let total = kit.size();
    let mut before = 0;
    let mut one = |&(source, file, size, hash): &(&str, &str, u64, &str)| -> std::io::Result<()> {
        let (to, part) = (kit.place(file), kit.place(file).with_extension("part"));
        if !std::fs::read(&to).is_ok_and(|d| sha256(&d) == hash) {
            std::fs::create_dir_all(kit.dir())?;
            match std::fs::remove_file(&part) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e), // something is still writing it
                _ => {}
            }
            let ok = fetch(&format!("https://huggingface.co/{source}/{file}"), &part, &CANCEL, |here| set(Some(Ok((before + here) as f32 / total as f32))))?;
            let good = ok && sha256(&std::fs::read(&part)?) == hash;
            if !good {
                let _ = std::fs::remove_file(&part);
                return Err(std::io::Error::other(if ok { "a file arrived damaged, try again" } else { "the download stopped; check the internet connection" }));
            }
            std::fs::rename(&part, &to)?;
        }
        before += size;
        Ok(())
    };
    let r = kit.files.iter().try_for_each(&mut one);
    set(r.err().map(|e| Err(e.to_string())));
}

/// A loaded network, and whether it works in half precision (its numbers go in and out as f32 either way).
pub struct Net(LearningModelSession, bool);
pub type Outputs = Result<HashMap<&'static str, IInspectable>>;

pub enum In<'a> {
    /// Another network's output, still on the graphics card.
    Of(&'a IInspectable),
    Data(&'a [i64], &'a [f32]),
    Labels(&'a [i32]),
}

impl Net {
    fn load(kit: &Kit, name: &str, device: &LearningModelDevice, half: bool) -> Result<Self> {
        let damaged = || Error::new(E_FAIL, format!("{name} is damaged"));
        let mut file = std::fs::read(kit.dir().join(name)).map_err(|e| Error::new(E_FAIL, e.to_string()))?;
        if name.contains("attention") && kit.frames < 7 {
            crate::onnx::shorten(&mut file, kit.frames as u64).ok_or_else(damaged)?;
        }
        if half {
            file = crate::onnx::to_half(&file).ok_or_else(damaged)?;
        }
        Self::new(&file, device, half)
    }

    /// From an ONNX file's bytes; `half`: they are in half precision.
    pub fn new(file: &[u8], device: &LearningModelDevice, half: bool) -> Result<Self> {
        Self::sized(file, device, half, &[])
    }

    /// The same for a network that takes any size, made for just one: much faster on a graphics card.
    pub fn sized(file: &[u8], device: &LearningModelDevice, half: bool, sizes: &[(&str, u32)]) -> Result<Self> {
        let stream = InMemoryRandomAccessStream::new()?;
        let writer = DataWriter::CreateDataWriter(&stream)?;
        writer.WriteBytes(file)?;
        writer.StoreAsync()?.join()?;
        writer.DetachStream()?;
        let model = LearningModel::LoadFromStream(&RandomAccessStreamReference::CreateFromStream(&stream)?)?;
        let set = LearningModelSessionOptions::new()?;
        sizes.iter().try_for_each(|(name, n)| set.OverrideNamedDimension(&HSTRING::from(*name), *n))?;
        Ok(Self(LearningModelSession::CreateFromModelOnDeviceWithSessionOptions(&model, device, &set)?, half))
    }

    pub fn run(&self, inputs: &[(&str, In)], outputs: &[&'static str]) -> Outputs {
        let b = LearningModelBinding::CreateFromSession(&self.0)?;
        for (name, v) in inputs {
            let v: IInspectable = match v {
                In::Of(v) => (*v).clone(),
                In::Data(shape, v) if self.1 => TensorFloat16Bit::CreateFromShapeArrayAndDataArray(shape, v)?.cast()?,
                In::Data(shape, v) => TensorFloat::CreateFromShapeArrayAndDataArray(shape, v)?.cast()?,
                In::Labels(v) => TensorInt32Bit::CreateFromShapeArrayAndDataArray(&[1, 1, v.len() as i64], v)?.cast()?,
            };
            b.Bind(&HSTRING::from(*name), &v)?;
        }
        let r = self.0.Evaluate(&b, &HSTRING::new())?.Outputs()?;
        outputs.iter().map(|n| Ok((*n, r.Lookup(&HSTRING::from(*n))?))).collect()
    }
}

pub fn read(t: &IInspectable) -> Result<Vec<f32>> {
    let view = match t.cast::<TensorFloat>() {
        Ok(t) => t.GetAsVectorView()?,
        Err(_) => t.cast::<TensorFloat16Bit>()?.GetAsVectorView()?,
    };
    let mut v = vec![0f32; view.Size()? as usize];
    view.GetMany(0, &mut v)?;
    Ok(v)
}

/// [1, 256, 64, 64] as the [4096, 1, 256] the memory works on.
fn tokens(v: &[f32]) -> Vec<f32> {
    let mut out = vec![0.0; v.len()];
    crate::comp::par_chunks(&mut out, 256, |i, row| row.iter_mut().enumerate().for_each(|(c, o)| *o = v[c * 4096 + i]));
    out
}

/// The part of the model that looks at a picture. It can work on the next one while `Tracker::next` is busy.
pub struct Eyes(Net);

/// What `Eyes` made of a picture, on the graphics card.
pub struct Seen(HashMap<&'static str, IInspectable>);
// SAFETY: Windows ML's tensors are agile objects: any thread of the multithreaded apartment may use them, and every one here is.
unsafe impl Send for Seen {}

impl Eyes {
    /// `picture`: from `picture()`.
    pub fn see(&self, picture: &[f32]) -> Result<Seen> {
        self.0.run(&[("pixel_values", In::Data(&[1, 3, SIDE as i64, SIDE as i64], picture))], &["feats0", "feats1", "feats2", "feats2_no_mem", "vision_pos_embed"]).map(Seen)
    }
}

pub struct Model {
    decoder: Net,
    remember: Net,
    recall: Net,
    when: Net,
    /// The picture's position encoding (always the same), once known.
    places: Option<Vec<f32>>,
    /// Position encodings by age: 7 rows of 64.
    ages: Vec<f32>,
    frames: usize,
}

/// A model that's loaded, and what finds its fine edges.
pub struct Loaded {
    pub best: bool,
    pub eyes: Eyes,
    pub model: Model,
    pub edges: Option<crate::matte::Edges>,
}

impl Loaded {
    pub fn load(best: bool) -> Result<Self> {
        let kit = Kit::of(best);
        let (eyes, model) = Model::load(kit)?;
        Ok(Self { best, eyes, model, edges: best.then(|| crate::matte::Edges::load(&kit.place("model.onnx"))).transpose()? })
    }
}

/// The loaded model, kept for the next stroke. shortcut: it holds graphics memory until the app closes, drop it
/// after a while if that gets in the way.
pub static MODEL: Mutex<Option<Loaded>> = Mutex::new(None);

impl Model {
    fn load(kit: &Kit) -> Result<(Eyes, Self)> {
        let json = std::fs::read(kit.dir().join("constants.json")).map_err(|e| Error::new(E_FAIL, e.to_string()))?;
        let json: serde_json::Value = serde_json::from_slice(&json).map_err(|e| Error::new(E_FAIL, e.to_string()))?;
        let ages: Vec<f32> = json["memory_temporal_positional_encoding"].as_array().into_iter().flatten().flat_map(|r| r.as_array().into_iter().flatten()).filter_map(|v| v.as_f64()).map(|v| v as f32).collect();
        if ages.len() != 7 * 64 {
            return Err(Error::new(E_FAIL, "the model's settings file is damaged"));
        }
        let cpu = LearningModelDevice::Create(LearningModelDeviceKind::Cpu)?;
        // Half precision is much faster on a graphics card; processors have no use for it.
        let load = |device: &LearningModelDevice, half: bool| -> Result<[Net; 4]> {
            let net = |name| Net::load(kit, name, device, half);
            Ok([net("vision_encoder.onnx")?, net("mask_decoder.onnx")?, net("memory_encoder.onnx")?, net("memory_attention.onnx")?])
        };
        let gpu = LearningModelDevice::Create(LearningModelDeviceKind::DirectXHighPerformance).and_then(|d| load(&d, kit.whole));
        let [encoder, decoder, remember, recall] = gpu.or_else(|_| load(&cpu, false))?;
        Ok((Eyes(encoder), Self { decoder, remember, recall, when: Net::load(kit, "pointer_tpos.onnx", &cpu, false)?, places: None, ages, frames: kit.frames }))
    }
}

struct Memory {
    index: i64,
    tokens: Vec<f32>,
    places: Vec<f32>,
    /// What the object looked like, in the model's words.
    pointer: Vec<f32>,
}

/// Follows one object through frames handed over in order (forwards or backwards).
#[derive(Default)]
pub struct Tracker {
    /// With the Best model.
    pub best: bool,
    /// Frames with strokes, then the latest others.
    drawn: Vec<Memory>,
    recent: VecDeque<Memory>,
    index: i64,
}

impl Tracker {
    /// Start again from another frame. What the strokes picked out stays known; the frames just seen don't matter there.
    pub fn restart(&mut self) {
        self.recent.clear();
    }

    pub fn knows_something(&self) -> bool {
        !self.drawn.is_empty()
    }

    /// The object on the next frame, as packed certainty. `points`: strokes on this frame (needed on the first).
    pub fn next(&mut self, m: &mut Model, seen: Seen, points: &[([f32; 2], bool)]) -> Result<Arc<str>> {
        self.find(m, seen, points, true)
    }

    /// `keep`: remember it for the frames that follow.
    pub fn find(&mut self, m: &mut Model, Seen(seen): Seen, points: &[([f32; 2], bool)], keep: bool) -> Result<Arc<str>> {
        if m.places.is_none() {
            m.places = Some(tokens(&read(&seen["vision_pos_embed"])?));
        }
        let feats = if self.drawn.is_empty() { seen["feats2_no_mem"].clone() } else { self.recall(m, &seen["feats2"])? };

        let (mut at, mut labels): (Vec<f32>, Vec<i32>) = (points.iter().flat_map(|p| p.0).collect(), points.iter().map(|p| p.1 as i32).collect());
        if points.is_empty() {
            (at, labels) = (vec![0.0; 2], vec![-1]);
        }
        let n = labels.len() as i64;
        let found = m.decoder.run(
            &[("feats0", In::Of(&seen["feats0"])), ("feats1", In::Of(&seen["feats1"])), ("feats2_cond", In::Of(&feats)), ("input_points", In::Data(&[1, 1, n, 2], &at)), ("input_labels", In::Labels(&labels))],
            &["low_res_mask", "high_res_mask", "object_score_logits", "object_pointer"],
        )?;
        if !keep {
            return Ok(pack(&read(&found["low_res_mask"])?));
        }
        let score = read(&found["object_score_logits"])?;
        let drawn = !points.is_empty();
        let kept = m.remember.run(
            &[("feats2", In::Of(&seen["feats2"])), ("high_res_mask", In::Of(&found["high_res_mask"])), ("object_score_logits", In::Data(&[1, 1], &score)), ("binarize", In::Data(&[], &[drawn as i32 as f32]))],
            &["memory_tokens", "memory_pos"],
        )?;
        let memory = Memory { index: self.index, tokens: read(&kept["memory_tokens"])?, places: read(&kept["memory_pos"])?, pointer: read(&found["object_pointer"])? };
        self.index += 1;
        if drawn {
            self.drawn.push(memory);
        } else {
            self.recent.push_front(memory);
            self.recent.truncate(15);
        }
        Ok(pack(&read(&found["low_res_mask"])?))
    }

    /// This frame's features, informed by the frames before it.
    fn recall(&self, m: &mut Model, feats: &IInspectable) -> Result<IInspectable> {
        // The last two frames with strokes, and the latest others.
        let drawn = &self.drawn[self.drawn.len().saturating_sub(2)..];
        let recent: Vec<&Memory> = self.recent.iter().filter(|r| self.index - r.index <= 6).take(m.frames - drawn.len()).collect();
        let mut frames: Vec<(&Memory, usize)> = drawn.iter().map(|d| (d, 6)).chain(recent.into_iter().rev().map(|r| (r, (self.index - r.index) as usize - 1))).collect();
        while frames.len() < m.frames {
            frames.push(*frames.last().unwrap());
        }
        let all = m.frames * 4096 + 64;
        let (mut memory, mut places) = (Vec::with_capacity(all * 64), Vec::with_capacity(all * 64));
        for (f, age) in frames {
            memory.extend_from_slice(&f.tokens);
            let row = &m.ages[age * 64..][..64];
            places.extend(f.places.chunks_exact(64).flat_map(|p| p.iter().zip(row).map(|(a, b)| a + b)));
        }
        // And up to 16 summaries of what the object looked like, four tokens each.
        let mut looks: Vec<&Memory> = self.drawn.iter().rev().take(4).chain(&self.recent).take(16).collect();
        while looks.len() < 16 {
            looks.push(looks[looks.len() - 1]);
        }
        let ages: Vec<f32> = looks.iter().map(|l| (self.index - l.index).min(15) as f32 / 15.0).collect();
        let when = read(&m.when.run(&[("normalized_diffs", In::Data(&[16], &ages))], &["pointer_pos"])?["pointer_pos"])?;
        for (l, p) in looks.iter().zip(when.chunks_exact(64)) {
            memory.extend_from_slice(&l.pointer);
            (0..4).for_each(|_| places.extend_from_slice(p));
        }
        let size = [all as i64, 1, 64];
        let mut r = m.recall.run(
            &[
                ("current_vision_features", In::Data(&[4096, 1, 256], &tokens(&read(feats)?))),
                ("current_vision_position_embeddings", In::Data(&[4096, 1, 256], m.places.as_ref().unwrap())),
                ("memory", In::Data(&size, &memory)),
                ("memory_pos", In::Data(&size, &places)),
            ],
            &["conditioned_feats"],
        )?;
        Ok(r.remove("conditioned_feats").unwrap())
    }
}

/// A picture as the model wants it: squeezed to a square, colours normalised, one plane per channel.
pub fn picture(rgba: &[u8], w: usize, h: usize) -> Vec<f32> {
    let mut out = Vec::with_capacity(3 * SIDE * SIDE);
    for (c, (mean, std)) in [(0.485, 0.229), (0.456, 0.224), (0.406, 0.225)].into_iter().enumerate() {
        let level: Vec<f32> = (0..256).map(|v| (v as f32 / 255.0 - mean) / std).collect();
        let mut plane = vec![0.0; w * h];
        crate::comp::par_chunks(&mut plane, w.max(1), |y, row| row.iter_mut().zip(rgba[y * w * 4..].chunks_exact(4)).for_each(|(o, p)| *o = level[p[c] as usize]));
        // Large pictures are averaged, or fine patterns turn into noise.
        out.extend(if w > SIDE && h > SIDE { crate::matte::shrink(|i| plane[i], w, h, SIDE, SIDE) } else { resize(&plane, w, h, SIDE, SIDE) });
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// `scene` as a video, 30 fps.
    pub(crate) fn clip(path: &std::path::Path, w: usize, h: usize, frames: usize) {
        use crate::mf;
        mf::init_thread().unwrap();
        let set = mf::EncodeSettings { width: w as u32, height: h as u32, fps: (30, 1), bitrate: 12_000_000, ..Default::default() };
        let enc = mf::Encoder::create(path, None, &set).unwrap();
        for f in 0..frames {
            let nv12 = crate::comp::rgba_to_nv12(&scene(w, h, f).0, w, h);
            enc.write(enc.video, &mf::sample_from_bytes(&nv12).unwrap(), f as i64 * SEC / 30, SEC / 30).unwrap();
        }
        enc.finish().unwrap();
    }

    #[test]
    fn masks_pack_grow_soften_and_invert() {
        // A 64-cell square in the middle.
        let m: Vec<f32> = (0..N * N).map(|i| if (96..160).contains(&(i % N)) && (96..160).contains(&(i / N)) { 9.0 } else { -20.0 }).collect();
        let text = pack(&m);
        assert!(text.len() < 1000, "{}", text.len());
        assert_eq!(unpack(&text), m.iter().map(|v| v.clamp(-7.0, 7.0)).collect::<Vec<_>>());
        assert_eq!(unpack("damaged 99999999999999o").len(), N * N);
        assert_eq!(unpack("2o#abcdef0123456789abcdef01")[..4], [7.0, 7.0, -7.0, -7.0], "the name of its fine edges is no part of it");
        let s = SmartMask { refine: 0.0, masks: [(0, text.clone()), (100 * SEC, pack(&[-9.0; N * N]))].into(), ..Default::default() };
        let area = |s: &SmartMask, t| s.coverage(t, 512, 256, |i| (i % 2) as f32).unwrap().iter().sum::<f32>() / (512.0 * 256.0);
        assert!((area(&s, SEC) - 0.0625).abs() < 0.002, "{}", area(&s, SEC));
        assert_eq!(area(&s, 99 * SEC), 0.0, "the nearest frame's");
        // Grown by a tenth of the height each way: as many pixels sideways as up.
        let big = area(&SmartMask { grow: 0.05, ..s.clone() }, 0);
        assert!((big - 0.35 * 0.3).abs() < 0.004, "{big}");
        assert!(area(&SmartMask { grow: -0.05, ..s.clone() }, 0) < 0.04);
        assert!((area(&SmartMask { invert: true, soft: 20.0, ..s.clone() }, 0) - 0.9375).abs() < 0.004);
        let fine = area(&SmartMask { refine: 1.0, ..s.clone() }, 0);
        assert!((fine - 0.0625).abs() < 0.01, "{fine}");
        assert!(SmartMask::default().coverage(0, 8, 8, |_| 0.0).is_none());
        // A correction keeps what's selected: points inside it are added first.
        let mut c = s;
        c.anchor(0);
        assert!(c.strokes.len() == 3 && c.strokes.iter().all(|s| s.add && s.points[0].iter().all(|v| (0.375..0.625).contains(v))), "{:?}", c.strokes);
    }

    /// A scene with a known answer: a striped ball crossing a busy background. Returns the picture and its centre.
    pub(crate) fn scene(w: usize, h: usize, f: usize) -> (Vec<u8>, [f32; 2], f32) {
        let (cx, cy, r) = (w as f32 * (0.25 + 0.012 * f as f32), h as f32 * (0.5 + 0.1 * (f as f32 * 0.3).sin()), h as f32 * 0.16);
        let mut v = Vec::with_capacity(w * h * 4);
        for y in 0..h {
            for x in 0..w {
                let (dx, dy) = (x as f32 - cx, y as f32 - cy);
                let p = if dx * dx + dy * dy < r * r {
                    let shade = 1.0 - ((dx + r * 0.4).hypot(dy + r * 0.4) / r) * 0.45;
                    if (dy / r * 4.0).rem_euclid(2.0) < 1.0 { [230.0 * shade, 60.0 * shade, 40.0 * shade] } else { [240.0 * shade, 230.0 * shade, 220.0 * shade] }
                } else {
                    let n = crate::comp::noise(x as u32 / 12, y as u32 / 12, 3) * 25.0;
                    [70.0 + n, 110.0 + n + y as f32 * 0.08, 80.0 + n]
                };
                v.extend(p.map(|c| c as u8));
                v.push(255);
            }
        }
        (v, [cx, cy], r)
    }

    pub(crate) fn overlap(k: &[f32], w: usize, c: [f32; 2], r: f32) -> f32 {
        let (mut both, mut any) = (0.0, 0.0);
        for (i, k) in k.iter().enumerate() {
            let inside = ((i % w) as f32 - c[0]).hypot((i / w) as f32 - c[1]) < r;
            both += (inside && *k > 0.5) as i32 as f32;
            any += (inside || *k > 0.5) as i32 as f32;
        }
        both / any
    }

    #[test]
    fn model_follows_an_object() {
        if !FAST.installed() {
            return eprintln!("the model isn't installed: skipped");
        }
        crate::mf::init_thread().unwrap();
        let t = std::time::Instant::now();
        let (eyes, mut m) = Model::load(&FAST).unwrap_or_else(|e| panic!("{} {:?}", e.message(), e.code()));
        println!("loaded in {:.1} s", t.elapsed().as_secs_f32());
        let (w, h) = (960, 540);
        let mut tracker = Tracker::default();
        let mut worst = 1.0f32;
        for f in 0..12 {
            let (px, c, r) = scene(w, h, f);
            let t = std::time::Instant::now();
            let points: Vec<_> = if f == 0 { [-0.7, 0.0, 0.7].map(|d| ([c[0] / w as f32 * 1024.0, (c[1] + d * r) / h as f32 * 1024.0], true)).into() } else { vec![] };
            let mask = eyes.see(&picture(&px, w, h)).and_then(|seen| tracker.next(&mut m, seen, &points)).unwrap_or_else(|e| panic!("frame {f}: {} {:?}", e.message(), e.code()));
            let took = t.elapsed().as_millis();
            let s = SmartMask { masks: [(0, mask.clone())].into(), refine: 0.0, ..Default::default() };
            let k = s.coverage(0, w, h, |_| 0.0).unwrap();
            let iou = overlap(&k, w, c, r);
            if f == 11 {
                let fine = SmartMask { refine: 1.0, ..s.clone() }.coverage(0, w, h, |i| px[i * 4 + 1] as f32 / 255.0).unwrap();
                let mut out = format!("P6 {} {h} 255\n", w * 2).into_bytes();
                for y in 0..h {
                    for k in [&k, &fine] {
                        (0..w).for_each(|x| (0..3).for_each(|c| out.push((px[(y * w + x) * 4 + c] as f32 * (0.15 + 0.85 * k[y * w + x])) as u8)));
                    }
                }
                std::fs::write(std::env::temp_dir().join("rustcut-test").join("smart.ppm"), out).unwrap();
            }
            println!("frame {f}: overlap {iou:.3}, {took} ms, {} bytes", mask.len());
            worst = worst.min(iou);
        }
        assert!(worst > 0.9, "{worst}");
    }

    /// Somebody walking past a busy background, 80 % of the picture high: the picture and how much of each pixel is them.
    /// `pan`: how far the camera moves a frame, in pixels.
    pub(crate) fn walker(w: usize, h: usize, f: usize, pan: f32) -> (Vec<u8>, Vec<f32>) {
        let (hh, k) = (h as f32, f as f32 * 0.21);
        let at = |x: f32, y: f32| [w as f32 * 0.3 + hh * (0.004 * f as f32 + x), hh * (0.1 + 0.008 * (k * 2.0).sin().abs() + y)];
        let limb = |from: [f32; 2], a: f32, l: f32| [from[0] + a.sin() * l, from[1] + a.cos() * l];
        let mut parts = vec![([0.0, 0.07], [0.0, 0.075], 0.055), ([0.0, 0.13], [0.0, 0.17], 0.025), ([0.0, 0.21], [0.0, 0.4], 0.07)];
        for side in [0.0, std::f32::consts::PI] {
            let (leg, arm) = (0.45 * (k + side).sin(), 0.6 * (k + side + 2.6).sin());
            let (hip, shoulder) = ([0.0, 0.42], [0.0, 0.19]);
            let (knee, elbow) = (limb(hip, leg, 0.19), limb(shoulder, arm, 0.14));
            let (foot, hand) = (limb(knee, leg - 0.3 * (1.0 + (k + side).cos()), 0.19), limb(elbow, arm + 0.4, 0.13));
            parts.extend([(hip, knee, 0.042), (knee, foot, 0.028), (foot, [foot[0] + 0.045, foot[1]], 0.02), (shoulder, elbow, 0.025), (elbow, hand, 0.02)]);
        }
        let parts: Vec<_> = parts.into_iter().map(|(a, b, r)| (at(a[0], a[1]), at(b[0], b[1]), r * hh)).collect();
        let mut both = vec![[0f32; 4]; w * h];
        crate::comp::par_chunks(&mut both, w, |y, row| {
            for (x, o) in row.iter_mut().enumerate() {
                let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                let (d, i) = parts.iter().enumerate().fold((f32::MAX, 0), |best, (i, (a, b, r))| {
                    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
                    let q = (((px - a[0]) * dx + (py - a[1]) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
                    let d = (px - a[0] - dx * q).hypot(py - a[1] - dy * q) - r;
                    if d < best.0 { (d, i) } else { best }
                });
                // The outline isn't smooth: cloth and hair.
                let rough = (crate::comp::noise((px - parts[0].0[0] + 5000.0) as u32 / 3, (py - parts[0].0[1] + 5000.0) as u32 / 3, 9) - 0.5) * hh * 0.006;
                let alpha = (0.5 - (d + rough) / 1.5).clamp(0.0, 1.0);
                let far = (px + pan * f as f32) as u32;
                let n = crate::comp::noise(far / 7, y as u32 / 7, 3) * 60.0 + crate::comp::noise(far / 40, y as u32 / 40, 4) * 50.0;
                let cloth = [[196.0, 150.0, 120.0], [196.0, 150.0, 120.0], [40.0, 60.0, 130.0]].get(i).copied().unwrap_or([60.0, 45.0, 50.0 + 6.0 * i as f32]);
                let light = 0.8 + 0.4 * crate::comp::noise((px - parts[0].0[0] + 5000.0) as u32 / 25, (py - parts[0].0[1] + 5000.0) as u32 / 25, 6);
                for c in 0..3 {
                    o[c] = cloth[c] * light * alpha + ([60.0, 80.0, 65.0][c] + n) * (1.0 - alpha);
                }
                o[3] = alpha;
            }
        });
        (both.iter().flat_map(|p| [p[0] as u8, p[1] as u8, p[2] as u8, 255]).collect(), both.iter().map(|p| p[3]).collect())
    }

    /// Fetches what's missing in `RUSTCUT_MODEL` from the internet, so it only runs when asked.
    #[test]
    #[ignore]
    fn download_fills_in_missing_files() {
        assert!(std::env::var_os("RUSTCUT_MODEL").is_some());
        for kit in [&FAST, &BEST] {
            download(kit);
            assert_eq!(*kit.download().lock().unwrap(), None);
            assert!(kit.installed() && kit.files.iter().all(|f| sha256(&std::fs::read(kit.place(f.1)).unwrap()) == f.3));
        }
    }
}
