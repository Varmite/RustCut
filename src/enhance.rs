//! Two networks that add to the picture, run like Smart Mask's by Windows ML on whatever graphics card there is:
//! Real-ESRGAN in AMD's own version makes a clip bigger with detail (renders and saved stills only), and RIFE makes
//! the pictures between two frames (the Time Stretcher).

use std::cell::Cell;
use std::sync::{Arc, Mutex};

use windows::AI::MachineLearning::{LearningModelDevice, LearningModelDeviceKind};
use windows::Win32::Foundation::E_FAIL;
use windows::core::{Error, Result};

use crate::comp::{Img, par_chunks};
use crate::flow::Look;
use crate::player::Frame;
use crate::smart::{In, Kit, Net, RIFE, UPSCALE, read};

fn load(kit: &Kit, kind: LearningModelDeviceKind, sizes: &[(&str, u32)]) -> Result<Net> {
    let file = std::fs::read(kit.dir().join(kit.main_file())).map_err(|e| Error::new(E_FAIL, e.to_string()))?;
    // RIFE stays in full precision: places in the picture need more than halves hold (half a pixel off at 1080p).
    let half = kind != LearningModelDeviceKind::Cpu && std::ptr::eq(kit, &UPSCALE);
    let file = if half { crate::onnx::to_half(&file).ok_or_else(|| Error::new(E_FAIL, "the model is damaged"))? } else { file };
    Net::sized(&file, &LearningModelDevice::Create(kind)?, half, sizes)
}

fn best(kit: &Kit, sizes: &[(&str, u32)]) -> Result<Net> {
    // Tests leave the graphics card alone.
    let gpu = if cfg!(test) { Err(E_FAIL.into()) } else { load(kit, LearningModelDeviceKind::DirectXHighPerformance, sizes) };
    gpu.or_else(|_| load(kit, LearningModelDeviceKind::Cpu, sizes))
}

// ---- bigger ------------------------------------------------------------------------------------

thread_local!(static FULL: Cell<bool> = const { Cell::new(false) });

/// Run `f` with upscaling on: what this thread decodes meanwhile is for a render or a saved picture. Viewers do without it, or
/// they'd show a frame every few seconds.
pub fn finished<T>(f: impl FnOnce() -> T) -> T {
    struct Back(bool);
    impl Drop for Back {
        fn drop(&mut self) {
            FULL.set(self.0);
        }
    }
    let _back = Back(FULL.replace(true));
    f()
}

/// The square the network takes, how many times bigger it comes out, and how much of each side only gives it a look around.
const SIDE: usize = 512;
const TIMES: usize = 4;
const EDGE: usize = 16;
/// No bigger than about 4K, or one frame with effects on it takes gigabytes.
pub const MOST: f64 = 4096.0 * 2304.0;

/// How big a `w`×`h` picture gets. None: it's as big as that already.
pub fn bigger(w: usize, h: usize) -> Option<(usize, usize)> {
    let k = (MOST / (w * h).max(1) as f64).sqrt().min(TIMES as f64);
    (k >= 1.2).then(|| ((w as f64 * k).round() as usize, (h as f64 * k).round() as usize))
}

/// `frame` as big as `bigger` says, or as it is in viewers.
pub fn upscaled(frame: &Arc<Frame>) -> std::result::Result<Arc<Frame>, String> {
    let Some((w, h)) = bigger(frame.width, frame.height).filter(|_| FULL.get()) else { return Ok(frame.clone()) };
    if !UPSCALE.installed() {
        return Err("AI Upscale needs its model: get it in Settings ▸ Downloads, or turn AI Upscale off in the inspector".into());
    }
    // The network, and the last pictures: a slower file shows each one several times, slow motion two by turns.
    type Kept = (Option<Net>, Vec<(Arc<Frame>, Arc<Frame>)>);
    static KEPT: Mutex<Kept> = Mutex::new((None, Vec::new()));
    let mut kept = KEPT.lock().unwrap_or_else(|p| p.into_inner());
    if let Some((_, big)) = kept.1.iter().find(|k| Arc::ptr_eq(&k.0, frame)) {
        return Ok(big.clone());
    }
    let mut make = || -> Result<Frame> {
        if kept.0.is_none() {
            kept.0 = Some(best(&UPSCALE, &[])?);
        }
        upscale(kept.0.as_ref().unwrap(), frame, w, h)
    };
    let big = make().map(Arc::new).map_err(|e| format!("AI Upscale: {}", e.message()));
    match &big {
        Ok(b) => {
            kept.1.insert(0, (frame.clone(), b.clone()));
            kept.1.truncate(4);
        }
        Err(_) => *kept = (None, Vec::new()), // the card may be gone: load it again next time
    }
    big
}

