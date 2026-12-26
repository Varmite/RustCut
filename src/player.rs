//! Background decode thread for the viewer. The UI publishes (timeline, time);
//! this thread decodes the frame under that time and hands it back as RGBA.

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Condvar, Mutex};

use eframe::egui;
use serde::{Deserialize, Serialize};

use crate::cache::{self, CACHE};
use crate::comp::{self, Blend, Comp, Img, Need, Pic, Source, Spot};
use crate::fx::{self, Fx};
use crate::grade::Grade;
use crate::decode::{Decoder, Sample, VIDEO, VideoOut, is_generator};
use crate::mf::{self, Gpu};
use crate::monitor::Fps;
use crate::nest;
use crate::timeline::{Rate, SEC};

#[derive(Clone)]
pub struct Frame {
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
    pub on_gpu: bool,
}

/// Compositions and grades while a render queue is written or read: each is there once, and segments name it by number.
/// Captions over a clip cut it into hundreds of segments that show the same, perhaps with a smart mask of many megabytes.
pub mod looks {
    use super::{Arc, Comp, Grade};
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub type List<T> = Vec<Option<Arc<T>>>;

    #[derive(Default)]
    pub struct Looks {
        pub comps: List<Comp>,
        pub grades: List<Grade>,
    }

    thread_local!(pub static LOOKS: std::cell::RefCell<Looks> = Default::default());

    pub trait Kept: PartialEq + Sized {
        fn list(l: &mut Looks) -> &mut List<Self>;
    }

    impl Kept for Comp {
        fn list(l: &mut Looks) -> &mut List<Self> {
            &mut l.comps
        }
    }

    impl Kept for Grade {
        fn list(l: &mut Looks) -> &mut List<Self> {
            &mut l.grades
        }
    }

    pub fn serialize<T: Kept, S: Serializer>(v: &Option<Arc<T>>, s: S) -> Result<S::Ok, S::Error> {
        let number = |v: &Arc<T>| LOOKS.with_borrow_mut(|l| {
            let l = T::list(l);
            let same = l.iter().flatten().position(|x| Arc::ptr_eq(x, v)).or_else(|| l.iter().flatten().position(|x| x == v));
            same.unwrap_or_else(|| {
                l.push(Some(v.clone()));
                l.len() - 1
            })
        });
        v.as_ref().map(number).serialize(s)
    }

    pub fn deserialize<'de, T: Kept, D: Deserializer<'de>>(d: D) -> Result<Option<Arc<T>>, D::Error> {
        let Some(n) = Option::<usize>::deserialize(d)? else { return Ok(None) };
        LOOKS.with_borrow_mut(|l| T::list(l).get(n).cloned().flatten()).map(Some).ok_or_else(|| serde::de::Error::custom("its look is missing"))
    }
}

/// A stretch of a source file; `path: None` is a gap (black, silent).
/// Video segments may carry the clip's composition (shown at node `view`, else its output) and grade.
#[derive(Clone, PartialEq, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Seg {
    pub path: Option<PathBuf>,
    pub src_in: i64,
    pub src_out: i64,
    #[serde(with = "looks")]
    pub comp: Option<Arc<Comp>>,
    pub view: Option<u32>,
    #[serde(with = "looks")]
    pub grade: Option<Arc<Grade>>,
    /// Keep its finished frames in the render cache.
    pub cache: bool,
    /// Audio level (dB) and balance (-1 left .. 1 right).
    pub volume: f32,
    /// The clip's own level over source time, on top of `volume`.
    pub volume_keys: crate::anim::Curve,
    pub pan: f32,
    /// Audio fades (video fades travel in `comp`), for `timeline::fade_gain`.
    pub fade: [i64; 4],
    /// Sound effects, and cross fades at its start and end (kind and source time range).
    pub sound_fx: Option<Arc<Vec<Fx>>>,
    pub clean: Option<crate::clean::Clean>,
    pub eq: Option<crate::afx::Eq>,
    pub cross: [Option<(String, i64, i64)>; 2],
    /// How it plays its file: `src_in..src_out` is the time it plays. A picture that isn't at normal speed goes in a stack.
    pub rate: Rate,
    /// Sound: what its track does to everything on it.
    pub track: Option<Arc<crate::timeline::TrackSound>>,
    /// Instead of one file: several layers. `path` is None and source time counts from the stack's start.
    pub stack: Option<Arc<Stack>>,
}

/// A picture made of several: tracks showing through each other, transitions, titles.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Stack {
    /// The timeline's picture size and frame rate.
    pub size: (u32, u32),
    pub fps: Fps,
    /// How far into a frame of the timeline it starts.
    pub phase: i64,
    /// Bottom to top.
    pub layers: Vec<Layer>,
}

#[derive(Clone, PartialEq, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Layer {
    /// What it shows; its source time at the stack's start is `seg.src_in`. No path: nothing.
    pub seg: Seg,
    /// Works on the picture under it (an adjustment clip).
    pub adjust: bool,
    pub blend: Blend,
    /// In transition: from this, this way, over this range of the stack's time.
    pub from: Option<Box<(Layer, Fx, i64, i64)>>,
}

/// A frame as it was decoded.
#[derive(Clone)]
pub struct Shot {
    pub frame: Arc<Frame>,
    /// When it starts in its file.
    pub start: i64,
    /// The frame after it, when that starts, and how far (0..1) the moment asked for is on the way there.
    pub next: Option<(Arc<Frame>, i64, f32)>,
}

impl Shot {
    fn shrink(&self, n: usize) -> Shot {
        Shot { frame: shrink(&self.frame, n).into(), start: self.start, next: self.next.as_ref().map(|(f, b, k)| (shrink(f, n).into(), *b, *k)) }
    }
}

impl Stack {
    /// The finished picture at stack time `t`, `w`×`h`, clear where nothing covers it.
    pub fn render(&self, reels: &mut Reels, t: i64, w: usize, h: usize) -> Result<Img, String> {
        Ok(self.compose(&self.fetch(reels, t)?, t, w, h))
    }

    /// The pictures it needs at `t`, in the order `Layer::picture` takes them.
    fn needs(&self, t: i64) -> impl Iterator<Item = (&Layer, Need<'_>)> {
        let layers = self.layers.iter().flat_map(|l| std::iter::once(l).chain(l.from.as_deref().map(|f| &f.0)));
        layers.flat_map(move |l| l.needs(t).into_iter().map(move |n| (l, n)))
    }

