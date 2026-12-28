//! Background decode thread for the viewer. The UI publishes (timeline, time);
//! this thread decodes the frame under that time and hands it back as RGBA.

use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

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
    /// Renders make it bigger first (`enhance::upscaled`); it's in a stack then.
    pub upscale: bool,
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
    /// A picture of another shape fills the frame, cut off at two sides, instead of fitting inside it.
    pub fill: bool,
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
        // The clip's own picture, not those of files its composition brings in.
        let whole = |l: &Layer, need: &Need, f: Arc<Frame>| if l.seg.upscale && need.path.is_none() { crate::enhance::upscaled(&f) } else { Ok(f) };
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
                    past[k] = Some(Shot { frame: f.map_or_else(|| Ok(black().into()), |f| whole(l, need, f))?, start, next: None });
                }
                return Ok(past[i].take().unwrap());
            }
            let (rate, at) = (&l.seg.rate, time(l, need));
            let shown = match rate.speed {
                s if need.pair => reels.present_pair(path, need.at + need.shift, s < 0.0),
                s if s < 0.0 => reels.present_back(path, at.max(0)).map(|(f, a, _)| (f, a, None)),
                // It keeps the frame before: a file slower than the timeline shows each one several times.
                _ => reels.present_slow(path, at.max(0), rate.is_slow() && rate.blend && rate.at(l.seg.src_in + t) < 1.0).map(|(f, a, _)| (f, a, None)),
            };
            let (f, start, next) = shown.map_err(|e| format!("{}: {e}", path.display()))?;
            // Before a source's first frame and past its last one, those frames hold.
            let next = next.map(|(f, b, k)| whole(l, need, f).map(|f| (f, b, k))).transpose()?;
            Ok(Shot { frame: f.map_or_else(|| Ok(black().into()), |f| whole(l, need, f))?, start, next })
        }).collect()
    }

    /// Put `fetch`'s frames together. Needs no decoder, so it can run on any thread.
    pub fn compose(&self, frames: &[Shot], t: i64, w: usize, h: usize) -> Img {
        self.flat(frames, t, w, h).map_or_else(|| self.layered(frames, t, w, h), |rgba| Img::from_rgba(&rgba, w, h))
    }

    /// The same as opaque bytes.
    pub fn compose_rgba(&self, frames: &[Shot], t: i64, w: usize, h: usize) -> Vec<u8> {
        let Some(mut rgba) = self.flat(frames, t, w, h) else { return self.layered(frames, t, w, h).to_rgba() };
        comp::par_chunks(&mut rgba, w * 4, |_, row| row.chunks_exact_mut(4).for_each(|p| p[3] = 255));
        rgba
    }

    /// `compose` straight to bytes (multiplied by their alpha), the quick way for clips that are only moved, cropped, faded and graded:
    /// None when there's none of those, or a layer needs more than being laid over the others.
    pub fn flat(&self, frames: &[Shot], t: i64, w: usize, h: usize) -> Option<Vec<u8>> {
        if self.layers.iter().any(|l| l.adjust || l.from.is_some() || l.blend != Blend::Normal) || self.bars(w, h).is_some() {
            return None;
        }
        let mut at = 0;
        let quick: Vec<Option<Quick>> = self.layers.iter().map(|l| {
            let n = l.needs(t).len();
            at += n;
            frames.get(at - n).filter(|_| n == 1).and_then(|s| l.quick(s, t, (w, h)))
        }).collect();
        if quick.iter().all(Option::is_none) {
            return None;
        }
        let (mut frames, mut out, clear) = (frames.iter(), vec![0u8; w * h * 4], Img { w, h, px: Vec::new() });
        for (l, q) in self.layers.iter().zip(quick) {
            let Some(q) = q else {
                let top = l.picture(&mut frames, t, &clear);
                comp::par_chunks(&mut out, w * 4, |y, row| {
                    for (o, p) in row.chunks_exact_mut(4).zip(&top.px[y * w..]) {
                        if p[3] > 0.0 {
                            (0..4).for_each(|c| o[c] = (p[c] * 255.0 + o[c] as f32 * (1.0 - p[3]) + 0.5) as u8);
                        }
                    }
                });
                continue;
            };
            let Some(shot) = frames.next() else { continue };
            let (f, g) = (&*shot.frame, l.seg.grade.as_deref().filter(|g| !g.is_identity()));
            match (g, q.grade) {
                (Some(g), Some(spot)) => {
                    let mut own = vec![0u8; w * h * 4];
                    q.lay.over(&f.rgba, f.width, &mut own, w);
                    comp::grade_bytes(&mut own, w, g, spot, q.at);
                    comp::par_chunks(&mut out, w * 4, |y, row| crate::motion::put(row, &own[y * w * 4..]));
                }
                (Some(g), None) => {
                    let mut own = f.rgba.clone();
                    comp::grade_bytes(&mut own, f.width, g, Spot::all(f.width, f.height), q.at);
                    q.lay.over(&own, f.width, &mut out, w);
                }
                _ => q.lay.over(&f.rgba, f.width, &mut out, w),
            }
        }
        Some(out)
    }

    /// A render of another shape gets bars around the timeline's frame: its pictures fill that, not the render.
    fn bars(&self, w: usize, h: usize) -> Option<Spot> {
        let inner = Spot::fit((self.size.0 as usize, self.size.1 as usize), (w, h));
        ((inner.w, inner.h) != (w, h) && !comp::same_shape((inner.w, inner.h), (w, h)) && self.layers.iter().any(|l| l.fill || l.from.as_ref().is_some_and(|f| f.0.fill))).then_some(inner)
    }

    pub fn layered(&self, frames: &[Shot], t: i64, w: usize, h: usize) -> Img {
        if let Some(inner) = self.bars(w, h) {
            return self.compose(frames, t, inner.w, inner.h).fit(w, h);
        }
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

    /// The size viewers show it at, `n` times smaller than usual.
    fn preview(&self, n: usize) -> (usize, usize) {
        let (w, h) = self.size;
        let k = (PREVIEW_WIDTH as f32 / w.max(1) as f32).min(1.0);
        let side = |v: u32| ((((v as f32 * k) as usize).max(2) & !1) / n).max(2);
        (side(w), side(h))
    }

    /// One finished viewer frame at `t`.
    pub fn show(&self, reels: &mut Reels, t: i64, small: usize) -> Result<(Frame, i64, i64), String> {
        let ((w, h), (a, b)) = (self.preview(small), self.frame(t));
        let t = self.moment(t);
        let rgba = self.compose_rgba(&self.fetch(reels, t)?, t, w, h);
        Ok((Frame { width: w, height: h, rgba, on_gpu: false }, a, b))
    }
}

/// How `Stack::flat` lays a clip.
struct Quick {
    lay: crate::motion::Lay,
    /// The moment its look is at.
    at: i64,
    /// Its grade goes over it once it's laid, this being where its frame is by then. None: before.
    grade: Option<Spot>,
}