fn upscale(net: &Net, f: &Frame, w: usize, h: usize) -> Result<Frame> {
    let mut rgba = vec![255u8; w * h * 4];
    let mut input = vec![0f32; 3 * SIDE * SIDE];
    // How far the network's colours are from the picture's, by its pixels.
    let mut apart = Img::new(f.width, f.height);
    let core = SIDE - 2 * EDGE;
    let (kx, ky) = (f.width as f32 / w as f32, f.height as f32 / h as f32);
    for (y0, x0) in (0..f.height).step_by(core).flat_map(|y| (0..f.width).step_by(core).map(move |x| (y, x))) {
        // Past the picture's edge its last pixels go on.
        let at = |v: usize, start: usize, n: usize| (start + v).saturating_sub(EDGE).min(n - 1);
        par_chunks(&mut input, SIDE, |row, out| {
            let (c, y) = (row / SIDE, at(row % SIDE, y0, f.height));
            out.iter_mut().enumerate().for_each(|(x, o)| *o = f.rgba[(y * f.width + at(x, x0, f.width)) * 4 + c] as f32 / 255.0);
        });
        let n = SIDE as i64;
        let big = read(&net.run(&[("input", In::Data(&[1, 3, n, n], &input))], &["output"])?["output"])?;
        let side = SIDE * TIMES;
        if big.len() != 3 * side * side {
            return Err(Error::new(E_FAIL, "the model gave something else than a picture"));
        }
        par_chunks(&mut apart.px, f.width, |y, row| {
            if y / core != y0 / core {
                return;
            }
            for (x, o) in row.iter_mut().enumerate().skip(x0).take(core) {
                let (u, v) = ((x - x0 + EDGE) * TIMES, (y - y0 + EDGE) * TIMES);
                *o = std::array::from_fn(|c| if c == 3 { 0.0 } else {
                    let made: f32 = (0..TIMES * TIMES).map(|i| big[(c * side + v + i / TIMES) * side + u + i % TIMES]).sum();
                    f.rgba[(y * f.width + x) * 4 + c] as f32 - made / (TIMES * TIMES) as f32 * 255.0
                });
            }
        });
        // Each pixel of the result is the average of what it covers of the network's.
        let place = |v: usize, k: f32, start: usize| ((v as f32 * k - start as f32 + EDGE as f32) * TIMES as f32, ((v + 1) as f32 * k - start as f32 + EDGE as f32) * TIMES as f32);
        let mine = |v: usize, k: f32, start: usize| ((v as f32 + 0.5) * k) as usize / core == start / core;
        par_chunks(&mut rgba, w * 4, |y, row| {
            if !mine(y, ky, y0) {
                return;
            }
            let (top, bottom) = place(y, ky, y0);
            for (x, o) in row.chunks_exact_mut(4).enumerate().filter(|(x, _)| mine(*x, kx, x0)) {
                let (left, right) = place(x, kx, x0);
                let (mut sum, mut weight) = ([0f32; 3], 0.0);
                for v in top as usize..(bottom.ceil() as usize).min(side) {
                    let high = bottom.min(v as f32 + 1.0) - top.max(v as f32);
                    for u in left as usize..(right.ceil() as usize).min(side) {
                        let k = high * (right.min(u as f32 + 1.0) - left.max(u as f32));
                        (0..3).for_each(|c| sum[c] += k * big[(c * side + v) * side + u]);
                        weight += k;
                    }
                }
                (0..3).for_each(|c| o[c] = (sum[c] / weight * 255.0 + 0.5) as u8);
            }
        });
    }
    // Its detail stays, but the colours at large are the clip's own: it makes them a few levels lighter.
    let apart = crate::comp::blur(&apart, 4, 4);
    par_chunks(&mut rgba, w * 4, |y, row| {
        for (x, o) in row.chunks_exact_mut(4).enumerate() {
            let d = apart.sample(((x as f32 + 0.5) * kx - 0.5).clamp(0.0, (f.width - 1) as f32), ((y as f32 + 0.5) * ky - 0.5).clamp(0.0, (f.height - 1) as f32));
            (0..3).for_each(|c| o[c] = (o[c] as f32 + d[c] + 0.5) as u8);
        }
    });
    Ok(Frame { width: w, height: h, rgba, on_gpu: false })
}

// ---- in between --------------------------------------------------------------------------------

