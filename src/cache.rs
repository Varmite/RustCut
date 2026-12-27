//! Render cache: finished frames (decoded, composited and graded) kept in RAM, so heavy parts of the
//! timeline play in real time. Smart mode caches every clip with a composition or grade by itself;
//! any clip can also be flagged by hand. Least recently used frames go first when the RAM limit is hit.
//! A background thread fills the cache while nothing is playing. Frames are packed (`pack`), and it never takes the last of the
//! computer's memory, whatever the limit.

use std::collections::{BTreeMap, HashMap};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex};

use eframe::egui;
use serde::{Deserialize, Serialize};

use crate::comp::{self, Comp};
use crate::grade::Grade;
use crate::decode::{Decoder, VIDEO, VideoOut};
use crate::mf::{self, Gpu};
use crate::pack::Packed;
use crate::player::{Frame, Layer, PREVIEW_WIDTH, Reels, Seg};
use crate::timeline::SEC;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum Mode {
    Off,
    /// Clips with a composition or grade, plus clips flagged by hand.
    #[default]
    Smart,
    /// Only clips flagged by hand.
    User,
}

impl Mode {
    pub const ALL: [(Mode, &str); 3] = [(Mode::Off, "None"), (Mode::Smart, "Smart"), (Mode::User, "User")];
}

/// Render cache preferences (app-wide, kept next to the projects).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub mode: Mode,
    /// RAM the cache may use, in GB.
    pub ram_gb: f32,
    /// Saved since frames are packed: before, the limit was a quarter of the memory unless someone changed it.
    #[serde(default)]
    pub packed: bool,
}

impl Default for Settings {
    fn default() -> Self {
        // An eighth of the machine's memory, between 1 and 4 GB.
        Self { mode: Mode::Smart, ram_gb: (ram_gb() / 8.0).clamp(1.0, 4.0).floor(), packed: true }
    }
}

impl Settings {
    /// The old standard limit becomes the new one; one picked by hand stays.
    pub fn update(&mut self) {
        if !std::mem::replace(&mut self.packed, true) && self.ram_gb == (ram_gb() / 4.0).clamp(1.0, 16.0).floor() {
            self.ram_gb = Self::default().ram_gb;
        }
    }

    /// 0 with the cache off, which also gives its memory back.
    pub fn limit_bytes(&self) -> usize {
        if self.mode == Mode::Off {
            return 0;
        }
        // Tests run beside whatever else the computer is doing.
        let gb = if cfg!(test) { 0.25 } else { self.ram_gb.max(0.25) };
        (gb as f64 * (1u64 << 30) as f64) as usize
    }
}

/// Physical memory in GB.
pub fn ram_gb() -> f32 {
    memory().0
}

/// Physical memory in GB: all of it, and what's free.
pub fn memory() -> (f32, f32) {
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut m = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    match unsafe { GlobalMemoryStatusEx(&mut m) } {
        Ok(()) => (m.ullTotalPhys as f32 / (1u64 << 30) as f32, m.ullAvailPhys as f32 / (1u64 << 30) as f32),
        Err(_) => (8.0, 2.0),
    }
}

struct Entry {
    end: i64,
    frame: Arc<Packed>,
    /// Shared by the entries of one frame that stays the same for a while: its memory counts once.
    size: Arc<usize>,
    used: u64,
}

#[derive(Default)]
struct Inner {
    /// Frames by segment key, then by source start time.
    segs: HashMap<u64, BTreeMap<i64, Entry>>,
    /// Where the frame last used at each `clock` is, the oldest first.
    order: BTreeMap<u64, (u64, i64)>,
    bytes: usize,
    limit: usize,
    clock: u64,
}

impl Inner {
    fn evict_one(&mut self) -> bool {
        let Some((_, &(k, t))) = self.order.first_key_value() else { return false };
        self.remove(k, t)
    }

    fn remove(&mut self, k: u64, t: i64) -> bool {
        let Some(m) = self.segs.get_mut(&k) else { return false };
        let Some(e) = m.remove(&t) else { return false };
        self.order.remove(&e.used);
        if Arc::strong_count(&e.size) == 1 {
            self.bytes -= *e.size;
        }
        if m.is_empty() {
            self.segs.remove(&k);
        }
        true
    }
}