impl Layer {
    /// Its picture is just the file's, moved, cropped, faded and graded.
    fn quick(&self, s: &Shot, t: i64, (w, h): (usize, usize)) -> Option<Quick> {
        if !self.filmed() || self.seg.view.is_some() || s.next.is_some() || self.comp().is_some_and(|c| c.stretches(None) || c.clips().next().is_some()) {
            return None;
        }
        let at = if self.seg.rate.speed == 0.0 { self.seg.src_in + t } else { s.start };
        let size = (s.frame.width, s.frame.height);
        let same = comp::same_shape(size, (w, h));
        let placed = !same && self.comp().is_some_and(Comp::is_placed);
        let room = if self.fill { comp::cover(size, (w, h)) } else { (w, h) };
        let mut lay = self.comp().map_or_else(|| Some(crate::motion::Lay::still(size)), |c| c.lay(size, at, placed.then_some(room)))?;
        let whole = !lay.moved && lay.crop == [0, size.0, 0, size.1];
        // Onto the frame: as `Img::fit` and `Img::fill` do.
        let onto = match (placed, self.fill) {
            (true, _) => [1., 0., -(((room.0 - w) / 2) as f64), 0., 1., -(((room.1 - h) / 2) as f64), 0., 0., 1.],
            _ if size == (w, h) => crate::track::IDENTITY,
            _ if lay.moved && !same => return None, // cut off at the edges of its own frame
            (_, fill) => {
                let (x, y, fw, fh) = if fill {
                    (-(((room.0 - w) / 2) as f64), -(((room.1 - h) / 2) as f64), room.0, room.1)
                } else {
                    let s = Spot::fit(size, (w, h));
                    (s.x as f64, s.y as f64, s.w, s.h)
                };
                let (kx, ky) = (fw as f64 / size.0 as f64, fh as f64 / size.1 as f64);
                [kx, 0., x + kx / 2.0 - 0.5, 0., ky, y + ky / 2.0 - 0.5, 0., 0., 1.]
            }
        };
        lay.px = crate::track::mul(&onto, &lay.px);
        let grade = match self.seg.grade.as_deref().filter(|g| !g.is_identity()) {
            Some(g) if !whole => {
                // Detail looks around each pixel, also beside its edges: `Img::graded` sees to that.
                if g.nodes().any(|n| n.detail != 0.0 && !n.off) || placed && self.fill || !placed && !same {
                    return None;
                }
                Some(if placed { Spot::fit(size, room) } else { Spot::all(w, h) })
            }
            _ => None,
        };
        Some(Quick { lay, at, grade })
    }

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
        // Filling the frame, the clip's own is the bigger one.
        let room = if self.fill { comp::cover(size, (w, h)) } else { (w, h) };
        let img = match self.comp() {
            Some(c) if placed => c.render_placed(size, pics, now, at, room).unwrap_or_else(|| Img::new(w, h)),
            Some(c) => c.render_with(size, pics, now, at, self.seg.view),
            _ => match pics.pop().map(|p| p.img) {
                Some(Source::Raw(f)) => Img::from_rgba(&f.rgba, f.width, f.height),
                Some(Source::Made(i)) => Rc::unwrap_or_clone(i),
                None => Img::new(w, h),
            },
        };
        let img = match &self.seg.grade {
            Some(g) if !g.is_identity() => {
                let spot = if placed { Spot::fit(size, room) } else { Spot::all(img.w, img.h) };
                img.graded(g, spot, at)
            }
            _ => img,
        };
        if self.fill { img.fill(w, h) } else { img.fit(w, h) }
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

/// How a viewer wants its pictures.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Way {
    /// A control is being dragged: the next picture soon matters more than every last pixel of it.
    pub quick: bool,
    /// Time runs on at normal speed, so the next pictures can be made ahead.
    pub playing: bool,
    /// The playback resolution: this many times smaller than usual (0 is 1). Left alone, a picture gets its full size.
    pub small: usize,
    /// While playing, looks that take too long are made smaller, so they keep up.
    pub keep_up: bool,
}

#[derive(Default)]
struct State {
    segs: Vec<Seg>,
    /// Forget what is shown.
    again: bool,
    /// Goes up when `segs` change.
    version: u64,
    t: i64,
    way: Way,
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

    pub fn request(&self, segs: Vec<Seg>, t: i64, way: Way) {
        let mut st = self.shared.0.lock().unwrap();
        let other = st.segs != segs;
        if other || (st.t, st.way) != (t, way) {
            if other {
                st.segs = segs;
                st.version += 1;
            }
            (st.t, st.way) = (t, way);
            self.shared.1.notify_one();
        }
    }

    /// A file is back: what couldn't be shown is worth another try.
    pub fn again(&self) {
        let mut st = self.shared.0.lock().unwrap();
        st.again = true;
        st.version += 1;
        self.shared.1.notify_one();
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

/// For the lookout: give up on the way to a frame once that number is reached (`Lookout::gone`), and until then leave the graphics
/// card's decoder to what's playing half of the time.
type Quit = (Arc<AtomicU64>, u64, std::time::Instant);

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
    used: std::time::Instant,
    quit: Option<Quit>,
}

/// This many decoders stay open however long ago they were used, others close after `UNUSED`: a 4K file takes over 200 MB.
const SPARE: usize = 6;
const UNUSED: std::time::Duration = std::time::Duration::from_secs(2);

/// Every open picture decoder. A file has more than one when several layers show different parts of it at once.
pub struct Reels {
    gpu: Option<Gpu>,
    max_width: u32,
    small: u32,
    open: HashMap<PathBuf, Vec<Open>>,
    quit: Option<Quit>,
}

impl Reels {
    pub fn new(gpu: Option<Gpu>, max_width: u32) -> Self {
        Self { gpu, max_width, small: 1, open: HashMap::new(), quit: None }
    }

    /// Decoding `n` times smaller than that.
    pub fn smaller(self, n: usize) -> Self {
        Self { small: n.max(1) as u32, ..self }
    }

