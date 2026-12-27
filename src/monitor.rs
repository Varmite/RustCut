//! A viewer: decode thread, playhead and transport state for one `Program`
//! (the timeline, or a single source clip). Audio output is shared, so only one monitor plays at a time.

use std::time::Instant;

use eframe::egui::{self, Align2, Color32, ColorImage, FontId, Rect, TextureHandle, TextureOptions, Vec2, pos2, vec2};

use crate::audio::Audio;
use crate::mf::Info;
use crate::player::{Frame, Player, Program, Way};
use crate::timeline::SEC;

/// Frame rate as a fraction, with the frame/time conversions the UI needs.
#[derive(Clone, Copy, PartialEq, Debug, serde::Serialize, serde::Deserialize)]
pub struct Fps(pub i64, pub i64);

impl Fps {
    pub fn of(info: &Info) -> Self {
        Fps(info.fps.0 as i64, info.fps.1 as i64)
    }

    pub fn frame_of(self, t: i64) -> i64 {
        (t as i128 * self.0 as i128).div_euclid(SEC as i128 * self.1 as i128) as i64 // floor, also below zero
    }

    /// Start time of frame `f` (rounded up, so `frame_of(time_of(f)) == f`).
    pub fn time_of(self, f: i64) -> i64 {
        ((f as i128 * SEC as i128 * self.1 as i128 + self.0 as i128 - 1) / self.0 as i128) as i64
    }

    pub fn snap(self, t: i64) -> i64 {
        self.time_of(self.frame_of(t))
    }

    pub fn whole(self) -> i64 {
        ((self.0 as f64 / self.1 as f64).round() as i64).max(1)
    }

    pub fn timecode(self, t: i64) -> String {
        let (fps, f) = (self.whole(), self.frame_of(t.max(0)));
        format!("{:02}:{:02}:{:02}:{:02}", f / fps / 3600, f / fps / 60 % 60, f / fps % 60, f % fps)
    }

    pub fn label(self) -> String {
        format!("{:.3} fps", self.0 as f64 / self.1 as f64)
    }
}

/// The shuttle speed after another press in direction `dir`.
fn next_rate(rate: i64, dir: i64) -> i64 {
    if rate.signum() == dir { (rate * 2).clamp(-8, 8) } else { dir }
}

pub fn image(f: &Frame) -> ColorImage {
    ColorImage::from_rgba_premultiplied([f.width, f.height], &f.rgba) // opaque, so premultiplied == straight
}

/// `size` scaled to fit inside `rect`, centred.
pub fn fit(size: Vec2, rect: Rect) -> Rect {
    let scale = (rect.width() / size.x).min(rect.height() / size.y);
    Rect::from_center_size(rect.center(), size * scale)
}

/// `size` scaled to fill `rect`, centred: it sticks out at two sides.
pub fn fill(size: Vec2, rect: Rect) -> Rect {
    let scale = (rect.width() / size.x).max(rect.height() / size.y);
    Rect::from_center_size(rect.center(), size * scale)
}

/// Draw a texture letterboxed inside `rect`.
pub fn paint_fit(p: &egui::Painter, tex: &TextureHandle, rect: Rect) {
    let size = tex.size_vec2();
    let scale = (rect.width() / size.x).min(rect.height() / size.y);
    let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
    p.image(tex.id(), Rect::from_center_size(rect.center(), size * scale), uv, Color32::WHITE);
}