    /// The source frames `compose` needs for `t`.
    pub fn fetch(&self, reels: &mut Reels, t: i64) -> Result<Vec<Shot>, String> {
        reels.rest();
        let needs: Vec<(&Layer, Need)> = self.needs(t).collect();
        // Playheads are rounded to ticks: look a hair later, so a frame's own start always finds that frame.
        let time = |l: &Layer, need: &Need| need.at + need.shift + if l.seg.rate.speed < 0.0 { 0 } else { SEC / 1000 };
        let mut past: Vec<Option<Shot>> = needs.iter().map(|_| None).collect();
        needs.iter().enumerate().map(|(i, (l, need))| {
            if let Some(s) = past[i].take() {
                return Ok(s);
            }
            let Some(path) = need.path.or(l.seg.path.as_ref()) else { return Err("Nothing to decode".into()) };
            // Several moments of one file near each other (Trails) come from one decoder.
            let same: Vec<usize> = (i..needs.len()).filter(|&k| std::ptr::eq(needs[k].0, *l) && (needs[k].1.node, needs[k].1.pair) == (need.node, false)).collect();
            let at: Vec<i64> = same.iter().map(|&k| time(l, &needs[k].1)).collect();
            if same.len() > 1 && !need.pair && at.iter().max().unwrap() - at.iter().min().unwrap() <= SEC / 2 {
                let rate = &l.seg.rate;
                let blend = rate.speed > 0.0 && rate.is_slow() && rate.blend && rate.at(l.seg.src_in + t) < 1.0;
                let all = reels.present_past(path, &at, rate.speed < 0.0, blend).map_err(|e| format!("{}: {e}", path.display()))?;
                for (k, (f, start)) in same.into_iter().zip(all) {
                    past[k] = Some(Shot { frame: f.unwrap_or_else(|| black().into()), start, next: None });
                }
                return Ok(past[i].take().unwrap());
            }
            let (rate, at) = (&l.seg.rate, time(l, need));
            let shown = match rate.speed {
                s if need.pair => reels.present_pair(path, need.at + need.shift, s < 0.0),
                s if s < 0.0 => reels.present_back(path, at.max(0)).map(|(f, a, _)| (f, a, None)),
                _ if rate.is_slow() => reels.present_slow(path, at.max(0), rate.blend && rate.at(l.seg.src_in + t) < 1.0).map(|(f, a, _)| (f, a, None)),
                _ => reels.present(path, at.max(0)).map(|(f, a, _)| (f.map(Arc::new), a, None)),
            };
            let (f, start, next) = shown.map_err(|e| format!("{}: {e}", path.display()))?;
            // Before a source's first frame and past its last one, those frames hold.
            Ok(Shot { frame: f.unwrap_or_else(|| black().into()), start, next })
        }).collect()
    }

    /// Put `fetch`'s frames together. Needs no decoder, so it can run on any thread.
    pub fn compose(&self, frames: &[Shot], t: i64, w: usize, h: usize) -> Img {
        let (mut frames, mut out) = (frames.iter(), Img::new(w, h));
        for l in &self.layers {
            let mut top = l.picture(&mut frames, t, &out);
            if let Some((from, fx, a, b)) = l.from.as_deref() {
                let old = from.picture(&mut frames, t, &out);
                top = fx::transition(fx, &old, &top, (t - a) as f32 / (b - a).max(1) as f32, fx.shutter as f32 / (b - a).max(1) as f32, t);
            }
            out = if l.blend == Blend::Normal && top.solid() { top } else { comp::merge(out, &top, l.blend, 1.0, None) };
        }
        out
    }

    /// The stretch of stack time one timeline frame at `t` covers.
    /// Stack time counts from where the stack starts, and both that and `t` are rounded: a frame may start a tick early.
    fn frame(&self, t: i64) -> (i64, i64) {
        let n = self.fps.frame_of(t + self.phase + 1);
        (self.fps.time_of(n) - self.phase - 1, self.fps.time_of(n + 1) - self.phase - 1)
    }

    /// The moment the timeline frame at `t` is rendered at, wherever in it `t` is.
    fn moment(&self, t: i64) -> i64 {
        (self.fps.snap(t + self.phase + 1) - self.phase).max(0)
    }

    /// The size viewers show it at.
    fn preview(&self) -> (usize, usize) {
        let (w, h) = self.size;
        let k = (PREVIEW_WIDTH as f32 / w.max(1) as f32).min(1.0);
        (((w as f32 * k) as usize).max(2) & !1, ((h as f32 * k) as usize).max(2) & !1)
    }

    /// One finished viewer frame at `t`.
    pub fn show(&self, reels: &mut Reels, t: i64) -> Result<(Frame, i64, i64), String> {
        let ((w, h), (a, b)) = (self.preview(), self.frame(t));
        let img = self.render(reels, self.moment(t), w, h)?;
        Ok((Frame { width: w, height: h, rgba: img.to_rgba(), on_gpu: false }, a, b))
    }
}

impl Layer {
    /// Its own picture is that of a file, not a title's or what's under it.
    fn filmed(&self) -> bool {
        !self.adjust && self.seg.path.as_ref().is_some_and(|p| !is_generator(p))
    }

    /// The composition's time at stack time `t`, however far that is into a frame.
    fn now(&self, t: i64) -> i64 {
        if self.filmed() { self.seg.rate.file(self.seg.src_in + t) } else { self.seg.src_in + t }
    }

    fn comp(&self) -> Option<&Comp> {
        self.seg.comp.as_deref().filter(|c| !c.is_passthrough(self.seg.view))
    }

    fn needs(&self, t: i64) -> Vec<Need<'_>> {
        if self.seg.path.is_none() {
            return Vec::new();
        }
        let now = self.now(t);
        let mut all = self.comp().map_or_else(|| vec![Need { node: None, path: None, at: now, shift: 0, pair: false }], |c| c.needs(self.seg.view, now));
        all.retain(|n| n.node.is_some() || self.filmed());
        all
    }

    fn picture<'a>(&self, shots: &mut impl Iterator<Item = &'a Shot>, t: i64, below: &Img) -> Img {
        let (w, h) = (below.w, below.h);
        if self.seg.path.is_none() {
            return Img::new(w, h);
        }
        let (now, needs) = (self.now(t), self.needs(t));
        let shots: Vec<(Need, &Shot)> = needs.into_iter().zip(shots).collect();
        let own = shots.iter().find(|s| s.0.node.is_none()).map(|s| s.1);
        let stretched = self.comp().is_some_and(|c| c.stretches(self.seg.view));
        // shortcut: slowed-down keyframes step at the file's frame rate; use `rate.look(t)` if that's seen (tracks go by whole frames).
        let at = match own {
            _ if self.seg.rate.speed == 0.0 => self.seg.src_in + t,
            Some(s) if !stretched => s.start,
            _ => now,
        };
        let size = own.map_or((w, h), |s| (s.frame.width, s.frame.height));
        let mut pics: Vec<Pic> = Vec::new();
        if !self.filmed() {
            pics.push(Pic { node: None, at: now, pair: false, img: Source::Made(Rc::new(if self.adjust { below.clone() } else { Img::new(w, h) })), start: now, next: None });
        }
        pics.extend(shots.iter().map(|(n, s)| Pic { node: n.node, at: n.at, pair: n.pair, img: Source::Raw(&s.frame), start: s.start - n.shift, next: s.next.as_ref().map(|(f, b, k)| (Source::Raw(f), b - n.shift, *k)) }));
        // Another shape than the timeline's: scaled as a whole, not cut off at its own edges.
        let placed = self.comp().is_some_and(|c| self.seg.view.is_none() && !comp::same_shape(size, (w, h)) && c.is_placed());
        let img = match self.comp() {
            Some(c) if placed => c.render_placed(size, pics, now, at, (w, h)).unwrap_or_else(|| Img::new(w, h)),
            Some(c) => c.render_with(size, pics, now, at, self.seg.view),
            _ => match pics.pop().map(|p| p.img) {
                Some(Source::Raw(f)) => Img::from_rgba(&f.rgba, f.width, f.height),
                Some(Source::Made(i)) => Rc::unwrap_or_clone(i),
                None => Img::new(w, h),
            },
        };
        let img = match &self.seg.grade {
            Some(g) if !g.is_identity() => {
                let spot = if placed { Spot::fit(size, (w, h)) } else { Spot::all(img.w, img.h) };
                img.graded(g, spot, at)
            }
            _ => img,
        };
        img.fit(w, h)
    }
}