    /// A new picture starts: every decoder is free again, and those not used for a while are closed.
    pub fn rest(&mut self) {
        self.open.values_mut().flatten().for_each(|o| o.busy = false);
        let mut used: Vec<_> = self.open.values().flatten().map(|o| o.used).collect();
        if used.len() > SPARE {
            used.sort_unstable();
            let oldest = used[used.len() - SPARE];
            self.open.values_mut().for_each(|l| l.retain(|o| o.used >= oldest || o.used.elapsed() < UNUSED));
            self.open.retain(|_, l| !l.is_empty());
        }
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
                list.push(Open::new(path, self.gpu.as_ref().filter(|_| !slow), (self.max_width, self.small), if slow { SLOW_LIMIT + 1 } else { 0 })?);
                list.len() - 1
            }
        };
        if list[i].slow == SLOW_LIMIT {
            // Past the limit the count stays above it, so the CPU decoder is kept.
            list[i] = Open::new(path, None, (self.max_width, self.small), SLOW_LIMIT + 1)?;
        }
        (list[i].busy, list[i].used, list[i].quit) = (true, std::time::Instant::now(), self.quit.clone());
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
    fn new(path: &Path, gpu: Option<&Gpu>, (max_width, n): (u32, u32), slow: u32) -> windows::core::Result<Self> {
        Ok(Self { dec: Decoder::open(path, gpu, VideoOut::Small { max_width, n }, false)?, last: None, ahead: None, slow, busy: false, held: None, back: Vec::new(), used: std::time::Instant::now(), quit: None })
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
    /// How many times smaller than usual they were decoded.
    level: usize,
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

    fn load(reels: &mut Reels, level: usize, seg: &Seg, t: i64) -> Result<Raw, String> {
        let of = Self::sources(seg, t);
        if let Some(stack) = &seg.stack {
            // As a render shows it: the clock that plays runs on between frames.
            let (a, b) = stack.frame(t);
            return Ok(Raw { of, a, b, frames: stack.fetch(reels, stack.moment(t))?, level, small: None });
        }
        let Some(path) = &seg.path else { return Err("Nothing to decode".into()) };
        reels.rest();
        let (f, a, b) = reels.present(path, t).map_err(|e| format!("{}: {e}", path.display()))?;
        // Sound-only files have no picture: black.
        Ok(Raw { of, a, b, frames: vec![Shot { frame: f.unwrap_or_else(black).into(), start: a, next: None }], level, small: None })
    }

    /// The finished picture, `n` times smaller than it was decoded.
    fn show(&mut self, seg: &Seg, t: i64, n: usize) -> Frame {
        if n > 1 && self.small.as_ref().is_none_or(|s| s.0 != n) {
            self.small = Some((n, self.frames.iter().map(|s| s.shrink(n)).collect()));
        }
        let frames = if n > 1 { self.small.as_ref().map_or(&self.frames, |s| &s.1) } else { &self.frames };
        if let Some(stack) = &seg.stack {
            let (w, h) = stack.preview(self.level * n);
            return Frame { width: w, height: h, rgba: stack.compose_rgba(frames, stack.moment(t), w, h), on_gpu: false };
        }
        // Looks are keyed by the frame's own source time, as the trackers saw it.
        let Some(Shot { frame: f, start: at, .. }) = frames.first() else { return black() };
        Frame { rgba: comp::process(Cow::Borrowed(&f.rgba), f.width, f.height, *at, seg.comp.as_deref(), seg.view, seg.grade.as_deref()), ..**f }
    }

    /// How long it's on screen, in seconds.
    fn up(&self) -> f32 {
        self.b.saturating_sub(self.a).clamp(SEC / 120, SEC / 24) as f32 / SEC as f32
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

/// A finished picture: what it shows (its file, stack and look), the source range it covers, how many times smaller than
/// usual it is, and what to add to its source time for the timeline's.
struct Shown {
    seg: Seg,
    a: i64,
    b: i64,
    n: usize,
    zero: i64,
}

impl Shown {
    fn fits(&self, s: &Seg, t: i64) -> bool {
        let o = &self.seg;
        self.a <= t && t < self.b && o.path == s.path && o.stack == s.stack && (&o.comp, o.view, &o.grade) == (&s.comp, s.view, &s.grade)
    }

    /// Where it begins on the timeline, or its segment does.
    fn begin(&self) -> i64 {
        self.a.max(self.seg.src_in) + self.zero
    }

    /// Where it ends on the timeline.
    fn end(&self) -> i64 {
        self.b.min(self.seg.src_out) + self.zero
    }
}

/// Pictures made ahead while playing: at most this many, and this many bytes.
const AHEAD: (usize, usize) = (8, 70 << 20);

/// This many of them are made side by side, each with its share of the threads: one that has to wait for a busy core holds up
/// only itself, and there's time to spare until it's its turn.
const MAKERS: usize = 4;

/// A picture made ahead, empty until it's finished.
struct Coming {
    shown: Shown,
    pic: Arc<OnceLock<Frame>>,
    bytes: usize,
}

impl Coming {
    fn done(&self) -> bool {
        self.pic.get().is_some()
    }
}

enum Job {
    Show,
    /// While playing: the picture after the last one begun.
    Ahead,
    /// While playing: the finished one at this place in the queue is due.
    Take(usize),
    /// Left alone for a moment: decode it whole, so the first edit shows at once, and show that if it was smaller.
    Whole,
}

/// This far ahead of the playhead, what isn't being decoded yet is opened and wound to its place on a thread of its own: that takes
/// up to seconds, and the pictures made ahead last for an eighth of one.
const LOOKOUT: i64 = 5 * SEC;
/// How finely it looks, and how many of them wait at most.
const STEP: i64 = SEC / 30;
const WAITING: usize = 4;

/// What was asked of the lookout: the segment, where in it, how many times smaller, whether to time its look, and its number.
struct Ask {
    seg: Seg,
    t: i64,
    level: usize,
    gauge: bool,
    id: u64,
    /// From here on it can't take its time.
    hurry: std::time::Instant,
}

/// What it has ready: its decoders, standing just after the frames they gave, those, and how long the look takes.
struct Ready {
    id: u64,
    open: HashMap<PathBuf, Vec<Open>>,
    raw: Option<Raw>,
    cost: Option<f32>,
}

/// Media Foundation's objects may be used from any thread that called `mf::init_thread`, by one at a time: these are handed over whole.
struct Handed<T>(T);
unsafe impl<T> Send for Handed<T> {}

impl<T> Handed<T> {
    fn get(self) -> T {
        self.0
    }
}

struct Lookout {
    ask: Sender<Ask>,
    ready: Receiver<Handed<Ready>>,
    /// The last number asked for, and the last one that's no use any more.
    last: u64,
    gone: Arc<AtomicU64>,
    /// Asked and not used yet, in order: the segment, where in it, the number, and when it plays.
    waiting: VecDeque<(Seg, i64, u64, i64)>,
    /// How far on the timeline it has looked, and whether what's there is being decoded by then.
    seen: Option<i64>,
    flows: bool,
}

impl Lookout {
    fn new(gpu: Option<Gpu>) -> Self {
        let ((ask, asked), (give, ready), gone) = (channel::<Ask>(), channel(), Arc::new(AtomicU64::new(0)));
        let (old, gpu) = (gone.clone(), Handed(gpu));
        std::thread::spawn(move || {
            let gpu = gpu.get();
            if mf::init_thread().is_err() {
                return;
            }
            comp::set_threads((comp::cores() / MAKERS).max(1));
            for a in asked {
                if a.id <= old.load(Ordering::Relaxed) {
                    continue;
                }
                let mut reels = Reels::new(gpu.clone(), PREVIEW_WIDTH).smaller(a.level);
                reels.quit = Some((old.clone(), a.id, a.hurry));
                let mut raw = Raw::load(&mut reels, a.level, &a.seg, a.t).ok();
                let cost = raw.as_mut().filter(|_| a.gauge).map(|r| {
                    let from = std::time::Instant::now();
                    r.show(&a.seg, a.t, 2);
                    r.small = None;
                    from.elapsed().as_secs_f32() * 4.0
                });
                if give.send(Handed(Ready { id: a.id, open: reels.open, raw, cost })).is_err() {
                    return;
                }
            }
        });
        Self { ask, ready, last: 0, gone, waiting: VecDeque::new(), seen: None, flows: true }
    }

    /// An edit, a jump or a stop: what was asked for is no use any more.
    fn forget(&mut self) {
        if self.seen.take().is_some() {
            self.gone.store(self.last, Ordering::Relaxed);
            self.waiting.clear();
            self.flows = true;
        }
    }
}

/// Whether the decoders that made `a` at `ta` go straight on to `b` at `tb`.
fn runs_on(a: &Seg, ta: i64, b: &Seg, tb: i64) -> bool {
    let places = |s: &Seg, t: i64| match (&s.stack, &s.path) {
        (None, Some(p)) => vec![(p.clone(), t)],
        _ => Raw::sources(s, t).into_iter().map(|(p, at, ..)| (p, at)).collect(),
    };
    let from = places(a, ta);
    places(b, tb).iter().filter(|(p, _)| !is_generator(p)).all(|(p, t)| from.iter().any(|(q, at)| p == q && (t - at).abs() < SEC / 5))
}

/// How long a look takes a maker at full size (seconds), and how many times smaller it's made so that playing keeps up.
#[derive(Clone, Copy)]
struct Heavy {
    cost: f32,
    n: usize,
}

impl Heavy {
    /// `frame`: how long a picture is up. The makers get three quarters of the time there is.
    fn need(cost: f32, frame: f32) -> usize {
        (cost / (frame * MAKERS as f32 * 0.75)).sqrt().ceil().max(1.0) as usize
    }

    fn new(cost: f32, frame: f32) -> Self {
        Self { cost, n: Self::need(cost, frame) }
    }

    /// Larger again only when there's plenty of time for it, or the picture would keep changing between two sizes.
    fn took(&mut self, cost: f32, frame: f32) {
        self.cost += (cost - self.cost) * 0.2;
        self.n = self.n.clamp(Self::need(self.cost, frame), Self::need(self.cost * 1.6, frame));
    }
}

struct Worker {
    gpu: Option<Gpu>,
    lookout: Option<Lookout>,
    heavy: Arc<Mutex<HashMap<u64, Heavy>>>,
    /// Decoders by how many times smaller than usual they decode.
    reels: HashMap<usize, Reels>,
    raw: Option<Raw>,
    /// How long the last picture's look took, as if at the size it was decoded.
    cost: std::time::Duration,
}

impl Worker {
    fn holds(&self, seg: &Seg, t: i64, level: usize) -> bool {
        self.raw.as_ref().is_some_and(|r| r.level <= level && r.holds(seg, t))
    }

    fn new() -> Self {
        Self { gpu: Gpu::new().ok(), lookout: None, heavy: Default::default(), reels: HashMap::new(), raw: None, cost: std::time::Duration::ZERO }
    }

    /// Have what plays within `LOOKOUT` opened in time: whatever begins there, and what comes after pictures from the cache.
    fn look_ahead(&mut self, segs: &[Seg], now: i64, level: usize) {
        let look = self.lookout.get_or_insert_with(|| Lookout::new(self.gpu.clone()));
        let end = (now + LOOKOUT).min(total(segs) - 2);
        // Left out, or in the cache by now.
        while let Some(w) = look.waiting.pop_front_if(|w| w.3 < now - SEC / 2) {
            look.gone.store(w.2, Ordering::Relaxed);
        }
        loop {
            let at = look.seen.map_or(now, |s| s.max(now));
            let Some((s, t)) = want(segs, at).filter(|_| at < end && look.waiting.len() < WAITING) else { return };
            let next = (at + STEP).min(at + s.src_out - t);
            let Some((s2, t2)) = want(segs, next) else { return };
            let key = cache::key(s2, level);
            let made = s2.path.is_none() && s2.stack.is_none() || s2.cache && key.is_some_and(|k| CACHE.find(k, t2).is_some());
            if !made && !(look.flows && (std::ptr::eq(s, s2) || runs_on(s, s.src_out - 1, s2, t2))) {
                // Between two steps the cached ones may have ended a little earlier.
                let t = (t2 - STEP).max(s2.src_in);
                let gauge = (s2.stack.is_some() || s2.comp.is_some() || s2.grade.is_some()) && key.is_some_and(|k| !self.heavy.lock().unwrap().contains_key(&k));
                look.last += 1;
                let hurry = std::time::Instant::now() + std::time::Duration::from_nanos((next - now - 3 * SEC / 2).max(0) as u64 * 100);
                look.waiting.push_back((s2.clone(), t, look.last, next));
                let _ = look.ask.send(Ask { seg: s2.clone(), t, level, gauge, id: look.last, hurry });
            }
            (look.seen, look.flows) = (Some(next), !made);
        }
    }

    /// Take over what the lookout has for `seg` at `t`, if it was asked for that; waits for it if it's still at it.
    fn relieve(&mut self, seg: &Seg, t: i64, level: usize) {
        let Some(look) = &mut self.lookout else { return };
        let Some(i) = look.waiting.iter().rposition(|(s, at, ..)| (*at..at + SEC).contains(&t) && s == seg) else { return };
        let Some((_, _, id, _)) = look.waiting.drain(..=i).next_back() else { return };
        // It answers in order; those before were passed by.
        look.gone.store(id - 1, Ordering::Relaxed);
        while let Ok(r) = look.ready.recv().map(Handed::get) {
            if r.id != id {
                continue;
            }
            let reels = self.reels.entry(level).or_insert_with(|| Reels::new(self.gpu.clone(), PREVIEW_WIDTH).smaller(level));
            for (path, mut open) in r.open {
                open.iter_mut().for_each(|o| (o.busy, o.used, o.quit) = (false, std::time::Instant::now(), None));
                reels.open.entry(path).or_default().append(&mut open);
            }
            if let (Some(c), Some(k), Some(raw)) = (r.cost, cache::key(seg, level), &r.raw) {
                self.heavy.lock().unwrap().entry(k).or_insert(Heavy::new(c, raw.up()));
            }
            self.raw = r.raw.or(self.raw.take());
            return;
        }
    }

    fn load(&mut self, seg: &Seg, t: i64, level: usize) -> Result<&mut Raw, String> {
        if !self.holds(seg, t, level) {
            self.relieve(seg, t, level);
        }
        if !self.holds(seg, t, level) {
            self.raw = None; // its memory first
            let reels = self.reels.entry(level).or_insert_with(|| Reels::new(self.gpu.clone(), PREVIEW_WIDTH).smaller(level));
            self.raw = Some(Raw::load(reels, level, seg, t)?);
        }
        self.raw.as_mut().ok_or_else(String::new)
    }

    /// Begin the picture at `t` on a thread of its own: `make` is called when it's finished, with how long it took. Decoding is done
    /// here, in order. The picture's place for the result, the range it covers, how many times smaller it is and its size in bytes.
    /// `keep_up`: smaller still if its look takes too long.
    fn begin(&mut self, seg: &Seg, t: i64, level: usize, keep_up: bool, made: impl FnOnce(std::time::Duration) + Send + 'static) -> Result<(Arc<OnceLock<Frame>>, i64, i64, usize, usize), String> {
        let pic = Arc::new(OnceLock::new());
        if seg.path.is_none() && seg.stack.is_none() {
            let _ = pic.set(black());
            return Ok((pic, i64::MIN, i64::MAX, 1, 0));
        }
        let from = std::time::Instant::now();
        let out = pic.clone();
        let go = |make: Box<dyn FnOnce() -> Frame + Send>| {
            std::thread::spawn(move || {
                comp::set_threads((comp::cores() / MAKERS).max(1));
                let _ = out.set(make());
                drop(out);
                made(from.elapsed());
            });
        };
        let look = cache::key(seg, level);
        let key = look.filter(|_| seg.cache);
        if let Some((f, a, b)) = key.and_then(|k| CACHE.find(k, t)) {
            go(Box::new(move || f.frame()));
            return Ok((pic, a, b, level, AHEAD.1 / AHEAD.0));
        }
        let r = self.load(seg, t, level)?;
        let (up, most) = (r.up(), r.most());
        let mut r = Raw { of: Vec::new(), frames: r.frames.clone(), small: None, ..*r };
        let heavy = self.heavy.clone();
        let small = look.filter(|_| keep_up).and_then(|k| heavy.lock().unwrap().get(&k).map(|h| h.n)).unwrap_or(1).min(most);
        let (a, b, n, bytes) = (r.a, r.b, r.level * small, r.frames.first().map_or(0, |s| s.frame.rgba.len()) / (small * small));
        let seg = seg.clone();
        go(Box::new(move || {
            let from = std::time::Instant::now();
            let f = r.show(&seg, t, small);
            if let Some(k) = look {
                let (cost, mut all) = (from.elapsed().as_secs_f32() * (small * small) as f32, heavy.lock().unwrap());
                all.entry(k).or_insert(Heavy::new(cost, up)).took(cost, up);
            }
            if let Some(k) = key.filter(|_| n == level) {
                CACHE.put(k, a, b.min(a + SEC), &f, true);
            }
            f
        }));
        Ok((pic, a, b, n, bytes))
    }

    /// The picture at `t` with the range it covers and how many times smaller it is. `last`: how much the one on screen is.
    fn picture(&mut self, seg: &Seg, t: i64, way: Way, last: usize) -> Result<(Frame, i64, i64, usize), String> {
        if seg.path.is_none() && seg.stack.is_none() {
            return Ok((black(), i64::MIN, i64::MAX, 1)); // a gap: one black frame covers it all
        }
        let (level, quick) = (way.small, way.quick);
        // Pictures on the way to a value aren't worth keeping, nor pushing others out for.
        let key = (seg.cache && !quick).then(|| cache::key(seg, level)).flatten();
        // A cached frame needs no decode and no processing.
        if let Some((f, a, b)) = key.and_then(|k| CACHE.get(k, t)) {
            return Ok((f, a, b, level));
        }
        let cost = self.cost;
        // Catching up while playing: no larger than those made ahead.
        let keep_up = cache::key(seg, level).filter(|_| way.playing && way.keep_up).and_then(|k| self.heavy.lock().unwrap().get(&k).map(|h| h.n)).unwrap_or(1);
        let r = self.load(seg, t, level)?;
        // Never back up in size during one drag, or the picture would flicker between two.
        let n = if quick { (cost.div_duration_f32(QUICK).sqrt().ceil() as usize).max(last.div_ceil(r.level)).clamp(1, r.most()) } else { keep_up.min(r.most()) };
        let from = std::time::Instant::now();
        let out = r.show(seg, t, n);
        let (a, b, n, cost, up) = (r.a, r.b, n * r.level, from.elapsed() * (n * n) as u32, r.up());
        self.cost = cost;
        // What the first ones made ahead go by: a maker has fewer threads.
        if let Some(k) = cache::key(seg, level) {
            self.heavy.lock().unwrap().entry(k).or_insert(Heavy::new(cost.as_secs_f32() * MAKERS as f32, up));
        }
        if let Some(k) = key.filter(|_| n == level) {
            CACHE.put(k, a, b.min(a + SEC), &out, true);
        }
        Ok((out, a, b, n))
    }
}

fn run(shared: &Arc<(Mutex<State>, Condvar)>, ctx: &egui::Context) {
    if let Err(e) = mf::init_thread() {
        shared.0.lock().unwrap().error = Some(format!("Media Foundation failed to start: {e}"));
        return;
    }
    let mut worker = Worker::new();
    let mut shown: Option<Shown> = None;
    let mut ahead: VecDeque<Coming> = VecDeque::new();
    // How long the last picture made ahead took, in ticks, and the playhead when it was last looked at.
    let (lag, mut was, mut looked) = (Arc::new(AtomicI64::new(0)), 0, std::time::Instant::now());
    // What's on screen isn't from before an edit or a jump.
    let mut current = false;
    // Timeline times that can't be decoded ahead, or whole: not tried again until something changes.
    let (mut version, mut blind, mut failed) = (0, None, None);
    loop {
        let (job, seg, t, zero, way) = {
            let mut st = shared.0.lock().unwrap();
            loop {
                if std::mem::take(&mut st.again) {
                    shown = None;
                }
                if st.version != version {
                    version = st.version;
                    (blind, failed) = (None, None);
                    current = false;
                }
                let way = Way { small: st.way.small.max(1), ..st.way };
                let end = total(&st.segs);
                let now = st.t.clamp(0, (end - 2).max(0)); // as `want` does
                let Some((s, t)) = want(&st.segs, now) else {
                    st = shared.1.wait(st).unwrap();
                    continue;
                };
                let steady = way.playing && !way.quick;
                // Not a jump if it's only this that took long.
                let passed = looked.elapsed().as_nanos() as i64 / 100;
                current &= now >= was && now - was < passed + SEC / 2;
                (was, looked) = (now, std::time::Instant::now());
                if !current || !steady {
                    ahead.clear();
                    worker.lookout.iter_mut().for_each(Lookout::forget);
                }
                let here = shown.as_ref().filter(|o| o.fits(s, t) && (o.n <= way.small || way.quick || steady && current));
                current |= here.is_some();
                if current && steady {
                    worker.look_ahead(&st.segs, now, way.small);
                }
                if steady {
                    ahead.retain(|c| c.done() || Arc::strong_count(&c.pic) > 1); // its thread failed
                    if let Some(i) = ahead.iter().rposition(|c| c.done() && c.shown.begin() <= now) {
                        break (Job::Take(i), s.clone(), t, now - t, way);
                    }
                }
                let last = shown.as_ref().filter(|_| current).map_or(i64::MIN, |o| o.end());
                // A little late while playing: what's coming is the quickest way back.
                if here.is_none() && !(steady && (!ahead.is_empty() || now >= last && last > now - SEC / 2)) {
                    break (Job::Show, s.clone(), t, now - t, way);
                }
                if steady {
                    let next = ahead.back().map_or_else(|| here.map_or(last, Shown::end), |c| c.shown.end());
                    // Late: leave out those that couldn't be there in time either.
                    let next = if here.is_none() { next.max(now + lag.load(Ordering::Relaxed)) } else { next };
                    let full = ahead.len() >= AHEAD.0 || ahead.iter().map(|c| c.bytes).sum::<usize>() >= AHEAD.1 || ahead.iter().filter(|c| !c.done()).count() >= MAKERS;
                    if !full && next < end - 1 && blind != Some(next)
                        && let Some((s, t)) = want(&st.segs, next)
                    {
                        break (Job::Ahead, s.clone(), t, next - t, way);
                    }
                } else if let Some(o) = here
                    && !way.quick && (s.path.is_some() || s.stack.is_some()) && (o.n > 1 || !worker.holds(s, t, 1)) && failed != Some(now) {
                    let asked = (Job::Whole, s.clone(), t, now - t, way);
                    let (back, idle) = shared.1.wait_timeout(st, std::time::Duration::from_millis(250)).unwrap();
                    if idle.timed_out() {
                        break asked;
                    }
                    st = back;
                    continue;
                }
                // Nothing to do: what a quick look over many clips opened is closed soon, not at the next picture.
                if worker.reels.values().any(|r| r.decoders() > SPARE) {
                    let (back, idle) = shared.1.wait_timeout(st, UNUSED).unwrap();
                    st = back;
                    if idle.timed_out() {
                        worker.reels.values_mut().for_each(Reels::rest);
                    }
                    continue;
                }
                st = shared.1.wait(st).unwrap();
            }
        };
        worker.reels.retain(|n, _| *n == 1 || *n == way.small);
        let new = |a, b, n| Shown { seg: seg.clone(), a, b, n, zero };
        let frame = match job {
            Job::Ahead => {
                let (shared, lag) = (shared.clone(), lag.clone());
                let made = move |took: std::time::Duration| {
                    lag.store(took.as_nanos() as i64 / 100, Ordering::Relaxed);
                    let _still = shared.0.lock(); // or it could be about to wait, and miss this
                    shared.1.notify_one();
                };
                match worker.begin(&seg, t, way.small, way.keep_up, made) {
                    Ok((pic, a, b, n, bytes)) => ahead.push_back(Coming { shown: new(a, b, n), pic, bytes }),
                    Err(_) => blind = Some(t + zero),
                }
                continue;
            }
            Job::Whole => {
                let Ok(raw) = worker.load(&seg, t, 1) else {
                    failed = Some(t + zero);
                    continue;
                };
                if shown.as_ref().is_none_or(|s| s.n == 1) {
                    continue;
                }
                shown = Some(new(raw.a, raw.b, 1));
                raw.show(&seg, t, 1)
            }
            Job::Take(i) => {
                let Some(c) = ahead.drain(..=i).next_back() else { continue };
                shown = Some(c.shown);
                let Some(f) = Arc::try_unwrap(c.pic).map_or_else(|p| p.get().cloned(), OnceLock::into_inner) else { continue };
                f
            }
            Job::Show => {
                ahead.clear();
                current = true;
                match worker.picture(&seg, t, way, shown.as_ref().map_or(1, |s| s.n)) {
                    Ok((f, a, b, n)) => {
                        shown = Some(new(a, b, n));
                        f
                    }
                    Err(e) => {
                        // Not again until it's asked for another moment, or half a second later while playing.
                        shown = Some(new(t, t + if way.playing { SEC / 2 } else { 1 }, 1));
                        failed = Some(t + zero);
                        shared.0.lock().unwrap().error = Some(e);
                        ctx.request_repaint();
                        continue;
                    }
                }
            }
        };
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
        if o.quit.as_ref().is_some_and(|(gone, id, _)| gone.load(Ordering::Relaxed) >= *id) {
            return Err(windows::Win32::Foundation::E_ABORT.into());
        }
        let from = std::time::Instant::now();
        let Some(s) = o.dec.read(VIDEO)? else {
            o.last = None;
            break;
        };
        if o.quit.as_ref().is_some_and(|q| from < q.2) {
            std::thread::sleep(from.elapsed());
        }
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
            p.request(vec![seg(v)], 0, Way { quick, ..Way::default() });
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

    /// Playing makes pictures ahead, across cuts and gaps, at the resolution asked for; stopping shows the full one.
    #[test]
    fn playing_reads_ahead_at_the_playback_resolution() {
        let dir = std::env::temp_dir().join("rustcut-test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("ahead.mp4");
        crate::export::tests::make_clip(&path, 3);
        let one = Fps(30, 1).time_of(1);
        let clip = |a: i64, b: i64, saturation: f32| Seg { path: Some(path.clone()), src_in: a * one, src_out: b * one, grade: Some(Arc::new(Grade { saturation, ..Grade::default() })), cache: saturation == 0.5, ..Seg::default() };
        let segs = vec![clip(60, 70, 1.5), clip(10, 25, 0.5), Seg { src_out: 5 * one, ..Seg::default() }, clip(0, 20, 1.2)];
        let mut truth = [1, 3].map(|n| Reels::new(Gpu::new().ok(), PREVIEW_WIDTH).smaller(n));
        let p = Player::new(egui::Context::default());
        let get = |t: i64, way: Way, width: usize| {
            p.request(segs.clone(), t, way);
            let from = std::time::Instant::now();
            loop {
                match p.take_frame() {
                    Some(f) if f.width == width => return f,
                    _ => assert!(from.elapsed().as_secs() < 20, "no picture at {t}: {:?}", p.take_error()),
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        };
        let mut off = |n: usize, t: i64, f: &Frame| {
            let (s, at) = want(&segs, t).unwrap();
            let reels = &mut truth[(n > 1) as usize];
            reels.rest();
            let (d, start, _) = reels.present(s.path.as_ref().unwrap(), at).unwrap();
            let d = d.unwrap();
            let want = comp::process(d.rgba.into(), d.width, d.height, start, None, None, s.grade.as_deref());
            let off = want.iter().zip(&f.rgba).map(|(a, b)| a.abs_diff(*b) as u64).sum::<u64>() as f64 / want.len() as f64;
            assert_eq!((f.width, f.height), (d.width, d.height), "{t}");
            off
        };
        // On a busy computer the one before may still come first.
        let mut right = |n: usize, t: i64, way: Way, width: usize| {
            let from = std::time::Instant::now();
            let mut f = get(t, way, width);
            while off(n, t, &f) >= 1.0 {
                assert!(way.playing && from.elapsed().as_secs() < 20, "{t}: off by {}", off(n, t, &f));
                if let Some(next) = p.take_frame() {
                    f = next;
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        };
        let full = truth_width(&path);
        for n in [1, 3] {
            let way = Way { playing: true, small: n, ..Way::default() };
            for i in (0..25).chain(30..50) {
                let t = i * one + one / 3;
                right(n, t, way, (full / n) & !1);
            }
            // Stopped where it is, then stepping: the full size comes by itself.
            let t = 49 * one + one / 3;
            if n > 1 {
                right(1, t, Way { playing: false, ..way }, full);
            }
            right(1, 32 * one, Way { playing: false, ..way }, full);
        }
    }

    /// A look too heavy to play is made smaller until it's stopped, and only if that's wanted.
    #[test]
    fn heavy_looks_keep_up() {
        assert_eq!([0.01, 0.06, 0.2, 5.0].map(|c| Heavy::new(c, 1.0 / 60.0).n), [1, 2, 2, 10]);
        let mut h = Heavy::new(0.06, 1.0 / 60.0);
        (0..50).for_each(|_| h.took(0.045, 1.0 / 60.0));
        assert_eq!(h.n, 2, "not back up for a hair");
        (0..50).for_each(|_| h.took(0.02, 1.0 / 60.0));
        assert_eq!(h.n, 1);
        let Some(path) = crate::ff::tests::make("heavy.mp4", &["-f", "lavfi", "-i", "testsrc2=size=1920x1080:rate=30", "-t", "3", "-pix_fmt", "yuv420p"]) else { return };
        let mut c = Comp::new();
        (0..12).for_each(|i| _ = c.add_effect(comp::Op::Blur { size: [5.0 + i as f32 / 10.0; 2], lock: true }));
        let segs = vec![Seg { path: Some(path), src_out: 3 * SEC, comp: Some(Arc::new(c)), ..Seg::default() }];
        for keep_up in [true, false] {
            let p = Player::new(egui::Context::default());
            p.request(segs.clone(), 0, Way { keep_up, ..Way::default() });
            let begun = std::time::Instant::now();
            while p.take_frame().is_none() {
                assert!(begun.elapsed().as_secs() < 20, "no picture: {:?}", p.take_error());
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            let (from, mut widths) = (std::time::Instant::now(), Vec::new());
            while from.elapsed().as_secs_f64() < 2.0 {
                p.request(segs.clone(), (from.elapsed().as_secs_f64() * SEC as f64) as i64, Way { playing: true, keep_up, ..Way::default() });
                widths.extend(p.take_frame().map(|f| f.width));
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            assert_eq!(widths.last().is_some_and(|w| *w < 1920), keep_up, "{widths:?}");
            p.request(segs.clone(), 2 * SEC, Way { keep_up, ..Way::default() });
            let mut last = 0;
            while last != 1920 {
                last = p.take_frame().map_or(last, |f| f.width);
                assert!(from.elapsed().as_secs() < 20, "{last}");
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        }
    }

    fn truth_width(path: &Path) -> usize {
        Decoder::open(path, None, VideoOut::Small { max_width: PREVIEW_WIDTH, n: 1 }, false).unwrap().width as usize
    }

    /// How long a frame takes at each playback resolution, and what the render cache makes of it.
    #[test]
    #[ignore]
    fn playback_speed() {
        mf::init_thread().unwrap();
        let film = |name: &str, size: &str| crate::ff::tests::make(name, &["-f", "lavfi", "-i", &format!("mandelbrot=size={size}:rate=30"), "-vf", "noise=alls=8:allf=t", "-t", "3", "-c:v", "libx264", "-preset", "veryfast", "-crf", "20", "-pix_fmt", "yuv420p"]).unwrap();
        for (name, path) in [("1080p", film("play-hd.mp4", "1920x1080")), ("4K", film("play-4k.mp4", "3840x2160"))] {
            let grade = Some(Arc::new(Grade { saturation: 1.2, contrast: 1.1, ..Grade::default() }));
            let blur = || { let mut c = Comp::new(); c.add_effect(comp::Op::Blur { size: [12.0; 2], lock: true }); Some(Arc::new(c)) };
            let seg = |grade, comp| Seg { path: Some(path.clone()), src_out: 3 * SEC, grade, comp, ..Seg::default() };
            for (look, seg) in [("plain", seg(None, None)), ("graded", seg(grade.clone(), None)), ("graded, blurred", seg(grade.clone(), blur()))] {
                print!("{name} {look:16}");
                for n in 1..=4 {
                    let mut w = Worker::new();
                    let mut took: Vec<f64> = (0..60).map(|i| {
                        let from = std::time::Instant::now();
                        w.picture(&seg, i * SEC / 30 + 1000, Way { small: n, ..Way::default() }, 1).unwrap();
                        from.elapsed().as_secs_f64() * 1000.0
                    }).skip(5).collect();
                    took.sort_by(f64::total_cmp);
                    print!("   1/{n}: {:5.1} ms", took[took.len() / 2]);
                }
                println!();
            }
            let mut w = Worker::new();
            let (f, ..) = w.picture(&seg(grade, None), SEC, Way { small: 1, ..Way::default() }, 1).unwrap();
            let from = std::time::Instant::now();
            let packs: Vec<_> = (0..20).map(|_| crate::pack::Packed::new(&f)).collect();
            let packed = from.elapsed() / 20;
            let from = std::time::Instant::now();
            packs.iter().for_each(|p| assert!(p.frame().rgba == f.rgba));
            println!("{name} cached: {:.1} MB instead of {:.1}, packed in {packed:?}, read and compared in {:?}", packs[0].bytes() as f64 / 1e6, f.rgba.len() as f64 / 1e6, from.elapsed() / 20);
        }
    }

    /// The quick way to lay clips over each other gives what the long one does.
    #[test]
    fn quick_pictures_match_the_long_way() {
        let mut seed = 7u32;
        let mut dice = move |a: f32, b: f32| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            a + (b - a) * (seed >> 8) as f32 / (1 << 24) as f32
        };
        // Soft colours: where fine detail is shrunk, both average it, but not over the same samples.
        let frame = |w: usize, h: usize, k: f32| Shot { frame: Frame { width: w, height: h, on_gpu: false, rgba: (0..w * h).flat_map(|i| {
            let (x, y) = ((i % w) as f32 / w as f32, (i / w) as f32 / h as f32);
            [128.0 + 100.0 * (x * 9.0 * k).sin(), 128.0 + 100.0 * (y * 7.0 + k).cos(), 60.0 + 150.0 * x * y, 255.0].map(|v| v as u8)
        }).collect() }.into(), start: SEC, next: None };
        let mut quick = 0;
        for n in 0..240 {
            let (w, h) = [(320, 180), (180, 320), (200, 200)][n % 3];
            let fill = n % 7 == 0;
            let mut shots = Vec::new();
            let layers: Vec<Layer> = (0..1 + n % 3).map(|i| {
                let size = [(320, 180), (160, 90), (240, 240), (480, 270)][dice(0.0, 3.99) as usize];
                shots.push(frame(size.0, size.1, 1.0 + i as f32));
                let mut c = Comp::new();
                let id = c.inspector();
                let mut f = comp::ClipFx::default();
                if dice(0.0, 1.0) < 0.7 {
                    f.xform = comp::Xform { center: [dice(0.3, 0.7), dice(0.3, 0.7)], size: dice(0.6, 1.8), angle: if dice(0.0, 1.0) < 0.5 { 0.0 } else { dice(-40.0, 40.0) }, flip_h: dice(0.0, 1.0) < 0.3, ..Default::default() };
                }
                if dice(0.0, 1.0) < 0.3 {
                    f.crop = [0.1, 0.2, 0.05, 0.3];
                }
                f.opacity = if dice(0.0, 1.0) < 0.3 { 0.6 } else { 1.0 };
                c.node_mut(id).unwrap().op = comp::Op::Inspector(f);
                let c = if dice(0.0, 1.0) < 0.3 { c.with_fade([0, 3 * SEC, 9 * SEC, 0]) } else { c };
                let grade = (dice(0.0, 1.0) < 0.4).then(|| Arc::new(Grade { saturation: 1.3, contrast: 1.1, ..Grade::default() }));
                let from = (dice(0.0, 1.0) < 0.8).then(|| Arc::new(c));
                Layer { seg: Seg { path: Some("a.mp4".into()), src_in: SEC, src_out: 5 * SEC, comp: from, grade, ..Seg::default() }, fill, ..Layer::default() }
            }).collect();
            let one = layers.len() == 1 && (shots[0].frame.width, shots[0].frame.height) == (w, h);
            let stack = Stack { size: (w as u32, h as u32), fps: Fps(30, 1), phase: 0, layers };
            let Some(fast) = stack.flat(&shots, 0, w, h) else { continue };
            quick += 1;
            let slow = stack.layered(&shots, 0, w, h);
            let near = |a: &[u8], b: &[u8], what: &str| {
                let mean = a.iter().zip(b).map(|(a, b)| a.abs_diff(*b) as u32).sum::<u32>() as f32 / a.len() as f32;
                // Edges may be a pixel softer or sharper, and where two meet the one below shows more or less: what counts is that the value is there, right beside if need be.
                let far = |x: usize, y: usize, c: usize| {
                    let v = a[(y * w + x) * 4 + c];
                    let by = |f: fn(u8, u8) -> u8| (0..25).map(|i| b[((y + i / 5 - 2) * w + x + i % 5 - 2) * 4 + c]).reduce(f).unwrap();
                    v.saturating_sub(by(u8::max)).max(by(u8::min).saturating_sub(v))
                };
                let far: Vec<_> = (2..h - 2).flat_map(|y| (2..w - 2).flat_map(move |x| (0..4).map(move |c| (x, y, c)))).map(|(x, y, c)| (far(x, y, c), x, y, c)).filter(|f| f.0 > 4).collect();
                let sizes: Vec<_> = shots.iter().map(|s| (s.frame.width, s.frame.height)).collect();
                // Away from the edges, where a shrunken picture covers a little more of its outermost pixels.
                let inside: Vec<i64> = a.chunks_exact(4).zip(b.chunks_exact(4)).filter(|(a, b)| a[3].abs_diff(b[3]) < 2).flat_map(|(a, b)| (0..3).map(|c| a[c] as i64 - b[c] as i64)).collect();
                let shift = inside.iter().sum::<i64>() as f32 / inside.len() as f32;
                assert!(shift.abs() < 0.4, "{what} {n} is {shift} brighter");
                assert!(mean < 2.0 && far.len() < w * h / 100, "{what} {n}: mean {mean}, {} far off: {:?} {sizes:?} in {w}x{h} {:?}", far.len(), &far[..far.len().min(6)], stack.layers.iter().map(|l| (l.seg.comp.as_ref().map(|c| c.nodes.iter().map(|n| n.op.clone()).collect::<Vec<_>>()), l.seg.grade.is_some())).collect::<Vec<_>>());
            };
            near(&fast, &slow.to_clear_rgba(), "stack");
            // By itself, as a viewer and a render show a clip of the timeline's shape.
            if one && let Some(c) = &stack.layers[0].seg.comp {
                let f = &shots[0].frame;
                near(&comp::process(Cow::Borrowed(&f.rgba), w, h, SEC, Some(c), None, None), &c.render(Img::from_rgba(&f.rgba, w, h), SEC, None).to_rgba(), "clip");
            }
        }
        assert!(quick > 150, "{quick}");
    }

    /// A clip alone is graded like a layer: before it fades, shrinks or is cropped, so the black around it stays black.
    #[test]
    fn grades_leave_the_black_around_a_clip_alone() {
        let (w, h) = (320, 180);
        let rgba: Vec<u8> = (0..w * h).flat_map(|i| [(i % w * 200 / w) as u8, (i / w) as u8, 90, 255]).collect();
        let shot = Shot { frame: Frame { width: w, height: h, on_gpu: false, rgba: rgba.clone() }.into(), start: SEC, next: None };
        let look = |f: comp::ClipFx, more: Option<comp::Op>| {
            let mut c = Comp::new();
            let id = c.inspector();
            c.node_mut(id).unwrap().op = comp::Op::Inspector(f);
            if let Some(op) = more {
                c.add_effect(op);
            }
            c
        };
        let small = || comp::ClipFx { xform: comp::Xform { size: 0.5, ..Default::default() }, ..Default::default() };
        let cropped = comp::ClipFx { crop: [0.2; 4], ..Default::default() };
        let half = comp::ClipFx { opacity: 0.5, ..Default::default() };
        let glow = comp::Op::Invert;
        let cases = [("small", look(small(), None), true), ("cropped", look(cropped, None), true), ("half there", look(half, None), false), ("inverted", look(small(), Some(glow)), true), ("faded out", look(Default::default(), None).with_fade([SEC, 2 * SEC, 9 * SEC, 0]), true)];
        for (what, c, black) in cases {
            for detail in [0.0, 0.5] {
                let g = Grade { lift: [0.05, 0.0, 0.0, 0.2], detail, ..Grade::default() };
                let one = comp::process(Cow::Borrowed(&rgba), w, h, SEC, Some(&c), None, Some(&g));
                let layer = Layer { seg: Seg { path: Some("a.mp4".into()), src_in: SEC, src_out: 5 * SEC, comp: Some(Arc::new(c.clone())), grade: Some(Arc::new(g)), ..Seg::default() }, ..Layer::default() };
                let stack = Stack { size: (w as u32, h as u32), fps: Fps(30, 1), phase: 0, layers: vec![layer] };
                let layered = stack.layered(std::slice::from_ref(&shot), 0, w, h).to_rgba();
                let mean = one.iter().zip(&layered).map(|(a, b)| a.abs_diff(*b) as u32).sum::<u32>() as f32 / one.len() as f32;
                assert!(mean < 1.0, "{what}, detail {detail}: {mean} from a layer");
                assert_eq!(one[..3] == [0; 3], black, "{what}: {:?}", &one[..4]);
                assert!(one.chunks_exact(4).all(|p| p[3] == 255));
            }
        }
    }

    /// Where the time goes for a clip that's only moved a little, at 60 frames a second; then how many of them a playing viewer shows.
    #[test]
    #[ignore]
    fn moved_clip_speed() {
        mf::init_thread().unwrap();
        let ms = |t: std::time::Instant| t.elapsed().as_secs_f64() * 1000.0;
        let mid = |v: &mut Vec<f64>| { v.sort_by(f64::total_cmp); (v[v.len() / 2], v[v.len() * 95 / 100]) };
        let film = |name: &str, size: &str| crate::ff::tests::make(name, &["-f", "lavfi", "-i", &format!("mandelbrot=size={size}:rate=60"), "-vf", "noise=alls=8:allf=t", "-t", "5", "-c:v", "libx264", "-preset", "veryfast", "-crf", "20", "-pix_fmt", "yuv420p"]).unwrap();
        let path = film("play-hd60.mp4", "1920x1080");
        let moved = |size: f32, angle: f32| {
            let mut c = Comp::new();
            let i = c.inspector();
            c.node_mut(i).unwrap().op = comp::Op::Inspector(comp::ClipFx { xform: comp::Xform { center: [0.52, 0.49], size, angle, ..Default::default() }, ..Default::default() });
            Some(Arc::new(c))
        };
        let tall = |comp| Seg { src_out: 5 * SEC, stack: Some(Arc::new(Stack { size: (1080, 1920), fps: Fps(60, 1), phase: 0, layers: vec![Layer { seg: Seg { path: Some(path.clone()), src_out: 5 * SEC, comp, ..Seg::default() }, ..Layer::default() }] })), ..Seg::default() };
        let seg = |comp| Seg { path: Some(path.clone()), src_out: 5 * SEC, comp, ..Seg::default() };
        let layer = |comp| Layer { seg: Seg { path: Some(path.clone()), src_out: 5 * SEC, comp, ..Seg::default() }, ..Layer::default() };
        let over = Seg { src_out: 5 * SEC, stack: Some(Arc::new(Stack { size: (1920, 1080), fps: Fps(60, 1), phase: 0, layers: vec![layer(None), layer(moved(0.5, 0.0))] })), ..Seg::default() };
        let mut blurred = Comp::clone(moved(1.1, 0.0).as_deref().unwrap());
        blurred.add_effect(comp::Op::Blur { size: [12.0; 2], lock: true });
        let blurred = Some(Arc::new(blurred));
        for (name, seg) in [("plain", seg(None)), ("bigger", seg(moved(1.1, 0.0))), ("smaller, turned", seg(moved(0.8, 5.0))), ("bigger, tall timeline", tall(moved(1.6, 0.0))), ("small over another", over), ("bigger, blurred", seg(blurred))] {
            let mut w = Worker::new();
            let (mut load, mut show, mut keep, mut draw) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
            for i in 0..60 {
                let t = Fps(60, 1).time_of(i) + 1000;
                let from = std::time::Instant::now();
                let r = w.load(&seg, t, 1).unwrap();
                load.push(ms(from));
                let from = std::time::Instant::now();
                let f = r.show(&seg, t, 1);
                show.push(ms(from));
                let from = std::time::Instant::now();
                std::hint::black_box(crate::pack::Packed::new(&f));
                keep.push(ms(from));
                let from = std::time::Instant::now();
                std::hint::black_box(crate::monitor::image(&f));
                draw.push(ms(from));
            }
            println!("{name:22} decode {:.1?}  look {:.1?}  pack {:.1?}  to texture {:.1?} ms (middle, 95%)", mid(&mut load), mid(&mut show), mid(&mut keep), mid(&mut draw));
            drop(w);
            // By itself, and beside programs that keep most of the processor busy.
            for busy in [0, 12] {
                let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
                for _ in 0..busy {
                    let stop = stop.clone();
                    std::thread::spawn(move || while !stop.load(Ordering::Relaxed) { std::hint::spin_loop() });
                }
                let p = Player::new(egui::Context::default());
                let segs = vec![Seg { cache: true, ..seg.clone() }];
                p.request(segs.clone(), 0, Way { playing: true, keep_up: true, ..Way::default() });
                std::thread::sleep(std::time::Duration::from_millis(700));
                let (from, mut shown) = (std::time::Instant::now(), 0);
                while from.elapsed().as_secs_f64() < 3.0 {
                    p.request(segs.clone(), (from.elapsed().as_secs_f64() * SEC as f64) as i64, Way { playing: true, keep_up: true, ..Way::default() });
                    shown += p.take_frame().is_some() as i32;
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
                println!("   {busy} threads busy with something else: {:.1} frames a second shown", shown as f64 / 3.0);
                stop.store(true, Ordering::Relaxed);
                CACHE.clear();
            }
        }
    }

    /// Cuts between files, and within one, with their nearest whole picture far back: how long one picture stays up at most.
    #[test]
    #[ignore]
    fn cut_speed() {
        mf::init_thread().unwrap();
        let film = |name: &str, size: &str, gop: &str| crate::ff::tests::make(name, &["-f", "lavfi", "-i", &format!("testsrc2=size={size}:rate=60"), "-vf", if size == "1920x1080" { "noise=alls=8:allf=t" } else { "null" }, "-t", "10", "-c:v", "libx264", "-preset", "veryfast", "-g", gop, "-sc_threshold", "0", "-crf", "20", "-pix_fmt", "yuv420p"]).unwrap();
        // As most programs write them, and with a single whole picture at the start.
        for (gop, tag) in [("250", "usual"), ("600", "worst")] {
        println!("{tag}:");
        let (hd, k4) = (film(&format!("cut-hd-{gop}.mp4"), "1920x1080", gop), film(&format!("cut-4k-clean-{gop}.mp4"), "3840x2160", gop));
        let copies = |p: &PathBuf| -> Vec<PathBuf> {
            (0..5).map(|i| {
                let to = p.with_extension(format!("{i}.mp4"));
                std::fs::copy(p, &to).unwrap();
                to
            }).collect()
        };
        for (name, files, len) in [("one 1080p file", vec![hd.clone()], SEC), ("five 1080p files", copies(&hd), SEC), ("half a second each", copies(&hd), SEC / 2), ("five 4K files", copies(&k4), SEC), ("4K, 3 seconds each", copies(&k4), 3 * SEC)] {
            let segs: Vec<Seg> = (0..10 * SEC / len.max(SEC)).map(|i| {
                let at = (i * 37 % 70) * SEC / 10;
                Seg { path: Some(files[i as usize % files.len()].clone()), src_in: at, src_out: at + len, ..Seg::default() }
            }).collect();
            let p = Player::new(egui::Context::default());
            p.request(segs.clone(), 0, Way { playing: true, keep_up: true, ..Way::default() });
            std::thread::sleep(std::time::Duration::from_millis(1500));
            while p.take_frame().is_none() {}
            let (from, mut last, mut waits) = (std::time::Instant::now(), std::time::Instant::now(), Vec::new());
            while (from.elapsed().as_secs_f64() * SEC as f64) < (total(&segs) - SEC / 10) as f64 {
                p.request(segs.clone(), (from.elapsed().as_secs_f64() * SEC as f64) as i64, Way { playing: true, keep_up: true, ..Way::default() });
                if p.take_frame().is_some() {
                    waits.push(last.elapsed().as_millis());
                    last = std::time::Instant::now();
                }
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            let count = waits.len();
            waits.sort_unstable();
            println!("{name:20} {:.1} pictures a second, longest waits {:?} ms", count as f64 / from.elapsed().as_secs_f64(), waits.iter().rev().take(8).collect::<Vec<_>>());
            p.request(Vec::new(), 0, Way::default()); // its lookout stops
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
        }
    }

    /// What takes memory: many files, scrubbing, playing on, sound.
    #[test]
    #[ignore]
    fn memory_use() {
        mf::init_thread().unwrap();
        let mb = || {
            let ask = format!("[int]((Get-Process -Id {}).PrivateMemorySize64/1MB)", std::process::id());
            let out = std::process::Command::new("powershell").args(["-NoProfile", "-Command", &ask]).output().unwrap();
            String::from_utf8_lossy(&out.stdout).trim().parse::<i64>().unwrap()
        };
        let film = crate::ff::tests::make("memory-4k.mp4", &["-f", "lavfi", "-i", "testsrc2=size=3840x2160:rate=30", "-f", "lavfi", "-i", "sine=440", "-t", "4", "-c:v", "libx264", "-preset", "veryfast", "-pix_fmt", "yuv420p", "-c:a", "aac"]).unwrap();
        let files: Vec<PathBuf> = (0..11).map(|i| {
            let p = film.with_file_name(format!("memory-{i}.mp4"));
            std::fs::copy(&film, &p).unwrap();
            p
        }).collect();
        println!("start: {} MB", mb());
        let mut reels = Reels::new(Gpu::new().ok(), PREVIEW_WIDTH);
        for (i, f) in files.iter().enumerate() {
            reels.rest();
            reels.present(f, SEC).unwrap();
            if i % 5 == 0 { println!("{} files open: {} MB", i + 1, mb()); }
        }
        std::thread::sleep(std::time::Duration::from_secs(3));
        reels.rest();
        println!("rested, {} open: {} MB", reels.decoders(), mb());
        for round in 0..3 {
            for i in 0..12i64 {
                reels.rest();
                reels.present(&files[0], (i * 7919 % 110) * SEC / 30).unwrap();
            }
            println!("scrubbed {round}: {} MB", mb());
        }
        for round in 0..3 {
            for i in 0..60i64 {
                reels.rest();
                reels.present(&files[0], i * SEC / 30 + 1000).unwrap();
            }
            println!("played {round}: {} MB", mb());
        }
        drop(reels);
        println!("closed: {} MB", mb());
        let segs: Vec<Seg> = files.iter().map(|f| Seg { path: Some(f.clone()), src_out: SEC, ..Seg::default() }).collect();
        let (mut sources, mut open) = ([crate::audio::Source::new(segs, 0)], Vec::new());
        for i in 0..files.len() {
            crate::audio::mix(&mut sources, &mut open, 48000);
            if i % 5 == 0 { println!("sound of {} files: {} MB", i + 1, mb()); }
        }
        files.iter().for_each(|f| _ = std::fs::remove_file(f));
    }

    /// Decoders of files not shown for a while are closed, never those the picture needs.
    #[test]
    fn unused_decoders_are_closed() {
        let mut reels = Reels::new(None, 64);
        let long_ago = std::time::Instant::now().checked_sub(std::time::Duration::from_secs(60));
        let paths: Vec<PathBuf> = (0..10).map(|i| format!("{}{i}", crate::decode::GENERATOR).into()).collect();
        for p in &paths {
            reels.open.insert(p.clone(), vec![Open::new(Path::new(crate::decode::GENERATOR), None, (64, 1), 0).unwrap()]);
        }
        reels.rest();
        assert_eq!(reels.decoders(), 10, "just used");
        let Some(old) = long_ago else { return };
        paths[..7].iter().for_each(|p| reels.open.get_mut(p).unwrap()[0].used = old);
        reels.open.get_mut(&paths[0]).unwrap()[0].used = old - std::time::Duration::from_secs(1);
        reels.rest();
        assert!(reels.decoders() < 10 && !reels.open.contains_key(&paths[0]) && paths[7..].iter().all(|p| reels.open.contains_key(p)));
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