/// The picture `k` (0..1) of the way from `a` to `b`, by RIFE. None without its model, or when that fails.
pub fn between<T: Look>(a: &T, b: &T, k: f32) -> Option<Img> {
    // For the last two sizes: viewers and renders want different ones. shortcut: kept until the app closes, as Smart Mask's are.
    static KEPT: Mutex<Vec<([usize; 2], Net)>> = Mutex::new(Vec::new());
    // After a failure not again for every frame.
    static FAILED: Mutex<Option<[usize; 2]>> = Mutex::new(None);
    if !RIFE.installed() {
        return None;
    }
    let (w, h) = a.size();
    let size = [w, h].map(|n| n.next_multiple_of(64));
    let mut kept = KEPT.lock().unwrap_or_else(|p| p.into_inner());
    let mut failed = FAILED.lock().unwrap_or_else(|p| p.into_inner());
    if *failed == Some(size) {
        return None;
    }
    let mut make = || -> Result<Img> {
        let net = match kept.iter().position(|n| n.0 == size) {
            Some(i) => kept.remove(i),
            None => (size, best(&RIFE, &[("h", size[1] as u32), ("w", size[0] as u32)])?),
        };
        kept.insert(0, net);
        kept.truncate(2);
        interpolate(&kept[0].1, a, b, k, size)
    };
    let made = make().ok();
    if made.is_none() {
        kept.clear();
        *failed = Some(size);
    }
    made
}