/// The program's picture at `t` at full size, `size`: what a render would show there. For a thread of its own.
pub fn still(p: &Program, t: i64, size: (u32, u32), fps: Fps) -> Result<Frame, String> {
    let img = still_img(p, t, size, fps)?;
    Ok(Frame { width: img.w, height: img.h, rgba: img.to_rgba(), on_gpu: false })
}

/// `still`, with what's transparent in it.
pub fn still_img(p: &Program, t: i64, size: (u32, u32), fps: Fps) -> Result<Img, String> {
    crate::mf::init_thread().map_err(|e| e.message())?;
    if p.video.is_empty() {
        return Err("There's no picture here".into());
    }
    picture(p, &mut Reels::new(Gpu::new().ok(), size.0.max(8192)), t, size, fps, size)
}

/// The program's picture at `t`, `w`×`h` big, clear where there's nothing. `size` is the timeline's.
pub(crate) fn picture(p: &Program, reels: &mut Reels, t: i64, size: (u32, u32), fps: Fps, (w, h): (u32, u32)) -> Result<Img, String> {
    let (w, h) = (w as usize, h as usize);
    let Some((seg, at)) = want(&p.video, t) else { return Ok(Img::new(w, h)) };
    if seg.path.is_none() && seg.stack.is_none() {
        return Ok(Img::new(w, h)); // a gap
    }
    let start = t.min((total(&p.video) - 2).max(0)) - (at - seg.src_in);
    let own = || Arc::new(Stack { size, fps, phase: start - fps.snap(start), layers: vec![Layer { seg: seg.clone(), ..Layer::default() }] });
    let stack = seg.stack.clone().unwrap_or_else(own);
    stack.render(reels, stack.moment(at - seg.src_in), w, h)
}

/// Viewers decode at most this wide (the render cache holds frames at this size too).
pub const PREVIEW_WIDTH: u32 = 1920;

pub fn total(segs: &[Seg]) -> i64 {
    segs.iter().map(|s| s.src_out - s.src_in).sum()
}

/// What a viewer plays: one flattened picture track and every audio track to mix.
#[derive(Clone, PartialEq, Default, Debug, Serialize, Deserialize)]
pub struct Program {
    pub video: Vec<Seg>,
    pub audio: Vec<Vec<Seg>>,
}

impl Program {
    pub fn duration(&self) -> i64 {
        self.audio.iter().map(|a| total(a)).fold(total(&self.video), i64::max)
    }

    /// Every file it uses, pictures first.
    pub fn paths(&self) -> impl Iterator<Item = &PathBuf> {
        fn of(s: &Seg) -> Vec<&PathBuf> {
            let layers = s.stack.iter().flat_map(|k| &k.layers);
            s.path.iter().chain(layers.flat_map(|l| [Some(&l.seg), l.from.as_ref().map(|f| &f.0.seg)]).flatten().flat_map(|s| s.path.iter().chain(s.comp.iter().flat_map(|c| c.clips()).map(|c| c.1)))).collect()
        }
        self.video.iter().chain(self.audio.iter().flatten()).flat_map(of)
    }

    /// Just timeline time `a..b` (for rendering the In to Out range). Looks and fades are keyed by source
    /// time, so trimmed segments keep them.
    pub fn range(&self, a: i64, b: i64) -> Program {
        let cut = |segs: &[Seg]| {
            let mut out = Vec::new();
            let mut at = 0;
            for s in segs {
                let len = s.src_out - s.src_in;
                let (from, to) = (a.max(at), b.min(at + len));
                if from < to {
                    out.push(Seg { src_in: s.src_in + from - at, src_out: s.src_in + to - at, ..s.clone() });
                }
                at += len;
            }
            out
        };
        Program { video: cut(&self.video), audio: self.audio.iter().map(|t| cut(t)).collect() }
    }
}

#[derive(Default)]
struct State {
    segs: Vec<Seg>,
    t: i64,
    /// A control is being dragged: the next picture soon matters more than every last pixel of it.
    quick: bool,
    frame: Option<Frame>,
    error: Option<String>,
}

pub struct Player {
    shared: Arc<(Mutex<State>, Condvar)>,
}

impl Player {
    pub fn new(ctx: egui::Context) -> Self {
        let shared = Arc::new((Mutex::new(State::default()), Condvar::new()));
        let s = shared.clone();
        std::thread::spawn(move || run(&s, &ctx));
        Self { shared }
    }

    pub fn request(&self, segs: Vec<Seg>, t: i64, quick: bool) {
        let mut st = self.shared.0.lock().unwrap();
        if st.segs != segs || (st.t, st.quick) != (t, quick) {
            st.segs = segs;
            (st.t, st.quick) = (t, quick);
            self.shared.1.notify_one();
        }
    }

    pub fn take_frame(&self) -> Option<Frame> {
        self.shared.0.lock().unwrap().frame.take()
    }

    pub fn take_error(&self) -> Option<String> {
        self.shared.0.lock().unwrap().error.take()
    }
}

/// The segment under the timeline time, and the time in its source.
fn want(segs: &[Seg], t: i64) -> Option<(&Seg, i64)> {
    let mut start = 0;
    let t = t.clamp(0, (total(segs) - 2).max(0)); // at the very end, keep showing the last frame (see `Stack::frame`)
    for s in segs {
        let len = s.src_out - s.src_in;
        if t < start + len {
            return Some((s, s.src_in + t - start));
        }
        start += len;
    }
    None
}

pub struct Open {
    dec: Decoder,
    /// Time of the last sample read; None forces a seek.
    last: Option<i64>,
    /// A sample read past the target, kept for the next frame.
    ahead: Option<Sample>,
    /// GPU frames that were slow to read back (see `present`).
    slow: u32,
    /// Already gave a layer of the picture being made (see `Reels::rest`).
    busy: bool,
    /// The file's last frame and its time, kept once reached: it holds for as long as it's asked for.
    held: Option<(Frame, i64)>,
    /// The last stretch decoded for `present_back`: frames with their start and end.
    back: Vec<(Arc<Frame>, i64, i64)>,
}

/// Every open picture decoder. A file has more than one when several layers show different parts of it at once.
pub struct Reels {
    gpu: Option<Gpu>,
    max_width: u32,
    // shortcut: decoders stay open for every file ever shown; evict LRU if projects get large.
    open: HashMap<PathBuf, Vec<Open>>,
}