pub struct Cache {
    inner: Mutex<Inner>,
}

/// The one cache both viewers and the background renderer share.
pub static CACHE: LazyLock<Cache> = LazyLock::new(|| Cache { inner: Mutex::new(Inner { limit: 2 << 30, ..Inner::default() }) });

impl Cache {
    pub fn set_limit(&self, bytes: usize) {
        let mut i = self.inner.lock().unwrap();
        i.limit = bytes;
        while i.bytes > i.limit && i.evict_one() {}
    }

    /// (bytes used, limit).
    pub fn usage(&self) -> (usize, usize) {
        let i = self.inner.lock().unwrap();
        (i.bytes, i.limit)
    }

    pub fn clear(&self) {
        let mut i = self.inner.lock().unwrap();
        i.segs.clear();
        i.order.clear();
        i.bytes = 0;
    }

    /// Let go of everything but these segments: looks since changed, clips since removed. True if there was any.
    fn keep_only(&self, keys: &std::collections::HashSet<u64>) -> bool {
        let mut i = self.inner.lock().unwrap();
        let old: Vec<(u64, i64)> = i.order.values().copied().filter(|e| !keys.contains(&e.0)).collect();
        old.iter().for_each(|&(k, t)| _ = i.remove(k, t));
        !old.is_empty()
    }

    /// The cached frame showing at source time `t`, with the range it covers.
    pub fn get(&self, key: u64, t: i64) -> Option<(Frame, i64, i64)> {
        self.find(key, t).map(|(f, a, b)| (f.frame(), a, b))
    }

    /// The same, still packed.
    pub fn find(&self, key: u64, t: i64) -> Option<(Arc<Packed>, i64, i64)> {
        let mut lock = self.inner.lock().unwrap();
        let i = &mut *lock;
        i.clock += 1;
        let (&start, e) = i.segs.get_mut(&key)?.range_mut(..=t).next_back().filter(|(_, e)| t < e.end)?;
        i.order.remove(&e.used);
        i.order.insert(i.clock, (key, start));
        e.used = i.clock;
        let (frame, end) = (e.frame.clone(), e.end);
        Some((frame, start, end))
    }

    /// Where the cached frame showing at `t` ends.
    fn end(&self, key: u64, t: i64) -> Option<i64> {
        let i = self.inner.lock().unwrap();
        i.segs.get(&key).and_then(|m| m.range(..=t).next_back()).map(|(_, e)| e.end).filter(|end| t < *end)
    }

    /// Store a frame. `evict`: make room by dropping the least recently used frames (the viewer);
    /// otherwise refuse when full (the background renderer, so it never pushes out what's playing).
    pub fn put(&self, key: u64, start: i64, end: i64, frame: &Frame, evict: bool) -> bool {
        if self.inner.lock().unwrap().limit == 0 {
            return false;
        }
        let frame = Packed::new(frame);
        // The computer is short of memory: the cache grows no further. Tests run beside whatever else it's doing.
        let tight = !cfg!(test) && { let (all, free) = memory(); free < (all / 8.0).min(3.0) };
        let mut i = self.inner.lock().unwrap();
        // A frame already at this spot is replaced: count it out first (it may be bigger or smaller).
        i.remove(key, start);
        // The same picture as the one before it (a photo, a title that stands still) is kept once.
        let before = i.segs.get(&key).and_then(|m| m.range(..start).next_back()).filter(|(_, e)| e.end >= start - 1 && *e.frame == frame);
        let same = before.map(|(_, e)| (e.frame.clone(), e.size.clone()));
        let size = if same.is_some() { 0 } else { frame.bytes() };
        let limit = if tight { i.bytes.min(i.limit) } else { i.limit };
        if size > limit {
            return false;
        }
        while i.bytes + size > limit {
            if !evict || !i.evict_one() {
                return false;
            }
        }
        i.clock += 1;
        let used = i.clock;
        let (frame, share) = same.unwrap_or_else(|| (Arc::new(frame), Arc::new(size)));
        i.segs.entry(key).or_default().insert(start, Entry { end, frame, size: share, used });
        i.order.insert(used, (key, start));
        i.bytes += size;
        true
    }