pub struct Monitor {
    player: Player,
    name: &'static str,
    pub playhead: i64,
    /// Wall-clock start and playhead at the moment playback started.
    playing: Option<(Instant, i64)>,
    /// Playback speed: 1 normally, ±2, 4, 8 or -1 while shuttling (J/L). Only normal speed has sound.
    rate: i64,
    pub looping: bool,
    /// Only this is being played (`play_range`): from, to, and where the playhead goes after.
    range: Option<(i64, i64, i64)>,
    texture: Option<TextureHandle>,
    pub on_gpu: bool,
    /// Playhead at the end of the last frame, to notice scrubs.
    heard_at: i64,
    /// What the audio thread is playing, to notice edits during playback.
    playing_program: Program,
    has_content: bool,
    pub error: Option<String>,
    /// The frame on screen (for scopes) and a counter that changes with it.
    pub frame: Option<Frame>,
    /// The timeline's picture size: frames of another shape show inside it with black bars, as rendered.
    pub canvas: Option<[u32; 2]>,
    pub frame_no: u64,
    /// A control is being dragged: show each value soon, at a smaller size if it must be.
    pub quick: bool,
    /// The playback resolution: pictures this many times smaller than usual, until it's left alone.
    pub small: usize,
    /// Looks too heavy to play are made smaller meanwhile.
    pub keep_up: bool,
    /// Width of the picture as last painted, in screen pixels.
    shown: std::cell::Cell<Option<f32>>,
    /// Screen pixels per pixel of the picture; None fits it into the viewer. And where its middle is, from the viewer's.
    pub zoom: Option<f32>,
    pan: Vec2,
    /// The picture's own width, which `zoom` counts from (the frames shown may be smaller).
    pub full: u32,
    /// Draw the safe areas over the picture.
    pub safe: bool,
    /// The file of the clip at the playhead isn't there: say so instead of a picture.
    pub offline: bool,
    pixels_per_point: std::cell::Cell<f32>,
}

impl Monitor {
    pub fn new(ctx: &egui::Context, name: &'static str) -> Self {
        Self {
            player: Player::new(ctx.clone()),
            name,
            playhead: 0,
            playing: None,
            rate: 1,
            looping: false,
            range: None,
            texture: None,
            on_gpu: false,
            heard_at: 0,
            playing_program: Program::default(),
            has_content: false,
            error: None,
            frame: None,
            canvas: None,
            shown: Default::default(),
            zoom: None,
            pan: Vec2::ZERO,
            full: 0,
            safe: false,
            offline: false,
            pixels_per_point: std::cell::Cell::new(1.0),
            frame_no: 0,
            quick: false,
            small: 1,
            keep_up: true,
        }
    }

    pub fn is_playing(&self) -> bool {
        self.playing.is_some()
    }

    fn start(&mut self, audio: &Audio, p: Program) {
        if self.rate == 1 { audio.play(p.audio.clone(), self.playhead) } else { audio.stop() }
        self.playing_program = p;
        self.playing = Some((Instant::now(), self.playhead));
    }

    pub fn play(&mut self, audio: &Audio, p: Program, fps: Fps) {
        let dur = p.duration();
        if dur == 0 || self.playing.is_some() {
            return;
        }
        if self.playhead >= dur - fps.time_of(1) {
            self.playhead = 0;
        }
        self.start(audio, p);
    }

    /// Play `a..b`, over and over while looping is on, then put the playhead at `after`.
    pub fn play_range(&mut self, audio: &Audio, p: Program, a: i64, b: i64, after: i64) {
        let (a, b) = (a.max(0), b.min(p.duration()));
        if b > a {
            self.seek(audio, a);
            self.range = Some((a, b, after));
            self.start(audio, p);
        }
    }

    /// J and L: play backward or forward; again in the same direction doubles the speed, up to 8x.
    pub fn shuttle(&mut self, audio: &Audio, p: Program, dir: i64) {
        let dur = p.duration();
        if dur == 0 || (dir > 0 && self.playhead >= dur) || (dir < 0 && self.playhead <= 0) {
            return;
        }
        self.range = None;
        self.rate = if self.is_playing() { next_rate(self.rate, dir) } else { dir };
        self.start(audio, p);
    }

    pub fn rate(&self) -> i64 {
        self.rate
    }

    pub fn pause(&mut self, audio: &Audio) {
        self.rate = 1;
        self.range = None;
        if self.playing.take().is_some() {
            audio.stop();
        }
    }