impl Reels {
    pub fn new(gpu: Option<Gpu>, max_width: u32) -> Self {
        Self { gpu, max_width, open: HashMap::new() }
    }

    /// A new picture starts: every decoder is free again.
    pub fn rest(&mut self) {
        self.open.values_mut().flatten().for_each(|o| o.busy = false);
    }

    /// `present` from the free decoder of `path` that gets to `t` quickest, opening another if none is free.
    pub fn present(&mut self, path: &Path, t: i64) -> windows::core::Result<(Option<Frame>, i64, i64)> {
        self.with(path, t, |o| present(o, t))
    }

    /// `present` for a clip playing backwards. Files only decode forwards, so it decodes a stretch and hands that out
    /// from its end.
    pub fn present_back(&mut self, path: &Path, t: i64) -> windows::core::Result<(Option<Arc<Frame>>, i64, i64)> {
        let has = |o: &Open| o.back.iter().find(|f| f.1 <= t && t < f.2).map(|(f, a, b)| (Some(f.clone()), *a, *b));
        if let Some(f) = self.open.get(path).and_then(|l| l.iter().find_map(has)) {
            return Ok(f);
        }
        self.with(path, t, |o| {
            // Big frames are kept for a shorter while: about 250 MB at 1080p60 and at 4K30.
            let big = o.dec.width as usize * o.dec.height as usize > 1920 * 1200;
            o.back.clear();
            let mut at = (t - if big { SEC / 4 } else { SEC / 2 }).max(0);
            loop {
                let (f, a, b) = present(o, at)?;
                let Some(f) = f.map(Arc::new) else { return Ok((None, a, b)) };
                if t < b {
                    o.back.push((f.clone(), a, b));
                    return Ok((Some(f), a, b));
                }
                o.back.push((f, a, b));
                at = b;
            }
        })
    }

    /// `present` for slow motion: a frame asked for again is kept instead of decoded again. `blend`: mixed with the next
    /// one, by how far `t` is between the two.
    pub fn present_slow(&mut self, path: &Path, t: i64, blend: bool) -> windows::core::Result<(Option<Arc<Frame>>, i64, i64)> {
        self.with(path, t, |o| {
            let old = std::mem::take(&mut o.back);
            let get = |o: &mut Open, t: i64| match old.iter().find(|f| f.1 <= t && t < f.2) {
                Some((f, a, b)) => Ok((Some(f.clone()), *a, *b)),
                None => present(o, t).map(|(f, a, b)| (f.map(Arc::new), a, b)),
            };
            let (f, a, b) = get(o, t)?;
            let Some(f) = f else { return Ok((None, a, b)) };
            o.back.push((f.clone(), a, b));
            if !blend || b == i64::MAX {
                return Ok((Some(f), a, b));
            }
            let (Some(next), a2, b2) = get(o, b)? else { return Ok((Some(f), a, b)) };
            let mix = between(&f, &next, (t - a) as f32 / (b - a).max(1) as f32);
            o.back.push((next, a2, b2));
            Ok((Some(mix), a, b))
        })
    }

    /// The frames before and after `t`, for a picture between the two: the first one's start, and the second with its start and
    /// how far it is to there. Only the nearer one if that's all but there. Those frames are kept, so slow motion decodes
    /// nothing twice. `back`: it plays backwards.
    pub fn present_pair(&mut self, path: &Path, t: i64, back: bool) -> windows::core::Result<(Option<Arc<Frame>>, i64, Option<(Arc<Frame>, i64, f32)>)> {
        let near = (t + SEC / 1000).max(0);
        self.with(path, near, |o| {
            let find = |l: &[(Arc<Frame>, i64, i64)], t: i64| l.iter().position(|f| f.1 <= t && t < f.2);
            let mut old = std::mem::take(&mut o.back);
            // Files only decode forwards: for backwards a stretch that ends here, as in `present_back`.
            if back && find(&old, near).is_none_or(|i| old[i].2 != i64::MAX && find(&old, old[i].2).is_none()) {
                let big = o.dec.width as usize * o.dec.height as usize > 1920 * 1200;
                old.clear(); // its memory first
                old = near_stretch(o, near, if big { SEC / 4 } else { SEC / 2 })?;
            }
            let get = |o: &mut Open, t: i64| match find(&old, t) {
                Some(i) => Ok((Some(old[i].0.clone()), old[i].1, old[i].2)),
                None => present(o, t).map(|(f, a, b)| (f.map(Arc::new), a, b)),
            };
            let (first, a, b) = get(o, near)?;
            let Some(first) = first else { return Ok((None, a, None)) };
            let k = if b == i64::MAX { 0.0 } else { (t - a) as f32 / (b - a).max(1) as f32 };
            if k < 0.02 {
                o.back = if back { old } else { vec![(first.clone(), a, b)] };
                return Ok((Some(first), a, None));
            }
            let (next, start, end) = get(o, b)?;
            if back {
                o.back = old;
            } else {
                o.back.push((first.clone(), a, b));
                o.back.extend(next.clone().map(|f| (f, start, end)));
            }
            Ok(match next {
                Some(f) if k > 0.98 => (Some(f), start, None),
                next => (Some(first), a, next.map(|f| (f, b, k))),
            })
        })
    }

    #[cfg(test)]
    pub fn decoders(&self) -> usize {
        self.open.values().map(Vec::len).sum()
    }

    /// The frames at several moments near each other, from one decoder. Those the next picture wants again are kept.
    /// `blend`: mixed with the frame after each, as `present_slow` does.
    pub fn present_past(&mut self, path: &Path, at: &[i64], back: bool, blend: bool) -> windows::core::Result<Vec<(Option<Arc<Frame>>, i64)>> {
        let at: Vec<i64> = at.iter().map(|t| (*t).max(0)).collect();
        let (first, last) = (at.iter().copied().min().unwrap_or(0), at.iter().copied().max().unwrap_or(0));
        self.with(path, if back { last } else { first }, |o| {
            let find = |l: &[(Arc<Frame>, i64, i64)], t: i64| l.iter().position(|f| f.1 <= t && t < f.2);
            o.back.retain(|f| if back { f.1 <= last && f.2 > first - SEC } else { f.2 > first && f.1 <= last + if blend { SEC } else { 0 } });
            // Files only decode forwards: backwards a stretch before it comes along, as in `present_back`.
            let mut more = blend;
            let mut t = if back && find(&o.back, first).is_none() { (first - SEC / 4).max(0) } else { first };
            loop {
                let end = match find(&o.back, t) {
                    Some(i) => o.back[i].2,
                    None => {
                        let (f, a, b) = present(o, t)?;
                        let Some(f) = f else { break };
                        o.back.push((f.into(), a.min(t), b)); // the first one also stands for what's before it
                        b
                    }
                };
                if end == i64::MAX || end > last && !std::mem::take(&mut more) {
                    break;
                }
                t = end;
            }
            let get = |&t: &i64| {
                let Some((f, a, b)) = find(&o.back, t).map(|i| &o.back[i]) else { return (None, 0) };
                let next = find(&o.back, *b).filter(|_| blend).map(|i| &o.back[i].0);
                (Some(next.map_or_else(|| f.clone(), |n| between(f, n, (t - a) as f32 / (b - a).max(1) as f32))), *a)
            };
            Ok(at.iter().map(get).collect())
        })
    }