    /// Cached stretches of `a..b` (source time), merged.
    pub fn ranges(&self, key: u64, a: i64, b: i64) -> Vec<(i64, i64)> {
        let i = self.inner.lock().unwrap();
        let mut out: Vec<(i64, i64)> = Vec::new();
        for (s, e) in i.segs.get(&key).into_iter().flat_map(|m| m.range(..b)) {
            if e.end <= a {
                continue;
            }
            match out.last_mut() {
                // Frames touch end to start; allow a tick of rounding between them.
                Some(last) if *s <= last.1 + 1 => last.1 = last.1.max(e.end),
                _ => out.push((*s, e.end)),
            }
        }
        out
    }
}

/// Identifies what a segment shows, `small` times smaller than usual: frames cached under one key are interchangeable. None for a gap.
pub fn key(s: &Seg, small: usize) -> Option<u64> {
    look_key(s).map(|k| k ^ (small as u64 - 1).wrapping_mul(0x9E37_79B9_7F4A_7C15))
}

fn look_key(s: &Seg) -> Option<u64> {
    let Some(stack) = &s.stack else { return s.path.as_ref().map(|p| source_key(p, &(s.comp.clone(), s.view, s.grade.clone()))) };
    let mut h = DefaultHasher::new();
    let layer = |l: &Layer, h: &mut DefaultHasher| (look_key(&l.seg), l.seg.src_in, l.adjust, l.fill, l.blend, serde_json::to_string(&l.seg.rate).unwrap_or_default()).hash(h);
    (stack.size, stack.fps.0, stack.fps.1, stack.phase).hash(&mut h);
    for l in &stack.layers {
        layer(l, &mut h);
        if let Some((from, fx, a, b)) = l.from.as_deref() {
            layer(from, &mut h);
            (serde_json::to_string(fx).unwrap_or_default(), a, b).hash(&mut h);
        }
    }
    Some(h.finish())
}

/// The look applied to a file's frames.
type Look = (Option<Arc<Comp>>, Option<u32>, Option<Arc<Grade>>);

fn source_key(path: &Path, look: &Look) -> u64 {
    // Hashing a composition means serialising it (tracks can be large), so keys are remembered per
    // shared value. The memo holds the Arcs, so an address can't be reused by a different composition.
    type Memo = HashMap<(std::path::PathBuf, usize, Option<u32>, usize), (Look, u64)>;
    static MEMO: LazyLock<Mutex<Memo>> = LazyLock::new(Default::default);
    let address = |a: Option<*const u8>| a.map_or(0, |a| a as usize);
    let place = (path.to_path_buf(), address(look.0.as_ref().map(|c| Arc::as_ptr(c).cast())), look.1, address(look.2.as_ref().map(|g| Arc::as_ptr(g).cast())));
    let mut memo = MEMO.lock().unwrap();
    if let Some(m) = memo.get(&place) {
        return m.1;
    }
    let mut h = DefaultHasher::new();
    (path, PREVIEW_WIDTH, look.1).hash(&mut h);
    serde_json::to_string(&look.0).unwrap_or_default().hash(&mut h);
    serde_json::to_string(&look.2).unwrap_or_default().hash(&mut h);
    let k = h.finish();
    // Room for every caption of a film.
    if memo.len() >= 5000 {
        memo.clear();
    }
    memo.insert(place, (look.clone(), k));
    k
}

/// Segments, and how many times smaller than usual their frames are.
type Work = (Vec<Seg>, usize);

/// Fills the cache in the background for the segments flagged `cache`, while `active`.
pub struct Renderer {
    shared: Arc<(Mutex<Work>, Condvar)>,
    active: Arc<AtomicBool>,
    /// Bumped whenever the work changes, so a running pass gives up.
    generation: Arc<AtomicU64>,
}

