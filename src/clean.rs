//! Taking the noise out of a clip's sound. It's done ahead of time, in the background, ten seconds of the file at a time;
//! each piece is kept on disk with the sound as it was beside the cleaned one, so the strength is only a mix of the two
//! (instant, and exactly in step) and any speed or direction works.
//!
//! The standard way is DeepFilterNet3 (Hendrik Schröter, MIT or Apache 2.0; ONNX by soniqo), built into the app and run
//! by Windows ML. The other is NVIDIA's Audio Effects SDK (`nvafx`).

use std::collections::{HashMap, HashSet, VecDeque};
use std::f32::consts::PI;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;

use serde::{Deserialize, Serialize};

use crate::audio::Reader;
use crate::decode::{Decoder, VideoOut};
use crate::mf::{self, RATE};
use crate::nvafx;
use crate::smart::{In, Net};
use crate::timeline::SEC;

/// What removes the noise.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default, Serialize, Deserialize)]
pub enum Engine {
    #[default]
    Standard,
    Nvidia,
}

/// Fill in the high tones a poor recording lacks (NVIDIA only).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default, Serialize, Deserialize)]
pub enum Detail {
    #[default]
    Off,
    /// It has nothing over 8 kHz: old recorders, video calls.
    Low,
    /// Nothing over 4 kHz: telephone.
    Phone,
}

/// Everything that needs the sound worked out again.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
pub struct How {
    pub engine: Engine,
    /// NVIDIA can also take the room's echo out, or only that; the standard way always removes noise.
    pub noise: bool,
    pub echo: bool,
    pub detail: Detail,
}

impl How {
    /// Anything to do at all?
    pub fn works(&self) -> bool {
        self.engine == Engine::Standard || self.noise || self.echo || self.detail != Detail::Off
    }
}

/// A clip's noise removal.
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
pub struct Clean {
    pub how: How,
    /// 0 leaves the sound alone, 1 leaves nothing of the noise.
    pub strength: f32,
}

impl Default for Clean {
    fn default() -> Self {
        Self { how: How { engine: Engine::Standard, noise: true, echo: false, detail: Detail::Off }, strength: 0.85 }
    }
}

/// Bytes of cleaned sound to keep from one start of the app to the next.
pub const KEEP: u64 = 10 << 30;

/// PCM frames in a piece.
const BLOCK: usize = 10 * RATE as usize;
/// Heard before a piece starts, for the network to get used to the sound.
const BEFORE: usize = 3 * RATE as usize;
/// And after it.
const AFTER: usize = RATE as usize / 10;
/// The next piece fades in over this much.
const JOIN: usize = RATE as usize / 100;
/// In a file name's hash: raise it when the same settings start to give another sound.
const VERSION: u32 = 2;

// ---- the network -------------------------------------------------------------------------------

type C = [f32; 2];

fn mul(a: C, b: C) -> C {
    [a[0] * b[0] - a[1] * b[1], a[0] * b[1] + a[1] * b[0]]
}

const N: usize = 960;
const HOP: usize = N / 2;
const BINS: usize = HOP + 1;
const BANDS: usize = 32;
/// The lowest bins (up to 4.8 kHz) get a filter over time each, not just a level.
const LOW: usize = 96;

/// Fourier transforms of 960 values.
struct Fft(Vec<C>);

impl Fft {
    fn new() -> Self {
        Self((0..N).map(|k| -2.0 * std::f64::consts::PI * k as f64 / N as f64).map(|a| [a.cos() as f32, a.sin() as f32]).collect())
    }

    fn run(&self, x: &[C], step: usize, out: &mut [C]) {
        let n = out.len();
        if n == 1 {
            out[0] = x[0];
            return;
        }
        let p = [5, 3, 2].into_iter().find(|p| n % p == 0).unwrap();
        let m = n / p;
        for r in 0..p {
            self.run(&x[r * step..], step * p, &mut out[r * m..(r + 1) * m]);
        }
        for k in 0..m {
            let t: [C; 5] = std::array::from_fn(|r| if r < p { mul(out[r * m + k], self.0[r * k * step]) } else { [0.0; 2] });
            for q in 0..p {
                out[q * m + k] = (1..p).fold(t[0], |a, r| {
                    let b = mul(t[r], self.0[r * q * (N / p) % N]);
                    [a[0] + b[0], a[1] + b[1]]
                });
            }
        }
    }
}