    fn with<T>(&mut self, path: &Path, t: i64, f: impl FnOnce(&mut Open) -> windows::core::Result<T>) -> windows::core::Result<T> {
        // A compound clip that was edited: its older versions won't be shown again.
        if let Some(id) = nest::id(path).filter(|_| !self.open.contains_key(path)) {
            self.open.retain(|p, _| nest::id(p) != Some(id));
        }
        let list = self.open.entry(path.to_path_buf()).or_default();
        let near = |o: &Open| if o.back.iter().any(|f| f.1 <= t && t < f.2) { -1 } else { o.last.filter(|l| t >= *l && t <= l + 2 * SEC).map_or(i64::MAX, |l| t - l) };
        let i = match (0..list.len()).filter(|&i| !list[i].busy).min_by_key(|&i| near(&list[i])) {
            Some(i) => i,
            None => {
                let slow = list.first().is_some_and(|o| o.slow > SLOW_LIMIT);
                list.push(Open::new(path, self.gpu.as_ref().filter(|_| !slow), self.max_width, if slow { SLOW_LIMIT + 1 } else { 0 })?);
                list.len() - 1
            }
        };
        if list[i].slow == SLOW_LIMIT {
            // Past the limit the count stays above it, so the CPU decoder is kept.
            list[i] = Open::new(path, None, self.max_width, SLOW_LIMIT + 1)?;
        }
        list[i].busy = true;
        let r = f(&mut list[i]);
        if r.is_err() {
            self.open.remove(path);
        }
        r
    }
}

/// `k` (0..1) of the way from one frame to the next.
fn between(f: &Frame, next: &Frame, k: f32) -> Arc<Frame> {
    let (k, mut mix) = ((k * 256.0) as u32, f.clone());
    comp::par_chunks(&mut mix.rgba, next.width * 4, |y, row| {
        let at = y * next.width * 4;
        row.iter_mut().zip(&next.rgba[at..]).for_each(|(p, q)| *p = ((*p as u32 * (256 - k) + *q as u32 * k + 128) >> 8) as u8);
    });
    mix.into()
}

impl Open {
    fn new(path: &Path, gpu: Option<&Gpu>, max_width: u32, slow: u32) -> windows::core::Result<Self> {
        Ok(Self { dec: Decoder::open(path, gpu, VideoOut::Rgb { max_width }, false)?, last: None, ahead: None, slow, busy: false, held: None, back: Vec::new() })
    }
}

/// Reading one GPU frame back slower than this counts as slow; after `SLOW_LIMIT` of them the file is
/// decoded on the CPU instead. Readback waits for the whole graphics card, so a game or another busy app
/// can stall it for seconds, while the CPU decodes most clips in a millisecond or two.
const SLOW_READ: std::time::Duration = std::time::Duration::from_millis(30);
const SLOW_LIMIT: u32 = 3;

/// While a control is dragged, a picture that takes longer than this is made smaller until it doesn't.
const QUICK: std::time::Duration = std::time::Duration::from_millis(12);

/// The decoded frames a moment is made of, before any look: an edit of the look needs no decoding.
struct Raw {
    of: Vec<(PathBuf, i64, bool, Rate)>,
    a: i64,
    b: i64,
    frames: Vec<Shot>,
    /// The same, this many times smaller.
    small: Option<(usize, Vec<Shot>)>,
}

impl Raw {
    /// The files `seg` shows at `t` and where in them, whatever its look.
    fn sources(seg: &Seg, t: i64) -> Vec<(PathBuf, i64, bool, Rate)> {
        match &seg.stack {
            Some(k) => k.needs(k.moment(t)).map(|(l, n)| (n.path.or(l.seg.path.as_ref()).cloned().unwrap_or_default(), n.at + n.shift, n.pair, l.seg.rate.clone())).collect(),
            None => seg.path.iter().map(|p| (p.clone(), 0, false, seg.rate.clone())).collect(),
        }
    }

    fn holds(&self, seg: &Seg, t: i64) -> bool {
        self.a <= t && t < self.b && self.of == Self::sources(seg, t) && seg.stack.as_ref().is_none_or(|k| k.frame(t).0 == self.a)
    }

    fn load(reels: &mut Reels, seg: &Seg, t: i64) -> Result<Raw, String> {
        let of = Self::sources(seg, t);
        if let Some(stack) = &seg.stack {
            // As a render shows it: the clock that plays runs on between frames.
            let (a, b) = stack.frame(t);
            return Ok(Raw { of, a, b, frames: stack.fetch(reels, stack.moment(t))?, small: None });
        }
        let Some(path) = &seg.path else { return Err("Nothing to decode".into()) };
        reels.rest();
        let (f, a, b) = reels.present(path, t).map_err(|e| format!("{}: {e}", path.display()))?;
        // Sound-only files have no picture: black.
        Ok(Raw { of, a, b, frames: vec![Shot { frame: f.unwrap_or_else(black).into(), start: a, next: None }], small: None })
    }

    /// The finished picture, `n` times smaller than usual.
    fn show(&mut self, seg: &Seg, t: i64, n: usize) -> Frame {
        if n > 1 && self.small.as_ref().is_none_or(|s| s.0 != n) {
            self.small = Some((n, self.frames.iter().map(|s| s.shrink(n)).collect()));
        }
        let frames = if n > 1 { self.small.as_ref().map_or(&self.frames, |s| &s.1) } else { &self.frames };
        if let Some(stack) = &seg.stack {
            let (w, h) = stack.preview();
            let (w, h) = ((w / n).max(2), (h / n).max(2));
            return Frame { width: w, height: h, rgba: stack.compose(frames, stack.moment(t), w, h).to_rgba(), on_gpu: false };
        }
        // Looks are keyed by the frame's own source time, as the trackers saw it.
        let Some(Shot { frame: f, start: at, .. }) = frames.first() else { return black() };
        Frame { rgba: comp::process(Cow::Borrowed(&f.rgba), f.width, f.height, *at, seg.comp.as_deref(), seg.view, seg.grade.as_deref()), ..**f }
    }

    /// How many times smaller the picture may get and still be worth looking at.
    fn most(&self) -> usize {
        self.frames.iter().map(|s| s.frame.width.min(s.frame.height) / 240).max().unwrap_or(4).clamp(1, 4)
    }
}