impl Renderer {
    pub fn new(ctx: egui::Context) -> Self {
        let shared = Arc::new((Mutex::new((Vec::new(), 1)), Condvar::new()));
        let (active, generation) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicU64::new(0)));
        let (s, a, g) = (shared.clone(), active.clone(), generation.clone());
        std::thread::spawn(move || run(&s, &a, &g, &ctx));
        Self { shared, active, generation }
    }

    /// The timeline's picture segments, and whether the renderer may work now (not while playing).
    pub fn set(&self, segs: Vec<Seg>, small: usize, active: bool) {
        let segs: Work = (segs.into_iter().filter(|s| s.cache && (s.path.is_some() || s.stack.is_some())).collect(), small);
        let mut work = self.shared.0.lock().unwrap();
        if *work != segs || self.active.load(Ordering::Relaxed) != active {
            if *work != segs {
                *work = segs;
                self.generation.fetch_add(1, Ordering::Relaxed);
            }
            self.active.store(active, Ordering::Relaxed);
            self.shared.1.notify_one();
        }
    }

    /// Start over (after the cache was cleared or grew).
    pub fn kick(&self) {
        self.generation.fetch_add(1, Ordering::Relaxed);
        self.shared.1.notify_one();
    }
}

fn run(shared: &(Mutex<Work>, Condvar), active: &AtomicBool, generation: &AtomicU64, ctx: &egui::Context) {
    if mf::init_thread().is_err() {
        return;
    }
    let gpu = Gpu::new().ok();
    let mut done = None;
    loop {
        let ((work, small), gen_now) = {
            let mut w = shared.0.lock().unwrap();
            loop {
                let g = generation.load(Ordering::Relaxed);
                if active.load(Ordering::Relaxed) && done != Some(g) && !w.0.is_empty() {
                    break (w.clone(), g);
                }
                w = shared.1.wait(w).unwrap();
            }
        };
        let stop = || !active.load(Ordering::Relaxed) || generation.load(Ordering::Relaxed) != gen_now;
        let mut finished = true;
        // Its decoders go when it's done: they take more memory than anything else here.
        let mut reels = Reels::new(gpu.clone(), PREVIEW_WIDTH).smaller(small);
        // Full: first what's no longer on the timeline goes.
        let mut tidied = false;
        let mut put = |k: u64, a: i64, b: i64, f: &Frame| {
            CACHE.put(k, a, b, f, false) || !std::mem::replace(&mut tidied, true) && CACHE.keep_only(&work.iter().filter_map(|s| key(s, small)).collect()) && CACHE.put(k, a, b, f, false)
        };
        'segs: for seg in &work {
            let Some(k) = key(seg, small) else { continue };
            if CACHE.ranges(k, seg.src_in, seg.src_out).first().is_some_and(|r| r.0 <= seg.src_in && r.1 >= seg.src_out - 1) {
                continue;
            }
            if let Some(stack) = &seg.stack {
                let mut t = seg.src_in.max(0);
                while t < seg.src_out - 1 { // a frame may start a tick early, the one after the last too
                    if stop() {
                        finished = false;
                        break 'segs;
                    }
                    if let Some(end) = CACHE.end(k, t) {
                        t = end;
                        continue;
                    }
                    let Ok((f, a, end)) = stack.show(&mut reels, t, small) else { break };
                    if !put(k, a, end, &f) {
                        break 'segs; // full
                    }
                    ctx.request_repaint();
                    t = end;
                }
                continue;
            }
            let Some(path) = &seg.path else { continue };
            let Ok(mut dec) = Decoder::open(path, gpu.as_ref(), VideoOut::Small { max_width: PREVIEW_WIDTH, n: small as u32 }, false) else { continue };
            if dec.seek(seg.src_in).is_err() {
                continue;
            }
            let frame = SEC * dec.info.fps.1 as i64 / dec.info.fps.0.max(1) as i64;
            let mut n = 0;
            while let Ok(Some(s)) = dec.read(VIDEO) {
                if stop() {
                    finished = false;
                    break 'segs;
                }
                if s.time >= seg.src_out {
                    break;
                }
                let end = s.time + if s.duration > 0 { s.duration } else { frame };
                if end <= seg.src_in || CACHE.end(k, s.time).is_some() {
                    continue;
                }
                let Ok(rgba) = dec.to_rgba(&s) else { continue };
                let (w, h) = (dec.width as usize, dec.height as usize);
                let rgba = comp::process(rgba.into(), w, h, s.time, seg.comp.as_deref(), seg.view, seg.grade.as_deref());
                if !put(k, s.time, end, &Frame { width: w, height: h, rgba, on_gpu: false }) {
                    break 'segs; // full: the rest waits for a bigger limit or a cleared cache
                }
                n += 1;
                if n % 8 == 0 {
                    ctx.request_repaint(); // the timeline's cache bar
                }
            }
        }
        if finished {
            done = Some(gen_now);
        }
        ctx.request_repaint();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(bytes: usize) -> Frame {
        // Not a picture, so it stays as big as it is; each is another one.
        static N: AtomicU64 = AtomicU64::new(0);
        Frame { width: 1, height: 1, rgba: vec![N.fetch_add(1, Ordering::Relaxed) as u8; bytes], on_gpu: false }
    }

    #[test]
    fn keeps_recent_frames_under_the_limit() {
        let c = Cache { inner: Mutex::new(Inner { limit: 300, ..Inner::default() }) };
        assert!(c.put(1, 0, 10, &frame(100), false));
        assert!(c.put(1, 10, 20, &frame(100), false));
        assert!(c.put(2, 0, 10, &frame(100), false));
        assert!(!c.put(2, 10, 20, &frame(100), false), "the background renderer stops when full");
        assert!(c.get(1, 5).is_some()); // frame 1@0 is now the most recent
        assert!(c.put(2, 10, 20, &frame(100), true), "the viewer makes room");
        assert!(c.get(1, 15).is_none(), "by dropping the least recently used frame");
        assert_eq!(c.get(1, 5).map(|f| (f.1, f.2)), Some((0, 10)));
        assert_eq!(c.ranges(2, 0, 100), vec![(0, 20)], "touching frames merge into one stretch");
        assert_eq!(c.usage(), (300, 300));
        // Re-rendering a spot at a smaller size (the viewer shrank) frees the difference.
        assert!(c.put(2, 10, 20, &frame(40), true));
        assert_eq!(c.usage(), (240, 300));
        // ...and a bigger one makes room by counting the frame it replaces.
        assert!(c.put(2, 10, 20, &frame(100), false), "replacing needs no eviction");
        assert_eq!(c.usage(), (300, 300));
        c.set_limit(100);
        assert_eq!(c.usage().0, 100);
        // The same picture again costs nothing, and counts until its last place is gone.
        c.set_limit(300);
        c.clear();
        let f = frame(200);
        assert!((0..5).all(|n| c.put(3, n * 10, n * 10 + 10, &f, false)));
        assert_eq!((c.usage().0, c.ranges(3, 0, 100)), (200, vec![(0, 50)]));
        assert!(c.put(4, 0, 10, &frame(200), true) && c.get(3, 45).is_none());
        assert_eq!(c.usage().0, 200);
        // Looks that aren't on the timeline any more make room.
        assert!(c.keep_only(&[5].into()) && !c.keep_only(&[5].into()));
        assert_eq!(c.usage().0, 0);
        // Off: nothing is kept.
        c.set_limit(Settings { mode: Mode::Off, ..Settings::default() }.limit_bytes());
        assert!(!c.put(4, 0, 10, &frame(1), true));
    }

    #[test]
    fn renderer_caches_a_clip_with_a_look() {
        let dir = std::env::temp_dir().join("rustcut-test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("cache.mp4");
        crate::export::tests::make_clip(&path, 1);
        let grade = crate::grade::Grade { saturation: 0.0, ..Default::default() };
        let seg = Seg { path: Some(path.clone()), src_in: SEC / 2, src_out: SEC, grade: Some(Arc::new(grade)), cache: true, ..Seg::default() };
        let k = key(&seg, 1).unwrap();
        assert_eq!(key(&seg.clone(), 1), Some(k), "the same look gives the same key");
        assert_ne!(key(&seg, 2), Some(k));
        let r = Renderer::new(egui::Context::default());
        r.set(vec![seg.clone()], 1, true);
        let t0 = std::time::Instant::now();
        while CACHE.ranges(k, seg.src_in, seg.src_out).first().is_none_or(|r| r.1 < seg.src_out) {
            assert!(t0.elapsed().as_secs() < 30, "renderer too slow: {:?}", CACHE.ranges(k, seg.src_in, seg.src_out));
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let (f, start, _) = CACHE.get(k, SEC * 3 / 4).unwrap();
        assert!(start <= SEC * 3 / 4 && f.rgba.chunks(4).all(|p| p[0] == p[1] && p[1] == p[2]), "graded (grey) frames");
        assert!(CACHE.get(k, SEC / 4).is_none(), "only the segment's part of the clip");
    }
}