/// How many bins each band has: even steps on the ear's scale, two bins at least.
fn bands() -> [usize; BANDS] {
    let k = 24.7f64 * 9.265;
    let top = 9.265 * (24_000.0 / k).ln_1p();
    let (mut out, mut at, mut over) = ([0; BANDS], 0i64, 0i64);
    for (i, o) in out.iter_mut().enumerate() {
        let edge = (k * (top * (i + 1) as f64 / BANDS as f64 / 9.265).exp_m1() / 50.0).round() as i64;
        let size = edge - at - over;
        over = (2 - size).max(0);
        *o = size.max(2) as usize;
        at = edge;
    }
    out[BANDS - 1] += 1;
    let extra = out.iter().sum::<usize>() - BINS;
    out[BANDS - 1] -= extra;
    out
}

pub struct Standard {
    net: Net,
    fft: Fft,
    window: Vec<f32>,
    bands: [usize; BANDS],
}

impl Standard {
    fn load() -> windows::core::Result<Self> {
        use windows::AI::MachineLearning::{LearningModelDevice, LearningModelDeviceKind};
        // On the processor: it's as quick there, and a graphics card may be busy with the picture.
        let device = LearningModelDevice::Create(LearningModelDeviceKind::Cpu)?;
        Ok(Self {
            net: Net::new(include_bytes!("../assets/noise-removal.onnx"), &device, false)?,
            fft: Fft::new(),
            window: (0..N).map(|i| (PI / 2.0 * (PI * (i as f32 + 0.5) / N as f32).sin().powi(2)).sin()).collect(),
            bands: bands(),
        })
    }

    /// One channel (-1..1), cleaned, as long as it was.
    fn run(&self, x: &[f32]) -> windows::core::Result<Vec<f32>> {
        // Frame `t` covers the samples from (t - 1) * HOP on.
        let frames = x.len().div_ceil(HOP) + 1;
        let sample = |i: usize| i.checked_sub(HOP).and_then(|i| x.get(i)).copied().unwrap_or(0.0);
        let mut spec = vec![[0f32; 2]; frames * BINS];
        let (mut buf, mut out) = (vec![[0f32; 2]; N], vec![[0f32; 2]; N]);
        for (t, row) in spec.chunks_exact_mut(BINS).enumerate() {
            buf.iter_mut().enumerate().for_each(|(i, b)| *b = [sample(t * HOP + i) * self.window[i], 0.0]);
            self.fft.run(&buf, 1, &mut out);
            row.iter_mut().zip(&out).for_each(|(r, o)| *r = o.map(|v| v / N as f32));
        }

        // What the network looks at: each band's level and the low bins, both against their recent average.
        let (mut levels, mut low) = (vec![0f32; frames * BANDS], vec![0f32; 2 * frames * LOW]);
        let slope = |a: f32, b: f32, n: usize| move |i: usize| a + (b - a) * i as f32 / (n - 1) as f32;
        let mut mean: Vec<f32> = (0..BANDS).map(slope(-60.0, -90.0, BANDS)).collect();
        let mut size: Vec<f32> = (0..LOW).map(slope(0.001, 0.0001, LOW)).collect();
        const KEEP: f32 = 0.99;
        for (t, row) in spec.chunks_exact(BINS).enumerate() {
            let mut at = 0;
            for (b, &n) in self.bands.iter().enumerate() {
                let power = row[at..at + n].iter().map(|c| c[0] * c[0] + c[1] * c[1]).sum::<f32>() / n as f32;
                let db = 10.0 * (power + 1e-10).log10();
                mean[b] = db * (1.0 - KEEP) + mean[b] * KEEP;
                levels[t * BANDS + b] = (db - mean[b]) / 40.0;
                at += n;
            }
            for (k, c) in row[..LOW].iter().enumerate() {
                size[k] = c[0].hypot(c[1]) * (1.0 - KEEP) + size[k] * KEEP;
                for part in 0..2 {
                    low[(part * frames + t) * LOW + k] = c[part] / size[k].sqrt();
                }
            }
        }

        let f = frames as i64;
        let r = self.net.run(&[("feat_erb", In::Data(&[1, 1, f, BANDS as i64], &levels)), ("feat_spec", In::Data(&[1, 2, f, LOW as i64], &low))], &["erb_mask", "df_coefs"])?;
        let (mask, coefs) = (crate::smart::read(&r["erb_mask"])?, crate::smart::read(&r["df_coefs"])?);

        let mut wet = vec![0f32; (frames + 1) * HOP];
        for t in 0..frames {
            let row = &spec[t * BINS..(t + 1) * BINS];
            let mut at = 0;
            for (b, &n) in self.bands.iter().enumerate() {
                (at..at + n).for_each(|k| buf[k] = row[k].map(|v| v * mask[t * BANDS + b]));
                at += n;
            }
            // Five frames, two of them still to come, each with its own weight.
            for (k, o) in buf[..LOW].iter_mut().enumerate() {
                *o = (0..5).fold([0.0; 2], |a, n| {
                    let Some(s) = (t + n).checked_sub(2).and_then(|t| spec.get(t * BINS + k)) else { return a };
                    let i = ((n * frames + t) * LOW + k) * 2;
                    let v = mul(*s, [coefs[i], coefs[i + 1]]);
                    [a[0] + v[0], a[1] + v[1]]
                });
            }
            // Back to sound: the transform of the mirrored, conjugated spectrum is the inverse one.
            buf[0][1] = 0.0;
            buf[HOP][1] = 0.0;
            for k in 1..HOP {
                buf[N - k] = buf[k];
                buf[k][1] = -buf[k][1];
            }
            self.fft.run(&buf, 1, &mut out);
            for i in 0..N {
                wet[t * HOP + i] += out[i][0] * self.window[i];
            }
        }
        Ok(wet[HOP..HOP + x.len()].to_vec())
    }
}