/// `n` times smaller, each pixel the mean of the ones it stands for.
pub fn shrink(f: &Frame, n: usize) -> Frame {
    let (w, h) = (f.width / n, f.height / n);
    if w == 0 || h == 0 {
        return f.clone();
    }
    let mut rgba = vec![0u8; w * h * 4];
    comp::par_chunks(&mut rgba, w * 4, |y, row| {
        for (x, o) in row.chunks_exact_mut(4).enumerate() {
            let mut sum = [0u32; 4];
            for j in 0..n {
                let i = ((y * n + j) * f.width + x * n) * 4;
                f.rgba[i..i + n * 4].chunks_exact(4).for_each(|p| (0..4).for_each(|c| sum[c] += p[c] as u32));
            }
            (0..4).for_each(|c| o[c] = ((sum[c] as usize + n * n / 2) / (n * n)) as u8);
        }
    });
    Frame { width: w, height: h, rgba, on_gpu: f.on_gpu }
}

fn run(shared: &(Mutex<State>, Condvar), ctx: &egui::Context) {
    if let Err(e) = mf::init_thread() {
        shared.0.lock().unwrap().error = Some(format!("Media Foundation failed to start: {e}"));
        return;
    }
    let mut reels = Reels::new(Gpu::new().ok(), PREVIEW_WIDTH);
    // What the current frame shows (its file, stack and look), the source range it covers and how much smaller it is.
    let mut shown: Option<(Seg, i64, i64, usize)> = None;
    let mut raw: Option<Raw> = None;
    // How long the last picture's look took, as if at full size.
    let mut cost = std::time::Duration::ZERO;
    loop {
        let (seg, t, quick) = {
            let mut st = shared.0.lock().unwrap();
            loop {
                match want(&st.segs, st.t) {
                    Some((s, t)) => {
                        let same = |o: &Seg| o.path == s.path && o.stack == s.stack && (&o.comp, o.view, &o.grade) == (&s.comp, s.view, &s.grade);
                        if !matches!(&shown, Some((o, a, b, n)) if same(o) && *a <= t && t < *b && (*n == 1 || st.quick)) {
                            break (s.clone(), t, st.quick);
                        }
                        // Shown from the cache and left alone for a moment: decode it, so the first edit shows at once.
                        if s.cache && !raw.as_ref().is_some_and(|r| r.holds(s, t)) {
                            let (s, asked) = (s.clone(), t);
                            let (back, idle) = shared.1.wait_timeout(st, std::time::Duration::from_millis(250)).unwrap();
                            st = back;
                            if idle.timed_out() {
                                drop(st);
                                raw = Raw::load(&mut reels, &s, asked).ok();
                                st = shared.0.lock().unwrap();
                                if raw.is_none() {
                                    st = shared.1.wait(st).unwrap(); // it can't be decoded: wait for something else
                                }
                            }
                            continue;
                        }
                        st = shared.1.wait(st).unwrap();
                    }
                    None => st = shared.1.wait(st).unwrap(),
                }
            }
        };
        // Pictures on the way to a value aren't worth keeping, nor pushing others out for.
        let key = (seg.cache && !quick).then(|| cache::key(&seg)).flatten();
        // A cached frame needs no decode and no processing.
        let (frame, a, b, n) = if let Some((f, a, b)) = key.and_then(|k| CACHE.get(k, t)) {
            ((*f).clone(), a, b, 1)
        } else if seg.path.is_none() && seg.stack.is_none() {
            // A gap: one black frame covers every gap until a clip is shown again.
            (black(), i64::MIN, i64::MAX, 1)
        } else {
            if !raw.as_ref().is_some_and(|r| r.holds(&seg, t)) {
                raw = None;
                match Raw::load(&mut reels, &seg, t) {
                    Ok(r) => raw = Some(r),
                    Err(e) => {
                        shown = Some((seg, i64::MIN, i64::MAX, 1)); // don't retry until the request changes
                        shared.0.lock().unwrap().error = Some(e);
                        ctx.request_repaint();
                        continue;
                    }
                }
            }
            let Some(r) = &mut raw else { continue };
            // Never back up in size during one drag, or the picture would flicker between two.
            let last = shown.as_ref().map_or(1, |s| s.3);
            let n = if quick { (cost.div_duration_f32(QUICK).sqrt().ceil() as usize).max(last).clamp(1, r.most()) } else { 1 };
            let from = std::time::Instant::now();
            let out = r.show(&seg, t, n);
            cost = from.elapsed() * (n * n) as u32;
            if let Some(k) = key {
                CACHE.put(k, r.a, r.b.min(r.a + SEC), out.clone(), true);
            }
            (out, r.a, r.b, n)
        };
        shown = Some((seg, a, b, n));
        shared.0.lock().unwrap().frame = Some(frame);
        ctx.request_repaint();
    }
}

fn black() -> Frame {
    Frame { width: 16, height: 9, rgba: [0, 0, 0, 255].repeat(16 * 9), on_gpu: false }
}

/// The last frame before `end`, where the picture stops: a seek past it fails or finds nothing, so read up to
/// it from ever further back.
fn hold(o: &mut Open, end: i64) -> windows::core::Result<(Option<Frame>, i64, i64)> {
    for back in [SEC / 10, 2 * SEC, 20 * SEC] {
        o.dec.seek((end - back).max(0))?;
        o.ahead = None;
        if let (Some(f), start, _) = last_frame(o)? {
            o.held = Some((f.clone(), start));
            return Ok((Some(f), start, i64::MAX));
        }
    }
    Ok((None, end, i64::MAX))
}

/// Read on to the file's last frame.
fn last_frame(o: &mut Open) -> windows::core::Result<(Option<Frame>, i64, i64)> {
    let mut last = o.ahead.take();
    while let Some(s) = o.dec.read(VIDEO)? {
        last = Some(s);
    }
    o.last = None;
    let Some(s) = last else { return Ok((None, 0, i64::MAX)) };
    let frame = Frame { width: o.dec.width as usize, height: o.dec.height as usize, rgba: o.dec.to_rgba(&s)?, on_gpu: Decoder::on_gpu(&s) };
    Ok((Some(frame), s.time, i64::MAX))
}

/// The frames from `len` before `t` to the one after it, with their starts and ends.
fn near_stretch(o: &mut Open, t: i64, len: i64) -> windows::core::Result<Vec<(Arc<Frame>, i64, i64)>> {
    let (mut at, mut out) = ((t - len).max(0), Vec::new());
    loop {
        let (f, a, b) = present(o, at)?;
        let Some(f) = f else { return Ok(out) };
        out.push((f.into(), a, b));
        if a > t || b == i64::MAX {
            return Ok(out);
        }
        at = b;
    }
}