fn interpolate<T: Look>(net: &Net, a: &T, b: &T, k: f32, [tw, th]: [usize; 2]) -> Result<Img> {
    let (w, h) = a.size();
    let [first, second] = [a, b].map(|p| {
        let mut v = vec![0f32; 3 * tw * th];
        par_chunks(&mut v, tw, |row, out| {
            let (c, y) = (row / th, (row % th).min(h - 1));
            out.iter_mut().enumerate().for_each(|(x, o)| *o = p.px(y * w + x.min(w - 1))[c].clamp(0.0, 1.0));
        });
        v
    });
    let shape = [1, 3, th as i64, tw as i64];
    let made = net.run(&[("img0", In::Data(&shape, &first)), ("img1", In::Data(&shape, &second)), ("timestep", In::Data(&[1, 1, 1, 1], &[k]))], &["frame"])?;
    let made = read(&made["frame"])?;
    if made.len() != first.len() || made.iter().step_by(997).any(|v| !v.is_finite()) {
        return Err(Error::new(E_FAIL, "the model gave something else than a picture"));
    }
    let mut out = Img::new(w, h);
    crate::comp::par_rows(&mut out.px, w, |y, row| {
        for (x, o) in row.iter_mut().enumerate() {
            // It knows nothing of transparency: that fades. Colours are multiplied by it, so they never go over.
            let i = y * w + x;
            let alpha = a.px(i)[3] * (1.0 - k) + b.px(i)[3] * k;
            *o = std::array::from_fn(|c| if c == 3 { alpha } else { made[(c * th + y) * tw + x].clamp(0.0, alpha) });
        }
    });
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A smooth picture with a disc at `x`.
    fn disc(w: usize, h: usize, x: f32) -> Frame {
        let rgba = (0..w * h).flat_map(|i| {
            let (px, py) = ((i % w) as f32, (i / w) as f32);
            let k = (13.0 - (px - x).hypot(py - h as f32 / 2.0)).clamp(0.0, 1.0);
            [40.0 + 180.0 * k, 60.0 + px / w as f32 * 80.0 * (1.0 - k), 90.0].map(|v| v as u8).into_iter().chain([255])
        }).collect();
        Frame { width: w, height: h, rgba, on_gpu: false }
    }

    fn off(a: &[u8], b: &[u8]) -> f32 {
        a.iter().zip(b).map(|(a, b)| a.abs_diff(*b) as f32).sum::<f32>() / a.len() as f32
    }

    #[test]
    fn sizes_stop_at_4k() {
        assert_eq!(bigger(640, 360), Some((2560, 1440)));
        let (w, h) = bigger(1920, 1080).unwrap();
        assert!((3840..=4096).contains(&w) && (w as f64 / h as f64 - 16.0 / 9.0).abs() < 0.002);
        assert_eq!(bigger(3840, 2160), None);
        let f = Arc::new(disc(64, 64, 32.0));
        assert!(Arc::ptr_eq(&f, &upscaled(&f).unwrap()), "viewers show it as it is");
    }

    /// On the processor. Skipped without the models.
    #[test]
    fn the_pictures_are_right() {
        crate::mf::init_thread().unwrap();
        if RIFE.installed() {
            let (a, b) = (disc(150, 100, 60.0), disc(150, 100, 84.0));
            let made = between(&a, &b, 0.5).expect("RIFE runs");
            let truth = disc(150, 100, 72.0);
            let (rife, fade) = (off(&made.to_rgba(), &truth.rgba), off(&crate::flow::between(&a, &b, 0.5, crate::flow::Fill::Blend).to_rgba(), &truth.rgba));
            println!("RIFE is off by {rife:.2}, fading by {fade:.2}");
            assert!(rife < 1.5 && rife * 2.0 < fade);
        } else {
            eprintln!("no RIFE model: skipped");
        }
        if UPSCALE.installed() {
            // Two squares wide, and the parts must meet.
            let f = Arc::new(disc(520, 40, 480.0));
            let big = finished(|| upscaled(&f)).unwrap();
            assert_eq!((big.width, big.height), (2080, 160));
            let small = Img::from_rgba(&big.rgba, big.width, big.height).fit(520, 40).to_rgba();
            println!("upscaled and shrunk again it's off by {:.2}", off(&small, &f.rgba));
            assert!(off(&small, &f.rgba) < 1.0);
            assert!(Arc::ptr_eq(&big, &finished(|| upscaled(&f)).unwrap()), "made once");
        } else {
            eprintln!("no upscaling model: skipped");
        }
    }

    /// A small picture in a big render, with AI Upscale and without. On the processor; skipped without the model or FFmpeg.
    #[test]
    fn renders_come_out_sharper() {
        use crate::export::{Codec, Settings, export};
        use crate::player::{Layer, Program, Seg, Stack};
        use crate::timeline::{Format, SEC};
        use std::sync::atomic::{AtomicBool, AtomicI64};
        if !UPSCALE.installed() || !crate::ff::installed() {
            return eprintln!("no upscaling model or FFmpeg: skipped");
        }
        crate::mf::init_thread().unwrap();
        let dir = std::env::temp_dir().join("rustcut-test").join("upscale");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (small, file) = (disc(160, 96, 80.0), dir.join("small.png"));
        crate::decode::save_picture(&file, 160, 96, &small.rgba).unwrap();
        let render = |upscale: bool| {
            let seg = Seg { path: Some(file.clone()), src_out: SEC / 30, upscale, ..Seg::default() };
            let stack = Stack { size: (640, 384), fps: crate::monitor::Fps(30, 1), phase: 0, layers: vec![Layer { seg, ..Layer::default() }] };
            let p = Program { video: vec![Seg { src_out: SEC / 30, stack: Some(Arc::new(stack)), ..Seg::default() }], audio: Vec::new() };
            let out = dir.join(format!("out-{upscale}"));
            let set = Settings { codec: Codec::Images, format: Some(Format { width: 640, height: 384, fps: (30, 1) }), ..Settings::default() };
            export(&p, &out, &set, &AtomicI64::new(0), &AtomicBool::new(false)).unwrap();
            let picture = std::fs::read_dir(&out).unwrap().next().unwrap().unwrap().path();
            let f = crate::player::Reels::new(None, 640).present(&picture, 0).unwrap().0.unwrap();
            assert_eq!((f.width, f.height), (640, 384));
            f.rgba
        };
        let [plain, ai] = [false, true].map(render);
        // How suddenly the disc begins, in the line through its middle.
        let edge = |v: &[u8]| v[192 * 640 * 4..193 * 640 * 4].chunks_exact(4).zip(v[192 * 640 * 4 + 4..193 * 640 * 4].chunks_exact(4)).map(|(a, b)| a[0].abs_diff(b[0])).max().unwrap();
        println!("steepest step {} plain, {} with AI Upscale; {:.2} apart", edge(&plain), edge(&ai), off(&plain, &ai));
        assert!(edge(&ai) as f32 > edge(&plain) as f32 * 1.3, "sharper");
        assert!(off(&plain, &ai) < 1.0, "in the same colours");
    }

    /// The same on the graphics card: two small squares, no more. `cargo test enhance_on_the_card -- --ignored --nocapture`
    #[test]
    #[ignore = "uses the graphics card"]
    fn enhance_on_the_card() {
        crate::mf::init_thread().unwrap();
        let card = LearningModelDeviceKind::DirectXHighPerformance;
        let (a, b) = (disc(256, 192, 100.0), disc(256, 192, 124.0));
        let t = std::time::Instant::now();
        let [there, here] = [card, LearningModelDeviceKind::Cpu].map(|kind| interpolate(&load(&RIFE, kind, &[("h", 192), ("w", 256)]).unwrap(), &a, &b, 0.5, [256, 192]).unwrap().to_rgba());
        println!("RIFE: card and processor {:.3} apart, {:?}", off(&there, &here), t.elapsed());
        assert!(off(&there, &here) < 0.5);
        let small = disc(300, 200, 150.0);
        let net = load(&UPSCALE, card, &[]).unwrap();
        let t = std::time::Instant::now();
        let there = upscale(&net, &small, 1200, 800).unwrap();
        println!("one square bigger on the card: {:?}", t.elapsed());
        let here = upscale(&load(&UPSCALE, LearningModelDeviceKind::Cpu, &[]).unwrap(), &small, 1200, 800).unwrap();
        println!("card and processor {:.3} apart", off(&there.rgba, &here.rgba));
        assert!(off(&there.rgba, &here.rgba) < 0.5);
    }
}