// ---- pieces on disk ----------------------------------------------------------------------------

/// Where the pieces are kept (`RUSTCUT_CLEAN`: another folder).
pub fn dir() -> PathBuf {
    if cfg!(test) {
        return std::env::temp_dir().join("rustcut-test").join("clean");
    }
    if let Some(d) = std::env::var_os("RUSTCUT_CLEAN") {
        return d.into();
    }
    crate::project::app_dir("LOCALAPPDATA").join("clean sound")
}

/// Frames of [left, right, cleaned left, cleaned right].
type Piece = Arc<Vec<[i16; 4]>>;

#[derive(Default)]
struct State {
    /// Folder names by source and settings, and when the file was last looked at.
    keys: HashMap<(PathBuf, How), (String, Instant)>,
    /// Pieces on disk by folder name, read once.
    done: HashMap<String, HashSet<usize>>,
    /// The latest pieces used.
    loaded: VecDeque<((String, usize), Piece)>,
    failed: HashMap<String, String>,
    wants: Vec<Want>,
}

/// A stretch of a file that's needed: ticks.
#[derive(Clone, PartialEq, Debug)]
pub struct Want {
    pub path: PathBuf,
    pub how: How,
    pub from: i64,
    pub to: i64,
}

/// What tracks (from the timeline's start) need, what's at `playhead` first.
pub fn wants(tracks: &[Vec<crate::player::Seg>], playhead: i64) -> Vec<Want> {
    let mut v = Vec::new();
    for t in tracks {
        let mut start = 0;
        for s in t {
            let (at, len) = (start, s.src_out - s.src_in);
            start += len;
            let away = if (at..start).contains(&playhead) { 0 } else { (at - playhead).abs() };
            // Inside a compound clip there may be some too.
            if let Some(n) = s.path.as_deref().and_then(crate::nest::get) {
                v.extend(wants(&n.program.audio, 0).into_iter().map(|w| (away, w)));
            }
            let (Some(path), Some(clean)) = (&s.path, &s.clean) else { continue };
            if s.rate.speed == 0.0 || !clean.how.works() {
                continue;
            }
            let part = |a: i64, b: i64| {
                let (a, b) = (s.rate.file(s.src_in + a), s.rate.file(s.src_in + b));
                // A little around it, for sound at another speed.
                Want { path: path.clone(), how: clean.how, from: a.min(b) - SEC / 5, to: a.max(b) + SEC / 5 }
            };
            // From the playhead on, in steps, so it isn't another list every frame.
            let into = (playhead - at).clamp(0, len) / (5 * SEC) * (5 * SEC);
            if away == 0 && into > 0 {
                v.push((-1, part(into, len)));
            }
            v.push((away, part(0, len)));
        }
    }
    v.sort_by_key(|w| w.0);
    v.into_iter().map(|w| w.1).collect()
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
static WAKE: Condvar = Condvar::new();
/// Loaded engines; whoever makes a piece holds them.
static MAKER: Mutex<Maker> = Mutex::new(Maker { standard: None, nvidia: None, source: None });

fn with<T>(f: impl FnOnce(&mut State) -> T) -> T {
    f(STATE.lock().unwrap_or_else(|p| p.into_inner()).get_or_insert_default())
}

impl State {
    fn key(&mut self, path: &Path, how: How) -> String {
        let at = (path.to_path_buf(), how);
        if let Some((k, seen)) = self.keys.get(&at)
            && seen.elapsed().as_secs() < 2
        {
            return k.clone();
        }
        let meta = std::fs::metadata(path).ok();
        let when = meta.as_ref().and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_millis());
        let k = crate::smart::sha256(format!("{VERSION} {how:?} {:?} {when:?} {}", meta.map(|m| m.len()), path.display()).as_bytes())[..32].to_string();
        self.keys.insert(at, (k.clone(), Instant::now()));
        k
    }

    fn done(&mut self, key: &str) -> &mut HashSet<usize> {
        self.done.entry(key.to_string()).or_insert_with(|| {
            let files = std::fs::read_dir(dir().join(key)).into_iter().flatten().flatten();
            files.filter_map(|f| f.file_name().to_str()?.strip_suffix(".pcm")?.parse().ok()).collect()
        })
    }

    fn piece(&mut self, key: &str, i: usize) -> Option<Piece> {
        if let Some(at) = self.loaded.iter().position(|p| p.0.1 == i && p.0.0 == key) {
            let p = self.loaded.remove(at)?;
            self.loaded.push_back(p);
        } else {
            if !self.done(key).contains(&i) {
                return None;
            }
            let Some(data) = std::fs::read(dir().join(key).join(format!("{i}.pcm"))).ok().filter(|d| d.len() == (BLOCK + JOIN) * 8) else {
                self.done(key).remove(&i); // deleted or damaged: it's made again
                return None;
            };
            let v = data.chunks_exact(8).map(|b| std::array::from_fn(|c| i16::from_le_bytes([b[c * 2], b[c * 2 + 1]]))).collect();
            self.loaded.push_back(((key.to_string(), i), Arc::new(v)));
            if self.loaded.len() > 12 {
                self.loaded.pop_front();
            }
        }
        self.loaded.back().map(|p| p.1.clone())
    }
}