    pub fn toggle(&mut self, audio: &Audio, p: Program, fps: Fps) {
        if self.playing.is_some() { self.pause(audio) } else { self.play(audio, p, fps) }
    }

    pub fn seek(&mut self, audio: &Audio, t: i64) {
        self.pause(audio);
        self.playhead = t.max(0);
    }

    pub fn step(&mut self, audio: &Audio, frames: i64, fps: Fps) {
        self.seek(audio, fps.time_of(fps.frame_of(self.playhead) + frames));
    }

    /// Move the playhead without a scrub snippet (e.g. following a tracker).
    pub fn jump(&mut self, t: i64) {
        self.playhead = t.max(0);
        self.heard_at = self.playhead;
    }

    /// Screen pixels per pixel of a picture `width` wide, as last painted.
    pub fn scale(&self, width: u32) -> Option<f32> {
        self.shown.get().map(|w| w / width.max(1) as f32)
    }

    /// Where the picture sits inside `rect` when painted.
    pub fn image_rect(&self, rect: Rect) -> Option<Rect> {
        let size = self.texture.as_ref().filter(|_| self.has_content)?.size_vec2();
        Some(fit(size, self.canvas_rect(rect)))
    }

    /// The timeline's frame inside `rect`, when it has a set shape; else the picture's; else all of `rect`.
    fn fitted(&self, rect: Rect) -> Rect {
        match self.canvas {
            Some([w, h]) if w > 0 && h > 0 => fit(vec2(w as f32, h as f32), rect),
            _ => self.texture.as_ref().map_or(rect, |t| fit(t.size_vec2(), rect)),
        }
    }

    /// The same as it's shown: zoomed and moved. Everything drawn over a picture goes by this (through `image_rect`).
    fn canvas_rect(&self, rect: Rect) -> Rect {
        let fitted = self.fitted(rect);
        match self.zoom {
            Some(z) => Rect::from_center_size(rect.center() + self.pan, fitted.size() * (z / self.fit_scale(fitted))),
            None => fitted,
        }
    }

    /// Screen pixels per pixel of the picture when it just fits.
    fn fit_scale(&self, fitted: Rect) -> f32 {
        let full = if self.full > 0 { self.full as f32 } else { self.texture.as_ref().map_or(1920.0, |t| t.size_vec2().x) };
        (fitted.width() * self.pixels_per_point.get() / full).max(1e-4)
    }

    /// The wheel zooms around the pointer, a middle-drag moves the picture. True while it's being moved: the
    /// viewer's own drags should wait.
    /// shortcut: frames are at most `player::PREVIEW_WIDTH` wide, so zooming in past them is soft; ask for bigger ones if that's a nuisance.
    pub fn navigate(&mut self, ui: &egui::Ui, resp: &egui::Response) -> bool {
        if !self.has_content || self.texture.is_none() {
            return false;
        }
        let moving = resp.dragged_by(egui::PointerButton::Middle);
        if moving {
            let fitted = self.fitted(resp.rect);
            self.zoom = self.zoom.or(Some(self.fit_scale(fitted)));
            self.pan += resp.drag_delta();
        }
        if let Some(p) = resp.hover_pos() {
            let by = ui.input(|i| i.zoom_delta() * (i.smooth_scroll_delta.y * 0.005).exp());
            if by != 1.0 {
                self.zoom_at(resp.rect, p, by);
            }
        }
        // Some of it always stays in view.
        let room = ((self.canvas_rect(resp.rect).size() + resp.rect.size()) / 2.0 - vec2(40.0, 40.0)).max(Vec2::ZERO);
        self.pan = if self.zoom.is_some() { self.pan.clamp(-room, room) } else { Vec2::ZERO };
        moving
    }