/// Decode the frame showing at source time `t`. Returns it with the range it covers.
fn present(o: &mut Open, t: i64) -> windows::core::Result<(Option<Frame>, i64, i64)> {
    if let Some((f, start)) = o.held.as_ref().filter(|h| t >= h.1) {
        return Ok((Some(f.clone()), *start, i64::MAX));
    }
    let end = o.dec.info.duration;
    if end > 0 && t >= end {
        return hold(o, end);
    }
    // Seek when going backwards or jumping far ahead; otherwise decode forward (normal playback).
    if o.last.is_none_or(|last| t < last || t > last + 2 * SEC) {
        o.dec.seek(t)?;
        o.ahead = None;
    }
    let mut cand = o.ahead.take().filter(|a| a.time <= t);
    loop {
        let Some(s) = o.dec.read(VIDEO)? else {
            o.last = None;
            break;
        };
        o.last = Some(s.time);
        if s.time > t {
            if cand.is_none() {
                cand = Some(s); // target is before the first frame: show the first one
            } else {
                o.ahead = Some(s);
            }
            break;
        }
        cand = Some(s);
    }
    // Nothing from here on: the sound is longer than the picture.
    let Some(c) = cand else { return hold(o, t) };
    let end = match (&o.ahead, o.last) {
        (Some(a), _) => a.time,
        (None, None) => i64::MAX, // end of stream: this frame holds forever
        (None, Some(_)) => c.time + c.duration.max(1),
    };
    let read = std::time::Instant::now();
    let rgba = o.dec.to_rgba(&c)?;
    let on_gpu = Decoder::on_gpu(&c);
    if on_gpu && read.elapsed() > SLOW_READ && o.slow < SLOW_LIMIT {
        o.slow += 1;
    }
    let frame = Frame { width: o.dec.width as usize, height: o.dec.height as usize, rgba, on_gpu };
    Ok((Some(frame), c.time.min(t), end.max(t + 1)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every timeline frame of a stack is that frame, wherever the stack starts on the timeline.
    #[test]
    fn stack_frames_follow_the_timelines() {
        for fps in [Fps(30, 1), Fps(30000, 1001), Fps(24, 1), Fps(60, 1)] {
            let stack = Stack { size: (64, 36), fps, phase: 0, layers: Vec::new() };
            // Starting 0.4 of a frame late: it's still the timeline's frames that count.
            let (one, late) = (fps.time_of(1), Stack { phase: fps.time_of(1) * 2 / 5, ..stack.clone() });
            assert!(late.moment(0) == 0 && (1..60).all(|n| late.moment(fps.time_of(n) - late.phase + one / 2) == fps.time_of(n) - late.phase));
            // At the very end the last frame stays.
            let seg = Seg { src_out: fps.time_of(50), stack: Some(Arc::new(stack.clone())), ..Seg::default() };
            let end = want(std::slice::from_ref(&seg), seg.src_out).unwrap().1;
            assert_eq!(stack.moment(end), fps.time_of(49));
            for start in 0..40 {
                for n in 0..90 {
                    let t = fps.time_of(start + n) - fps.time_of(start);
                    let (a, b) = stack.frame(t);
                    assert!(stack.moment(t) == fps.time_of(n) && a <= t && t < b, "{fps:?} {start}+{n}");
                    assert_eq!(stack.moment(b - 1), stack.moment(t));
                }
            }
        }
    }

    /// While a control is dragged a slow picture gets smaller, never wrong, and it's whole again when let go.
    #[test]
    fn quick_pictures_shrink_and_come_back() {
        let f = Frame { width: 5, height: 4, rgba: (0..20).flat_map(|i| [if i % 5 % 2 == 0 { 100 } else { 50 }, 0, 10, 255]).collect(), on_gpu: false };
        let s = shrink(&f, 2);
        assert_eq!((s.width, s.height, &s.rgba[..4], s.rgba.len()), (2, 2, &[75u8, 0, 10, 255][..], 16));

        let seg = |v: f32| {
            let mut c = Comp::new();
            c.add_effect(comp::Op::Blur { size: [v; 2], lock: true });
            c.add_effect(comp::Op::Fx(Fx::named("Bokeh Lights")));
            let look = Seg { path: Some(crate::decode::GENERATOR.into()), src_out: SEC, comp: Some(Arc::new(c)), ..Seg::default() };
            Seg { src_out: SEC, stack: Some(Arc::new(Stack { size: (1920, 1080), fps: Fps(30, 1), phase: 0, layers: vec![Layer { seg: look, ..Layer::default() }] })), ..Seg::default() }
        };
        let p = Player::new(egui::Context::default());
        let show = |v: f32, quick: bool| {
            p.request(vec![seg(v)], 0, quick);
            let t = std::time::Instant::now();
            loop {
                if let Some(f) = p.take_frame() {
                    return f.width;
                }
                assert!(t.elapsed().as_secs() < 20, "no picture: {:?}", p.take_error());
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };
        assert_eq!(show(10.0, false), 1920);
        let small = show(20.0, true);
        assert!((480..1920).contains(&small), "{small}");
        assert!(show(30.0, true) <= small, "it doesn't jump back up during a drag");
        assert_eq!(show(30.0, false), 1920, "the same value, let go");
    }

    #[test]
    fn a_range_of_a_program_keeps_its_timing() {
        let s = |p: Option<&str>, a, b| Seg { path: p.map(PathBuf::from), src_in: a, src_out: b, ..Seg::default() };
        // Timeline: clip x 0..10 (source 100..110), a gap 10..15, clip y 15..30 (source 0..15).
        let p = Program { video: vec![s(Some("x"), 100, 110), s(None, 0, 5), s(Some("y"), 0, 15)], audio: vec![vec![s(Some("x"), 100, 110)]] };
        let r = p.range(4, 20);
        assert_eq!(r.video, vec![s(Some("x"), 104, 110), s(None, 0, 5), s(Some("y"), 0, 5)]);
        assert_eq!(r.audio, vec![vec![s(Some("x"), 104, 110)]]);
        assert_eq!(r.duration(), 16);
        assert!(p.range(40, 50).video.is_empty() && p.range(5, 5).duration() == 0);
    }

    #[test]
    fn present_covers_forward_jump_and_backward_requests() {
        let dir = std::env::temp_dir().join("rustcut-test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("player.mp4");
        crate::export::tests::make_clip(&path, 3);
        let gpu = Gpu::new().ok();
        let mut open = Reels::new(gpu, PREVIEW_WIDTH);
        let has_gpu = open.gpu.is_some();
        let frame = SEC / 30;
        // forward frame steps, a far jump, backwards, the last frame, then back to the start
        for t in [0, frame, 2 * frame, SEC / 2, 2 * SEC + 7 * frame, SEC / 10, 3 * SEC - 1, 0] {
            let (f, start, end) = { open.rest(); open.present(&path, t) }.unwrap();
            let f = f.expect("a frame");
            assert!(start <= t && t < end, "t={t} got {start}..{end}");
            assert_eq!(f.rgba.len(), f.width * f.height * 4);
        }
        // A file whose GPU frames come back slowly switches to the CPU and stays there.
        if has_gpu {
            let before = { open.rest(); open.present(&path, SEC) }.unwrap().0.unwrap();
            open.open.get_mut(&path).unwrap()[0].slow = SLOW_LIMIT;
            for t in [SEC + frame, 0, 2 * SEC] {
                let (f, start, end) = { open.rest(); open.present(&path, t) }.unwrap();
                let f = f.unwrap();
                assert!(!f.on_gpu && start <= t && t < end);
                assert_eq!((f.width, f.height), (before.width, before.height));
            }
        }
    }

    /// Backwards, slow, fast and frozen clips show the frames they should.
    #[test]
    fn other_speeds_show_the_right_frames() {
        let dir = std::env::temp_dir().join("rustcut-test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("speed.mp4");
        crate::export::tests::make_clip(&path, 3);
        let mut reels = Reels::new(Gpu::new().ok(), PREVIEW_WIDTH);
        let mut at = |rate: Rate, src_in: i64, n: i64| {
            let seg = Seg { path: Some(path.clone()), src_in, src_out: src_in + SEC, rate, ..Seg::default() };
            let stack = Stack { size: (640, 360), fps: Fps(30, 1), phase: 0, layers: vec![Layer { seg, ..Layer::default() }] };
            stack.fetch(&mut reels, Fps(30, 1).time_of(n)).unwrap()[0].start
        };
        let frame = |t: i64| Fps(30, 1).frame_of(t + SEC / 100);
        for n in 0..30 {
            assert_eq!(frame(at(Rate { speed: -1.0, from: 3 * SEC, ..Rate::default() }, SEC, n)), 59 - n);
            assert_eq!(frame(at(Rate { speed: -0.5, from: 3 * SEC, ..Rate::default() }, 0, n)), 89 - n / 2);
        }
        for n in 0..30 {
            assert_eq!(frame(at(Rate { speed: 0.5, ..Rate::default() }, 0, n)), n / 2);
            assert_eq!(frame(at(Rate { speed: 2.0, ..Rate::default() }, 0, n)), n * 2);
            assert_eq!(frame(at(Rate { speed: 0.0, from: 2 * SEC, ..Rate::default() }, 0, n)), 60);
        }
        // A ramp from half to double speed.
        let ramp = Rate::ramp(false, 3 * SEC, &[(0, 0.5), (2 * SEC, 2.0)], true, false);
        for n in 0..45 {
            let t = ramp.file(Fps(30, 1).time_of(n)) + SEC / 1000;
            assert_eq!(frame(at(ramp.clone(), 0, n)), Fps(30, 1).frame_of(t), "{n}");
        }
    }

    /// Layers, transitions and titles: what the viewer, the cache and a render all go through.
    #[test]
    fn stacks_show_layers_and_transitions() {
        use crate::comp::Op;
        let dir = std::env::temp_dir().join("rustcut-test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("stack.mp4");
        crate::export::tests::make_clip(&path, 3);
        let mut reels = Reels::new(Gpu::new().ok(), PREVIEW_WIDTH);
        let clip = |src_in| Layer { seg: Seg { path: Some(path.clone()), src_in, src_out: src_in + SEC, ..Seg::default() }, ..Layer::default() };
        let drawn = |op: Op| {
            let mut c = Comp::new();
            let (id, out) = (c.add(op, [0.0; 2]), c.output().unwrap());
            c.connect(id, out, 0);
            Layer { seg: Seg { path: Some(crate::decode::GENERATOR.into()), src_out: SEC, comp: Some(Arc::new(c)), ..Seg::default() }, ..Layer::default() }
        };
        let stack = |layers| Stack { size: (640, 360), fps: Fps(30, 1), phase: 0, layers };
        let mean = |i: &Img| i.px.iter().map(|p| p[1]).sum::<f32>() / i.px.len() as f32;
        let diff = |a: &Img, b: &Img| a.px.iter().zip(&b.px).map(|(a, b)| (a[1] - b[1]).abs()).sum::<f32>() / a.px.len() as f32;

        let frame = 2 * SEC / 30;
        let plain = stack(vec![clip(0)]).render(&mut reels, frame, 640, 360).unwrap();
        // A title only covers its letters.
        let title = drawn(Op::Text(crate::text::Text { text: "HI".into(), size: 0.4, bold: true, ..Default::default() }));
        let titled = stack(vec![clip(0), title]).render(&mut reels, frame, 640, 360).unwrap();
        assert_eq!(titled.px[..640], plain.px[..640]);
        assert!(titled.px.iter().filter(|p| **p == [1.0; 4]).count() > 1000 && diff(&titled, &plain) > 0.01);
        // An adjustment clip changes what's under it.
        let mut invert = Comp::new();
        invert.add_effect(Op::Invert);
        let adjust = Layer { adjust: true, seg: Seg { path: Some(crate::decode::GENERATOR.into()), comp: Some(Arc::new(invert)), ..Seg::default() }, ..Layer::default() };
        let negative = stack(vec![clip(0), adjust]).render(&mut reels, frame, 640, 360).unwrap();
        assert!((mean(&negative) - (1.0 - mean(&plain))).abs() < 0.01);
        // A dissolve between two parts of one file: each side keeps its own decoder.
        let cut = Layer { from: Some(Box::new((clip(0), Fx::named("Cross Dissolve"), 0, SEC))), ..clip(3 * SEC / 2) };
        let mixed = stack(vec![cut]);
        for n in [0, 3, 15, 27, 30] {
            let t = n * SEC / 30;
            let a = stack(vec![clip(0)]).render(&mut reels, t, 640, 360).unwrap();
            let b = stack(vec![clip(3 * SEC / 2)]).render(&mut reels, t, 640, 360).unwrap();
            let k = n as f32 / 30.0;
            let want = Img { px: a.px.iter().zip(&b.px).map(|(a, b)| std::array::from_fn(|i| a[i] + (b[i] - a[i]) * k)).collect(), ..a };
            assert!(diff(&mixed.render(&mut reels, t, 640, 360).unwrap(), &want) < 0.003, "frame {n}");
        }
        assert_eq!(reels.open[&path].len(), 2);
        // Past the source's end, and before its start, its edge frames hold.
        let end = stack(vec![clip(5 * SEC)]).render(&mut reels, 0, 640, 360).unwrap();
        let start = stack(vec![clip(-SEC)]).render(&mut reels, 0, 640, 360).unwrap();
        assert!(mean(&end) > 0.1 && diff(&start, &stack(vec![clip(0)]).render(&mut reels, 0, 640, 360).unwrap()) < 0.003);

        // Rendered to a file: a title over half of it, then the dissolve.
        let out = dir.join("stack-out.mp4");
        let seg = |s: Stack| Seg { src_out: SEC, stack: Some(Arc::new(s)), ..Seg::default() };
        let p = Program { video: vec![seg(stack(vec![clip(0), drawn(Op::Fx(Fx::named("Solid Color")))])), seg(mixed)], audio: vec![] };
        let set = crate::export::Settings { bitrate: 8_000_000, sound: crate::export::Sound::None, ..Default::default() };
        crate::export::export(&p, &out, &set, &Default::default(), &Default::default()).unwrap();
        let mut read = Reels::new(None, PREVIEW_WIDTH);
        let (f, ..) = read.present(&out, SEC / 2).unwrap();
        let f = f.unwrap();
        assert_eq!((f.width, f.height), (1280, 720), "the size of the first real picture");
        let blue = [0.15f32, 0.3, 0.6].map(|v| (v * 255.0) as i32);
        assert!((0..3).all(|i| (f.rgba[i] as i32 - blue[i]).abs() < 6), "{:?} vs {blue:?}", &f.rgba[..3]);
        assert!(read.present(&out, 2 * SEC - SEC / 30).unwrap().0.is_some());
    }
}