/// Which pieces a stretch needs.
fn pieces(from: i64, to: i64) -> std::ops::Range<usize> {
    let at = |t: i64| (t.max(0) * RATE / SEC) as usize;
    at(from) / BLOCK..if to > from { at(to - 1) / BLOCK + 1 } else { at(from) / BLOCK }
}

/// `n` cleaned frames of a file from PCM frame `from` on, or None while they aren't ready.
pub fn get(path: &Path, clean: &Clean, from: i64, n: usize) -> Option<Vec<[f32; 2]>> {
    if !clean.how.works() {
        return None;
    }
    with(|s| {
        let key = s.key(path, clean.how);
        let dry = (1.0 - clean.strength.clamp(0.0, 1.0)).powi(2); // half way is 12 dB less noise
        let mix = |v: [i16; 4]| std::array::from_fn(|c| v[c + 2] as f32 + (v[c] as f32 - v[c + 2] as f32) * dry);
        let mut out = Vec::with_capacity(n);
        while out.len() < n {
            let t = from + out.len() as i64;
            if t < 0 {
                out.push([0.0; 2]);
                continue;
            }
            let (i, at) = (t as usize / BLOCK, t as usize % BLOCK);
            let here = s.piece(&key, i)?;
            let take = (n - out.len()).min(BLOCK - at);
            let start = out.len();
            out.extend(here[at..at + take].iter().map(|v| mix(*v)));
            if at < JOIN && i > 0 && let Some(last) = s.piece(&key, i - 1) {
                for k in 0..take.min(JOIN - at) {
                    let (old, w): ([f32; 2], f32) = (mix(last[BLOCK + at + k]), (at + k) as f32 / JOIN as f32);
                    (0..2).for_each(|c| out[start + k][c] = old[c] + (out[start + k][c] - old[c]) * w);
                }
            }
        }
        Some(out)
    })
}

/// How much of a stretch is ready (0..1), or why it can't be.
pub fn progress(w: &Want) -> Result<f32, String> {
    with(|s| {
        let key = s.key(&w.path, w.how);
        if let Some(e) = s.failed.get(&key) {
            return Err(e.clone());
        }
        let (all, done) = (pieces(w.from, w.to), s.done(&key));
        Ok(all.clone().filter(|i| done.contains(i)).count() as f32 / all.len().max(1) as f32)
    })
}

/// Try what failed again.
pub fn retry() {
    with(|s| s.failed.clear());
    WAKE.notify_all();
}