    /// Zoom by a factor; what's at `p` stays there.
    fn zoom_at(&mut self, rect: Rect, p: egui::Pos2, by: f32) {
        let was = self.zoom.unwrap_or(self.fit_scale(self.fitted(rect)));
        let z = (was * by).clamp(0.05, 16.0);
        let off = p - rect.center();
        self.pan = off + (self.pan - off) * (z / was);
        self.zoom = Some(z);
    }

    /// Jump without a scrub snippet, e.g. when a new clip is loaded.
    pub fn reset(&mut self, audio: &Audio) {
        self.pause(audio);
        self.playhead = 0;
        self.heard_at = 0;
    }

    /// Advance the clock, keep the decoder fed and pick up new frames. Call every frame while shown.
    pub fn tick(&mut self, ctx: &egui::Context, audio: &Audio, p: Program) {
        let dur = p.duration();
        self.has_content = dur > 0;
        if self.playing.is_some() && p != self.playing_program {
            if self.rate == 1 && crate::audio::same_but_levels(&p.audio, &self.playing_program.audio) {
                // A knob or a colour: what's playing goes on, with the new levels.
                audio.adjust(p.audio.clone());
                self.playing_program = p.clone();
            } else {
                self.start(audio, p.clone()); // an edit during playback: restart sound at the playhead
            }
        }
        if let Some((at, from)) = self.playing {
            // The sound card is the clock; wall time only when there's no audio device.
            let wall = || (at.elapsed().as_secs_f64() * SEC as f64) as i64;
            let played = if self.rate == 1 { audio.position().unwrap_or_else(wall) } else { wall() * self.rate };
            let t = from + played;
            let (first, last, after) = self.range.map_or((0, dur, dur), |(a, b, after)| (a, b.min(dur), after));
            if t < 0 {
                self.pause(audio); // shuttled back to the start
                self.playhead = 0;
            } else if t < last {
                self.playhead = t;
                ctx.request_repaint();
            } else if self.looping {
                self.playhead = first;
                self.start(audio, p.clone());
                ctx.request_repaint();
            } else {
                self.pause(audio);
                self.playhead = after;
            }
        }
        self.playhead = self.playhead.clamp(0, dur);
        if self.playing.is_none() && self.playhead != self.heard_at {
            audio.scrub(p.audio.clone(), self.playhead);
        }
        self.heard_at = self.playhead;
        self.refresh(p);
        if let Some(f) = self.player.take_frame() {
            self.on_gpu = f.on_gpu;
            match &mut self.texture {
                Some(t) => t.set(image(&f), TextureOptions::LINEAR),
                None => self.texture = Some(ctx.load_texture(self.name, image(&f), TextureOptions::LINEAR)),
            }
            self.frame = Some(f);
            self.frame_no += 1;
        }
        if let Some(e) = self.player.take_error() {
            self.error = Some(e);
        }
    }

    /// Start on the picture of an edit made since `tick`, rather than a frame later.
    /// A file that was missing can be read now.
    pub fn again(&self) {
        self.player.again();
    }

    pub fn refresh(&self, p: Program) {
        self.player.request(p.video, self.playhead, Way { quick: self.quick, playing: self.playing.is_some() && self.rate == 1, small: self.small, keep_up: self.keep_up });
    }

    pub fn paint(&self, ui: &egui::Ui, rect: Rect, empty: &str) {
        self.paint_on(ui, rect, empty, Color32::from_gray(25));
    }

