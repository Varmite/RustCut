//! Moving the pointer over a clip in the media pool shows the clip's frames there; one of them can be its picture.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::time::Duration;

use eframe::egui;

use super::{App, Msg};
use crate::mf::{self, Gpu};
use crate::player::{Frame, Reels};

/// Pictures in the pool are at most this wide.
pub const WIDTH: u32 = 320;

/// The clip skimmed last.
pub struct Skim {
    pub path: PathBuf,
    pub t: i64,
    pub picture: Option<egui::TextureHandle>,
    /// The pointer is over it.
    pub on: bool,
}

fn spawn(tx: Sender<Msg>, ctx: egui::Context) -> Sender<(PathBuf, i64)> {
    let (req, rx) = channel::<(PathBuf, i64)>();
    std::thread::spawn(move || {
        let gpu = mf::init_thread().ok().and_then(|_| Gpu::new().ok());
        // One file at a time stays open, and not for long: it may be moved or deleted.
        let mut open: Option<(PathBuf, Reels)> = None;
        loop {
            let first = match rx.recv_timeout(Duration::from_secs(2)) {
                Ok(w) => w,
                Err(RecvTimeoutError::Timeout) if open.take().is_some() => continue,
                Err(RecvTimeoutError::Timeout) => match rx.recv() {
                    Ok(w) => w,
                    Err(_) => return,
                },
                Err(RecvTimeoutError::Disconnected) => return,
            };
            // Only where the pointer is by now.
            let (path, t) = rx.try_iter().last().unwrap_or(first);
            if open.as_ref().is_none_or(|o| o.0 != path) {
                open = Some((path.clone(), Reels::new(gpu.clone(), WIDTH)));
            }
            let Some((_, reels)) = &mut open else { continue };
            reels.rest();
            if let Ok((Some(f), ..)) = reels.present(&path, t) {
                if tx.send(Msg::Skimmed(path, f)).is_err() {
                    return;
                }
                ctx.request_repaint();
            }
        }
    });
    req
}

/// The frame at `t`, small.
pub fn frame_at(path: &Path, gpu: Option<&Gpu>, t: i64) -> Option<Frame> {
    Reels::new(gpu.cloned(), WIDTH).present(path, t).ok()?.0
}

impl App {
    /// The pointer is over pool clip `i`, `at` (0..1) of its width from the left; or over none.
    pub(super) fn skim_to(&mut self, over: Option<(usize, f32)>, ctx: &egui::Context) {
        let Some((i, at)) = over else {
            if let Some(s) = &mut self.skim {
                s.on = false;
            }
            return;
        };
        let m = &self.media[i];
        let fps = crate::monitor::Fps::of(&m.info);
        let t = fps.snap((m.info.duration as f64 * at.clamp(0.0, 1.0) as f64) as i64).min(m.info.duration - fps.time_of(1)).max(0);
        let same = self.skim.as_ref().is_some_and(|s| s.path == m.path);
        if same && self.skim.as_ref().is_some_and(|s| s.t == t && s.on) {
            return;
        }
        let picture = self.skim.take().filter(|_| same).and_then(|s| s.picture);
        self.skim = Some(Skim { path: m.path.clone(), t, picture, on: true });
        let to = self.skimmer.get_or_insert_with(|| spawn(self.tx.clone(), ctx.clone()));
        let _ = to.send((m.path.clone(), t));
    }

    pub(super) fn skimmed(&mut self, path: PathBuf, f: Frame, ctx: &egui::Context) {
        if let Some(s) = self.skim.as_mut().filter(|s| s.path == path) {
            let img = egui::ColorImage::from_rgba_premultiplied([f.width, f.height], &f.rgba);
            match &mut s.picture {
                Some(t) => t.set(img, egui::TextureOptions::LINEAR),
                None => s.picture = Some(ctx.load_texture("skim", img, egui::TextureOptions::LINEAR)),
            }
        }
    }

    /// Make the frame skimmed to on pool clip `i` its picture, or go back to the usual one.
    pub(super) fn set_poster(&mut self, i: usize, on: bool) {
        let path = self.media[i].path.clone();
        let t = self.skim.as_ref().filter(|s| s.path == path).map(|s| s.t);
        if on && t.is_none() {
            return self.status = "Move the pointer over the clip to the frame you want first".into();
        }
        self.media[i].meta.poster = t.filter(|_| on);
        // The prober makes the picture again.
        self.probes.remove(&path);
        self.request_probe(&path);
    }

    /// The poster shortcuts: for the clip under the pointer.
    pub(super) fn poster_key(&mut self, on: bool) {
        let under = self.skim.as_ref().filter(|s| s.on).and_then(|s| self.media.iter().position(|m| m.path == s.path));
        match under {
            Some(i) => self.set_poster(i, on),
            None => self.status = "Point at a clip in the media pool first".into(),
        }
    }
}