/// Tell the background thread what's needed, the most urgent first.
pub fn want(wants: Vec<Want>, ctx: &eframe::egui::Context) {
    static THREAD: std::sync::Once = std::sync::Once::new();
    if wants.is_empty() && !THREAD.is_completed() {
        return;
    }
    let ctx = ctx.clone();
    THREAD.call_once(move || {
        std::thread::spawn(move || {
            let _ = mf::init_thread();
            loop {
                let mut g = STATE.lock().unwrap_or_else(|p| p.into_inner());
                let next = loop {
                    let s = g.get_or_insert_default();
                    let wants = s.wants.clone();
                    let next = wants.into_iter().find_map(|w| {
                        let key = s.key(&w.path, w.how);
                        if s.failed.contains_key(&key) {
                            return None;
                        }
                        let done = s.done(&key);
                        pieces(w.from, w.to).find(|i| !done.contains(i)).map(|i| (w, i))
                    });
                    match next {
                        Some(n) => break n,
                        None => g = WAKE.wait(g).unwrap_or_else(|p| p.into_inner()),
                    }
                };
                drop(g);
                let _ = make(&next.0.path, next.0.how, next.1);
                ctx.request_repaint();
            }
        });
    });
    with(|s| {
        if s.wants != wants {
            s.wants = wants;
            WAKE.notify_all();
        }
    });
}

/// Everything these need, now: a render can't go without. `stop` ends it early.
pub fn finish(wants: &[Want], stop: &std::sync::atomic::AtomicBool) -> Result<(), String> {
    for w in wants {
        for i in pieces(w.from, w.to) {
            if stop.load(std::sync::atomic::Ordering::Relaxed) {
                return Ok(());
            }
            make(&w.path, w.how, i)?;
        }
    }
    Ok(())
}

struct Maker {
    standard: Option<Standard>,
    nvidia: Option<nvafx::Rack>,
    /// The file last read.
    source: Option<(PathBuf, Decoder, Reader)>,
}
// SAFETY: only ever used by the thread that holds the lock, and every such thread is in the multithreaded apartment.
unsafe impl Send for Maker {}

/// Make piece `i` unless it's there.
fn make(path: &Path, how: How, i: usize) -> Result<(), String> {
    // A compound clip is cleaned as it sounds, so what's cleaned inside comes first. Before the lock: it takes that too.
    if let Some(n) = crate::nest::get(path) {
        if let Err(e) = finish(&wants(&n.program.audio, 0), &std::sync::atomic::AtomicBool::new(false)) {
            with(|s| {
                let key = s.key(path, how);
                s.failed.insert(key, e.clone()); // or it would be tried over and over
            });
            return Err(e);
        }
    }
    let mut m = MAKER.lock().unwrap_or_else(|p| p.into_inner());
    let key = with(|s| s.key(path, how));
    if with(|s| s.done(&key).contains(&i)) {
        return Ok(());
    }
    let r = m.piece(path, how, i).and_then(|data| {
        let folder = dir().join(&key);
        let (to, part) = (folder.join(format!("{i}.pcm")), folder.join(format!("{i}.part")));
        std::fs::create_dir_all(&folder).and_then(|_| std::fs::write(&part, data)).and_then(|_| std::fs::rename(&part, &to)).map_err(|e| format!("couldn't keep the cleaned sound: {e}"))
    });
    with(|s| match &r {
        Ok(()) => {
            s.done(&key).insert(i);
        }
        Err(e) => {
            s.failed.insert(key, e.clone());
        }
    });
    r
}

impl Maker {
    fn piece(&mut self, path: &Path, how: How, i: usize) -> Result<Vec<u8>, String> {
        if self.source.as_ref().is_none_or(|s| s.0 != path) {
            let d = Decoder::open(path, None, VideoOut::Off, true).map_err(|e| e.message())?;
            self.source = Some((path.to_path_buf(), d, Reader::default()));
        }
        let (_, d, reader) = self.source.as_mut().unwrap();
        let before = BEFORE.min(i * BLOCK);
        let pcm = reader.get(d, (i * BLOCK - before) as i64, before + BLOCK + AFTER);
        let channel = |c: usize| pcm.iter().map(|f| f[c] / 32768.0).collect::<Vec<f32>>();
        let (left, right) = (channel(0), channel(1));
        let mut run = |x: &[f32]| -> Result<Vec<f32>, String> {
            match how.engine {
                _ if x.iter().all(|v| *v == 0.0) => Ok(x.to_vec()),
                Engine::Standard => {
                    if self.standard.is_none() {
                        self.standard = Some(Standard::load().map_err(|e| e.message())?);
                    }
                    self.standard.as_ref().unwrap().run(x).map_err(|e| e.message())
                }
                Engine::Nvidia => self.nvidia.get_or_insert_default().run(how, x),
            }
        };
        let l = run(&left)?;
        let r = if left == right { l.clone() } else { run(&right)? };
        let whole = |v: f32| (v * 32768.0).round() as i16; // the cast saturates
        Ok((before..before + BLOCK + JOIN).flat_map(|t| [pcm[t][0] as i16, pcm[t][1] as i16, whole(l[t]), whole(r[t])]).flat_map(i16::to_le_bytes).collect())
    }
}