    pub fn paint_on(&self, ui: &egui::Ui, rect: Rect, empty: &str, back: Color32) {
        self.pixels_per_point.set(ui.ctx().pixels_per_point());
        let p = ui.painter_at(rect);
        // The grey goes out to the panel's sides.
        let wide = Rect::from_x_y_ranges(rect.left() - 8.0..=rect.right() + 8.0, rect.y_range());
        ui.painter().rect_filled(wide, 0.0, back);
        match &self.texture {
            _ if self.offline => {
                let canvas = self.canvas_rect(rect);
                p.rect_filled(canvas, 0.0, Color32::from_rgb(96, 22, 20));
                p.text(canvas.center(), Align2::CENTER_CENTER, "Media Offline", FontId::proportional((canvas.width() * 0.05).clamp(13.0, 34.0)), Color32::from_gray(235));
            }
            Some(tex) if self.has_content => {
                let canvas = self.canvas_rect(rect);
                p.rect_filled(canvas, 0.0, Color32::BLACK);
                paint_fit(&p, tex, canvas);
                self.shown.set(Some(canvas.width() * ui.ctx().pixels_per_point()));
                if self.safe {
                    // Where action and titles are safe (EBU R 95), and the middle.
                    let line = egui::Stroke::new(1.0, Color32::from_white_alpha(130));
                    for k in [0.93, 0.9] {
                        p.rect_stroke(Rect::from_center_size(canvas.center(), canvas.size() * k), 0.0, line, egui::StrokeKind::Middle);
                    }
                    let (c, r) = (canvas.center(), canvas.height() * 0.03);
                    p.hline(c.x - r..=c.x + r, c.y, line);
                    p.vline(c.x, c.y - r..=c.y + r, line);
                }
            }
            _ => {
                p.text(rect.center(), Align2::CENTER_CENTER, empty, FontId::proportional(15.0), Color32::from_gray(80));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shuttle_speeds_up_and_turns_round() {
        assert_eq!([(1, 1), (2, 1), (8, 1), (4, -1), (-1, -1), (-8, -1), (-4, 1)].map(|(r, d)| next_rate(r, d)), [2, 4, 8, -1, -2, -8, 1]);
    }

    #[test]
    fn zooming_keeps_the_place_under_the_pointer() {
        let mut m = Monitor::new(&egui::Context::default(), "zoom-test");
        (m.canvas, m.full) = (Some([1000, 500]), 1000);
        let view = Rect::from_min_size(pos2(100.0, 50.0), vec2(500.0, 400.0));
        let fitted = m.canvas_rect(view);
        assert_eq!(fitted.size(), vec2(500.0, 250.0));
        let p = pos2(200.0, 200.0);
        let at = |r: Rect| (p - r.min) / r.size();
        let was = at(fitted);
        for by in [2.0, 3.0, 0.4] {
            m.zoom_at(view, p, by);
            assert!((at(m.canvas_rect(view)) - was).length() < 1e-4);
        }
        assert!((m.zoom.unwrap() - 1.2).abs() < 1e-4 && (m.canvas_rect(view).width() - 1200.0).abs() < 0.1, "120 %: 1.2 screen pixels per pixel");
        m.zoom = None;
        assert_eq!(m.canvas_rect(view), fitted);
    }

    #[test]
    fn fps_conversions_roundtrip_for_ntsc() {
        let f = Fps(30000, 1001);
        for frame in [0, 1, 29, 30, 1798, 107_892] {
            assert_eq!(f.frame_of(f.time_of(frame)), frame);
        }
        assert_eq!(f.whole(), 30);
        assert_eq!(Fps(25, 1).timecode(SEC * 3661 + SEC / 25 * 7), "01:01:01:07");
    }

    #[test]
    fn every_frame_converts_exactly_at_common_rates() {
        for (n, d) in [(24000, 1001), (24, 1), (25, 1), (30000, 1001), (30, 1), (50, 1), (60000, 1001), (60, 1), (120, 1), (15, 1)] {
            let f = Fps(n, d);
            // Ten hours of frames, sampled, plus the start.
            for frame in (0..10 * 3600 * 61).step_by(997).chain(0..200) {
                let t = f.time_of(frame);
                assert_eq!(f.frame_of(t), frame, "{n}/{d} frame {frame}");
                assert_eq!(f.frame_of(t - 1), frame - 1, "{n}/{d}: a tick earlier is the frame before");
                assert_eq!(f.snap(t + 1), t, "{n}/{d}: snapping lands on the frame's start");
            }
        }
    }
}