/// Bytes of cleaned sound on disk.
pub fn disk_use() -> u64 {
    folders().iter().map(|f| f.1).sum()
}

/// Each folder of pieces with its size and when it was last added to, the oldest first.
fn folders() -> Vec<(PathBuf, u64, std::time::SystemTime)> {
    let mut v: Vec<_> = (std::fs::read_dir(dir()).into_iter().flatten().flatten())
        .filter(|f| f.file_name().to_str().is_some_and(|n| n.len() == 32 && n.bytes().all(|b| b.is_ascii_hexdigit())))
        .map(|f| {
            let size = std::fs::read_dir(f.path()).into_iter().flatten().flatten().filter_map(|p| p.metadata().ok()).map(|m| m.len()).sum();
            (f.path(), size, f.metadata().and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH))
        })
        .collect();
    v.sort_by_key(|f| f.2);
    v
}

/// Delete the oldest pieces until at most `keep` bytes are left; they're made again when needed.
pub fn trim(keep: u64) {
    let all = folders();
    let mut left: u64 = all.iter().map(|f| f.1).sum();
    for (folder, size, _) in all {
        if left <= keep {
            break;
        }
        let _ = std::fs::remove_dir_all(folder);
        left -= size;
    }
    with(|s| {
        s.done.clear();
        s.loaded.clear();
    });
    WAKE.notify_all();
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// How far `x` is from `clean` in dB, whatever its level (SI-SDR).
    fn likeness(x: &[f32], clean: &[f32]) -> f32 {
        let dot = |a: &[f32], b: &[f32]| a.iter().zip(b).map(|(a, b)| *a as f64 * *b as f64).sum::<f64>();
        let k = dot(x, clean) / dot(clean, clean);
        let target = k * k * dot(clean, clean);
        let rest: f64 = x.iter().zip(clean).map(|(a, b)| (*a as f64 - k * *b as f64).powi(2)).sum();
        (10.0 * (target / rest).log10()) as f32
    }

    /// A voice reading a text (Windows' own), 48 kHz; None where Windows has none.
    pub fn voice() -> Option<Vec<f32>> {
        static ONE: Mutex<()> = Mutex::new(());
        let _one = ONE.lock().unwrap_or_else(|p| p.into_inner());
        let file = std::env::temp_dir().join("rustcut-test").join("voice.wav");
        std::fs::create_dir_all(file.parent()?).ok()?;
        if !file.is_file() {
            let say = "Add-Type -AssemblyName System.Speech; $s = New-Object System.Speech.Synthesis.SpeechSynthesizer; $s.SetOutputToWaveFile($env:VOICE, (New-Object System.Speech.AudioFormat.SpeechAudioFormatInfo(48000, 'Sixteen', 'Mono'))); $s.Speak('The quick brown fox jumps over the lazy dog. She sells sea shells by the sea shore, and this is a test of how well a voice survives when the noise behind it is taken away. Five, six, seven, eight. We walked along the river until the evening light had faded.'); $s.Dispose()";
            std::process::Command::new("powershell").args(["-NoProfile", "-Command", say]).env("VOICE", &file).output().ok()?;
        }
        let wav = std::fs::read(file).ok().filter(|w| w.len() > 500_000)?;
        Some(wav[44..].chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0).collect())
    }

    /// Hiss and rumble with a hum in it.
    pub fn noise(n: usize, level: f32) -> Vec<f32> {
        let (mut seed, mut low) = (1u32, 0.0);
        (0..n)
            .map(|i| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                let white = seed as f32 / u32::MAX as f32 - 0.5;
                low += (white - low) * 0.05;
                level * (white * 0.3 + low * 2.0 + 0.2 * (i as f32 * 2.0 * PI * 120.0 / 48_000.0).sin())
            })
            .collect()
    }

    pub fn write_wav(path: &Path, left: &[f32], right: &[f32]) {
        let n = left.len() as u32 * 4;
        let mut w = [b"RIFF".as_slice(), &(36 + n).to_le_bytes(), b"WAVEfmt ", &16u32.to_le_bytes(), &1u16.to_le_bytes(), &2u16.to_le_bytes(), &48_000u32.to_le_bytes(), &192_000u32.to_le_bytes(), &4u16.to_le_bytes(), &16u16.to_le_bytes(), b"data", &n.to_le_bytes()].concat();
        w.extend(left.iter().zip(right).flat_map(|(l, r)| [*l, *r]).flat_map(|v| ((v * 32768.0) as i16).to_le_bytes()));
        std::fs::write(path, w).unwrap();
    }

    fn rms(v: &[f32]) -> f32 {
        20.0 * (v.iter().map(|v| v * v).sum::<f32>() / v.len() as f32).sqrt().max(1e-9).log10()
    }

    #[test]
    fn transforms_and_bands_are_right() {
        let mut x = vec![[0f32; 2]; N];
        x.iter_mut().zip(noise(N, 1.0)).for_each(|(x, n)| *x = [n, 0.3 * n * n]);
        let mut out = x.clone();
        Fft::new().run(&x, 1, &mut out);
        for k in [0, 1, 7, 240, 481, 959] {
            let want = x.iter().enumerate().fold([0f64; 2], |a, (n, v)| {
                let (s, c) = (-2.0 * std::f64::consts::PI * (n * k % N) as f64 / N as f64).sin_cos();
                [a[0] + v[0] as f64 * c - v[1] as f64 * s, a[1] + v[0] as f64 * s + v[1] as f64 * c]
            });
            assert!((0..2).all(|i| (want[i] - out[k][i] as f64).abs() < 1e-3), "{k}: {want:?} {:?}", out[k]);
        }
        let b = bands();
        assert_eq!((b.iter().sum::<usize>(), b[0], b[BANDS - 1] > b[BANDS - 2]), (BINS, 2, true));
    }

    #[test]
    fn noise_goes_and_the_voice_stays() {
        let Some(voice) = voice() else { return };
        mf::init_thread().unwrap();
        let s = Standard::load().unwrap();
        for (level, better) in [(0.1, 5.0), (0.3, 8.0)] {
            let noise = noise(voice.len(), level);
            let mixed: Vec<f32> = voice.iter().zip(&noise).map(|(a, b)| a + b).collect();
            let t = Instant::now();
            let out = s.run(&mixed).unwrap();
            let (before, after) = (likeness(&mixed, &voice), likeness(&out, &voice));
            println!("{} s in {:?}: {before:.1} dB -> {after:.1} dB", voice.len() / 48_000, t.elapsed());
            assert_eq!(out.len(), mixed.len());
            assert!(after > before + better, "{before} -> {after}");
            let alone = s.run(&noise).unwrap();
            assert!(rms(&alone[96_000..]) < rms(&noise[96_000..]) - 25.0, "{} -> {}", rms(&noise[96_000..]), rms(&alone[96_000..]));
        }
        let same = s.run(&voice).unwrap();
        assert!(likeness(&same, &voice) > 25.0, "a clean voice is left alone: {}", likeness(&same, &voice));
    }

    /// Pieces made one by one, in any order, join into what one go gives; the strength mixes; other speeds and
    /// renders use them.
    #[test]
    fn pieces_join_and_mix() {
        let Some(voice) = voice() else { return };
        mf::init_thread().unwrap();
        let path = std::env::temp_dir().join("rustcut-test").join("noisy.wav");
        let noise = noise(voice.len(), 0.15);
        let left: Vec<f32> = voice.iter().zip(&noise).map(|(a, b)| a + b).collect();
        write_wav(&path, &left, &noise);
        let how = Clean::default().how;
        let folder = dir().join(with(|s| s.key(&path, how)));
        let _ = std::fs::remove_dir_all(&folder);
        with(|s| s.done.remove(folder.file_name().unwrap().to_str().unwrap()));

        let full = Clean { how, strength: 1.0 };
        let all = Want { path: path.clone(), how, from: 0, to: voice.len() as i64 * SEC / RATE };
        assert_eq!((progress(&all), get(&path, &full, 0, 100)), (Ok(0.0), None));
        make(&path, how, 1).unwrap();
        assert_eq!((progress(&all), get(&path, &full, BLOCK as i64 - 50, 100)), (Ok(0.5), None));
        finish(&[all.clone()], &false.into()).unwrap();
        assert_eq!(progress(&all), Ok(1.0));

        let read = |c: &Clean, from: i64, n: usize| get(&path, c, from, n).unwrap();
        let whole = read(&full, 0, voice.len());
        let once = Standard::load().unwrap().run(&left).unwrap();
        let ours: Vec<f32> = whole.iter().map(|v| v[0] / 32768.0).collect();
        assert!(likeness(&ours, &once) > 30.0, "{}", likeness(&ours, &once));
        // No step where they meet: neighbours there differ no more than they do elsewhere.
        let jump = |i: usize| (whole[i][0] - whole[i - 1][0]).abs();
        let usual = (BLOCK - 4000..BLOCK - 1000).map(jump).fold(0.0, f32::max);
        assert!((BLOCK - 5..BLOCK + JOIN + 5).all(|i| jump(i) <= usual * 1.5 + 30.0));
        let right: Vec<f32> = whole.iter().map(|v| v[1] / 32768.0).collect();
        assert!(rms(&right[96_000..]) < rms(&noise[96_000..]) - 25.0, "each side by itself");

        // Strength: none is the sound as it was, half is 12 dB less noise.
        let none = read(&Clean { how, strength: 0.0 }, 1000, 5000);
        assert!(none.iter().zip(&left[1000..]).all(|(a, b)| (a[0] - b * 32768.0).abs() <= 1.5));
        let half: Vec<f32> = read(&Clean { how, strength: 0.5 }, 96_000, 96_000).iter().map(|v| v[1] / 32768.0).collect();
        let less = rms(&noise[96_000..192_000]) - rms(&half);
        assert!((less - 12.0).abs() < 1.5, "{less}");
        assert!(read(&full, -10, 20)[..10].iter().all(|v| *v == [0.0; 2]));

        // What plays and renders is the cleaned sound, at any speed.
        let seg = |clean, speed| crate::player::Seg { path: Some(path.clone()), src_out: 4 * SEC, clean, rate: crate::timeline::Rate { speed, from: if speed < 0.0 { 8 * SEC } else { 2 * SEC }, ..Default::default() }, ..Default::default() };
        let heard = |clean, speed| {
            let pcm = crate::audio::mix(&mut [crate::audio::Source::new(vec![seg(clean, speed)], 0)], &mut Vec::new(), 4 * RATE as usize);
            rms(&pcm.chunks_exact(4).map(|f| i16::from_le_bytes([f[2], f[3]]) as f32 / 32768.0).collect::<Vec<_>>())
        };
        for speed in [1.0, 0.5, -1.0] {
            let (dry, wet) = (heard(None, speed), heard(Some(full), speed));
            assert!(wet < dry - 20.0, "speed {speed}: {dry} -> {wet}");
        }
        let _ = std::fs::remove_dir_all(folder);
    }

    /// The same with NVIDIA's effects, where they're installed.
    #[test]
    fn nvidia_effects_work() {
        let Some(voice) = voice().filter(|_| nvafx::installed()) else { return };
        let mut rack = nvafx::Rack::default();
        let noise = noise(voice.len(), 0.2);
        let mixed: Vec<f32> = voice.iter().zip(&noise).map(|(a, b)| a + b).collect();
        let how = |noise, echo, detail| How { engine: Engine::Nvidia, noise, echo, detail };
        let out = rack.run(how(true, false, Detail::Off), &mixed).unwrap();
        println!("{} -> {}", likeness(&mixed, &voice), likeness(&out, &voice));
        // It takes out more than the built-in model and changes the voice more, so its waveform is less alike.
        assert!(likeness(&out, &voice) > likeness(&mixed, &voice) + 1.5);
        assert!(rms(&rack.run(how(true, false, Detail::Off), &noise).unwrap()[96_000..]) < rms(&noise) - 40.0);
        // Every mode, one after the other in the same rack, on a recording cut with complete silence: in step with the
        // original all the way, or mixing the two would sound hollow.
        let mut cut = voice.clone();
        [0..20_000, 100_000..180_000, 300_000..303_000].into_iter().for_each(|r| cut[r].fill(0.0));
        for how in [how(true, false, Detail::Off), how(false, true, Detail::Off), how(true, true, Detail::Off), how(true, false, Detail::Low), how(true, true, Detail::Phone), how(false, false, Detail::Low), how(false, false, Detail::Phone)] {
            let out = rack.run(how, &cut).unwrap();
            assert!(out.len() == cut.len() && (rms(&out) - rms(&cut)).abs() < 3.0, "{how:?}: {} -> {}", rms(&cut), rms(&out));
            for part in [48_000..90_000, 400_000..448_000] {
                let fit = |l: i64| part.clone().step_by(3).map(|i| (out[(i as i64 + l) as usize] * cut[i]) as f64).sum::<f64>();
                let late = (-1000..=1000).max_by(|a, b| fit(*a).total_cmp(&fit(*b))).unwrap();
                assert!(late.abs() <= 2, "{how:?}: {late} samples late");
            }
        }
    }
}
