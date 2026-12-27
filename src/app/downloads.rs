//! What RustCut fetches from the internet: FFmpeg by itself at the first start, the rest when asked. Shown by the
//! welcome at the first start and by Settings ▸ Downloads.

use std::sync::atomic::Ordering;

use eframe::egui::{self, Align2, Color32, FontId, Rect, RichText, Sense, Shape, Stroke, pos2, vec2};

use super::edit::VIDEO_CLIP;
use super::widgets::{BAR, round_button, round_fill};
use super::{ACCENT, App};
use crate::ff::{self, Step};
use crate::smart::{self, Kit};
use crate::update;

const RED: Color32 = Color32::from_rgb(230, 110, 90);

pub(super) fn done(ui: &mut egui::Ui, text: &str) {
    let green = Color32::from_rgb(120, 190, 120);
    ui.horizontal(|ui| {
        let c = ui.allocate_exact_size(vec2(12.0, 12.0), Sense::hover()).0.center();
        ui.painter().add(Shape::line(vec![c + vec2(-5.0, 0.0), c + vec2(-1.5, 4.0), c + vec2(5.0, -4.0)], Stroke::new(2.0, green)));
        ui.colored_label(green, text);
    });
}

impl App {
    /// When the program starts: fetch FFmpeg if it isn't here (unless that was cancelled), and say hello the first time.
    pub fn first_start(&mut self, ctx: &egui::Context) {
        if !ff::installed() && self.prefs.fetch_ffmpeg {
            ff::get(ctx);
        }
        if self.prefs.check_updates {
            update::check(ctx);
        }
        let root = self.library.root.clone();
        std::thread::spawn(move || crate::matte::tidy(&root));
        // Raise this when something new needs a download: people who have RustCut already are told once.
        const OFFERS: u32 = 2;
        let new = std::mem::replace(&mut self.prefs.offered, OFFERS) < OFFERS && !(smart::UPSCALE.installed() && smart::RIFE.installed());
        if std::mem::replace(&mut self.prefs.welcomed, true) {
            if new {
                self.dialog = Some(super::Dialog::News);
            }
        } else {
            if new || !ff::installed() || !smart::FAST.installed() {
                self.dialog = Some(super::Dialog::Welcome);
            }
        }
    }

    /// FFmpeg: that it's here, how far it is, or the button that gets it.
    pub(super) fn ffmpeg_ui(&mut self, ui: &mut egui::Ui) {
        if ff::installed() {
            return done(ui, "Installed");
        }
        let step = ff::STEP.lock().unwrap().clone();
        let mb = ff::SIZE as f32 / 1e6;
        match step {
            Step::Idle | Step::Failed(_) => {
                if let Step::Failed(e) = &step {
                    ui.add(egui::Label::new(RichText::new(format!("Didn't work: {e}")).color(RED)).wrap());
                }
                if round_button(ui, &format!("Install ({mb:.0} MB)"), false).clicked() {
                    self.prefs.fetch_ffmpeg = true;
                    ff::get(ui.ctx());
                }
            }
            Step::Loading(p) => {
                ui.add(egui::ProgressBar::new(p).text(format!("Downloading  {:.0} of {mb:.0} MB", p * mb)));
                if ui.button("Cancel").on_hover_text("It can be installed later in Settings ▸ Downloads").clicked() {
                    self.prefs.fetch_ffmpeg = false;
                    ff::CANCEL.store(true, Ordering::Relaxed);
                }
            }
            Step::Unpacking => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Installing…");
                });
            }
        }
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
    }

    /// Offer a new version once, and hand over to its installer when that's here.
    pub(super) fn update_step(&mut self, ctx: &egui::Context) {
        // Tests run side by side in one process: the update one of them makes up isn't for the others.
        #[cfg(test)]
        if !std::thread::current().name().is_some_and(|n| n == "main" || n.contains("update")) {
            return;
        }
        let step = update::STEP.lock().unwrap().clone();
        match step {
            update::Step::Found(_) if !self.update_asked && self.dialog.is_none() => {
                self.update_asked = true;
                self.dialog = Some(super::Dialog::Update);
            }
            update::Step::Ready(r, file) if self.render.is_none() => {
                if self.edited() && !self.save_project() {
                    *update::STEP.lock().unwrap() = update::Step::Failed(r, format!("the project couldn't be saved. {}", self.status));
                    return;
                }
                *update::INSTALL.lock().unwrap() = Some(file);
                *update::STEP.lock().unwrap() = update::Step::Idle;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            _ => {}
        }
    }

    /// Which version this is, whether there's a newer one, and getting it.
    pub(super) fn update_ui(&mut self, ui: &mut egui::Ui) {
        use update::Step;
        let step = update::STEP.lock().unwrap().clone();
        let mut get = None;
        match step {
            Step::Idle | Step::Newest | Step::NoAnswer => {
                ui.label(match step {
                    Step::Newest => format!("RustCut {} is the newest version.", update::VERSION),
                    Step::NoAnswer => format!("This is RustCut {}. GitHub didn't answer; check the internet connection.", update::VERSION),
                    _ => format!("This is RustCut {}.", update::VERSION),
                });
                if ui.button("Check Now").clicked() {
                    update::check(ui.ctx());
                }
            }
            Step::Checking => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Looking for a new version…");
                });
            }
            Step::Found(r) | Step::Failed(r, _) if self.render.is_some() => {
                ui.label(format!("RustCut {} is out. It can be installed when the render is finished.", r.version));
            }
            Step::Found(r) => {
                ui.label(format!("RustCut {} is out. You have {}.", r.version, update::VERSION));
                egui::ScrollArea::vertical().id_salt("update-notes").max_height(240.0).show(ui, |ui| {
                    for line in r.notes.lines().map(|l| l.trim().replace("**", "")) {
                        match line.strip_prefix("- ").or(line.strip_prefix("* ")) {
                            Some(l) => ui.add(egui::Label::new(format!("• {l}")).wrap()),
                            None if line.starts_with('#') => ui.strong(line.trim_start_matches('#').trim()),
                            None => ui.add(egui::Label::new(RichText::new(line).weak()).wrap()),
                        };
                    }
                });
                ui.weak("Your project is saved, RustCut closes for a moment and opens again as the new version.");
                if ui.button(format!("Download and Update ({:.0} MB)", r.size as f32 / 1e6)).clicked() {
                    get = Some(r);
                }
            }
            Step::Loading(r, p) => {
                let mb = r.size as f32 / 1e6;
                ui.add(egui::ProgressBar::new(p).text(format!("Downloading  {:.0} of {mb:.0} MB", p * mb)));
                if ui.button("Cancel").clicked() {
                    update::CANCEL.store(true, Ordering::Relaxed);
                }
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(200));
            }
            Step::Ready(..) => {
                ui.label("The update is here. It's installed when the render is finished.");
            }
            Step::Failed(r, e) => {
                ui.add(egui::Label::new(RichText::new(format!("Didn't work: {e}")).color(RED)).wrap());
                if ui.button("Try Again").clicked() {
                    get = Some(r);
                }
            }
        }
        if let Some(r) = get {
            update::get(r, ui.ctx());
            self.dialog = Some(super::Dialog::Update); // the progress, also when this began in the settings
        }
    }

    /// Everything there is to download, each with a picture of what it does and its state.
    pub(super) fn downloads_ui(&mut self, ui: &mut egui::Ui) {
        item(ui, films, "FFmpeg", "", "Opens and renders almost any video format: ProRes, DNxHR, H.265, AV1, MKV and more. Free software from github.com.", |ui| self.ffmpeg_ui(ui));
        item(ui, person, "Smart Mask models", "Optional", "Draw over a person or thing: it's cut out of the picture and followed as it moves. Best finds single hairs, up to 4K.", |ui| {
            for best in [false, true] {
                if Kit::of(best).installed() { done(ui, if best { "Best installed" } else { "Fast installed" }) } else { self.model_ui(ui, best, true) }
            }
        });
        self.speech_item(ui);
        self.enhance_item(ui);
        item(ui, voice, "NVIDIA Audio Effects", "Optional", "Takes noise and echo out of recordings and brings lost detail back. For RTX graphics cards.", |ui| {
            if self.nvidia_ui(ui, true) {
                done(ui, "Installed");
            }
        });
    }

    /// The models of `enhance.rs`, for the settings, the welcome and the news after an update.
    pub(super) fn enhance_item(&mut self, ui: &mut egui::Ui) {
        item(ui, enlarge, "AI Upscale and slow motion", "Optional", "Makes small or old clips up to 4 times bigger, with detail, and draws the pictures between two frames for slow motion. For a good graphics card.", |ui| {
            if smart::UPSCALE.installed() { done(ui, "AI Upscale installed") } else { self.upscaler_ui(ui) }
            if smart::RIFE.installed() { done(ui, "AI slow motion installed") } else { self.rife_ui(ui) }
        });
    }

    pub(super) fn upscaler_ui(&mut self, ui: &mut egui::Ui) {
        self.kit_ui(ui, &smart::UPSCALE, "AI Upscale", "AI Upscale needs this model once", "Real-ESRGAN, published by AMD, Apache 2.0", true);
    }

    pub(super) fn rife_ui(&mut self, ui: &mut egui::Ui) {
        self.kit_ui(ui, &smart::RIFE, "AI slow motion", "AI slow motion needs this model once", "RIFE 4.25 lite by hzwer, converted by t9749, MIT", true);
    }
}

/// One thing to download: its picture, and beside it the name, what it's for and `state`.
pub(super) fn item(ui: &mut egui::Ui, picture: fn(&egui::Painter, Rect), name: &str, tag: &str, what: &str, state: impl FnOnce(&mut egui::Ui)) {
    ui.add_space(14.0);
    ui.horizontal_top(|ui| {
        let rect = ui.allocate_exact_size(vec2(176.0, 99.0), Sense::hover()).0;
        round_fill(ui.painter(), rect, 12.0, BAR);
        picture(ui.painter(), rect);
        ui.add_space(10.0);
        ui.vertical(|ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new(name).size(15.0).color(Color32::from_gray(240)));
                ui.label(RichText::new(tag).weak());
            });
            ui.add(egui::Label::new(RichText::new(what).color(Color32::from_gray(165))).wrap());
            ui.add_space(6.0);
            state(ui);
        });
    });
}

/// Files of many kinds become one that plays.
fn films(p: &egui::Painter, r: Rect) {
    let c = r.center();
    for (i, name) in ["ProRes", "H.265", "MKV"].into_iter().enumerate() {
        let tile = Rect::from_center_size(c + vec2(-49.0, (i as f32 - 1.0) * 25.0), vec2(54.0, 20.0));
        round_fill(p, tile, 5.0, Color32::from_gray(58));
        p.text(tile.center(), Align2::CENTER_CENTER, name, FontId::proportional(11.0), Color32::from_gray(205));
    }
    let grey = Color32::from_gray(130);
    p.line_segment([c + vec2(-13.0, 0.0), c + vec2(2.0, 0.0)], Stroke::new(2.0, grey));
    p.add(Shape::convex_polygon(vec![c + vec2(1.0, -5.0), c + vec2(8.0, 0.0), c + vec2(1.0, 5.0)], grey, Stroke::NONE));
    let screen = Rect::from_center_size(c + vec2(47.0, 0.0), vec2(60.0, 44.0));
    round_fill(p, screen, 8.0, VIDEO_CLIP);
    let m = screen.center();
    p.add(Shape::convex_polygon(vec![m + vec2(-6.0, -9.0), m + vec2(10.0, 0.0), m + vec2(-6.0, 9.0)], Color32::from_gray(245), Stroke::NONE));
}

/// A small picture becomes a big, sharp one.
fn enlarge(p: &egui::Painter, r: Rect) {
    let c = r.center();
    let scene = |at: Rect, k: f32| {
        round_fill(p, at, 4.0 + 3.0 * k, VIDEO_CLIP);
        let on = |x: f32, y: f32| at.min + vec2(at.width() * x, at.height() * y);
        p.circle_filled(on(0.72, 0.3), 5.0 * k, Color32::from_gray(245));
        p.add(Shape::convex_polygon(vec![on(0.12, 0.84), on(0.4, 0.34), on(0.68, 0.84)], Color32::from_gray(225), Stroke::NONE));
    };
    scene(Rect::from_center_size(c + vec2(-56.0, 16.0), vec2(34.0, 22.0)), 0.5);
    scene(Rect::from_center_size(c + vec2(30.0, 0.0), vec2(96.0, 62.0)), 1.5);
    let grey = Color32::from_gray(130);
    p.line_segment([c + vec2(-34.0, 16.0), c + vec2(-29.0, 16.0)], Stroke::new(2.0, grey));
    p.add(Shape::convex_polygon(vec![c + vec2(-30.0, 11.0), c + vec2(-23.0, 16.0), c + vec2(-30.0, 21.0)], grey, Stroke::NONE));
}

/// Someone in a landscape, picked out by one stroke (the colours the viewer uses for it).
fn person(p: &egui::Painter, r: Rect) {
    round_fill(p, r, 12.0, Color32::from_gray(66));
    p.circle_filled(r.min + vec2(38.0, 28.0), 9.0, Color32::from_gray(104));
    let below = |y: f32| p.with_clip_rect(Rect::from_min_max(pos2(r.left(), r.top() + y), r.max));
    round_fill(&below(68.0), r, 12.0, Color32::from_gray(46));
    let c = pos2(r.center().x + 14.0, r.top());
    let body = Rect::from_min_max(c + vec2(-25.0, 52.0), c + vec2(25.0, 140.0));
    // The outline first, all around; the filling then hides where head and body meet.
    let shown = below(0.0);
    for (grow, col) in [(2.0, Color32::from_gray(245)), (0.0, ACCENT)] {
        round_fill(&shown, body.expand(grow), 20.0 + grow, col);
        shown.circle_filled(c + vec2(0.0, 33.0), 15.0 + grow, col);
    }
    let green = Color32::from_rgb(110, 230, 120);
    let stroke: Vec<_> = (0..=24).map(|i| i as f32 / 24.0).map(|k| c + vec2(-9.0 * (k * 4.2).sin(), 32.0 + 50.0 * k)).collect();
    for end in [stroke[0], stroke[24]] {
        p.circle_filled(end, 2.5, green);
    }
    p.add(Shape::line(stroke, Stroke::new(5.0, green)));
}

/// Somebody speaks, and a caption shows it.
pub(super) fn subtitles(p: &egui::Painter, r: Rect) {
    let c = r.center();
    let screen = Rect::from_center_size(c, vec2(120.0, 72.0));
    round_fill(p, screen, 9.0, Color32::from_gray(66));
    for i in 0..15 {
        let k = i as f32;
        let h = 3.0 + 13.0 * ((k * 0.75).sin() * (k * 0.21 + 0.4).sin()).abs();
        p.vline(c.x + (k - 7.0) * 5.0, c.y - 13.0 - h..=c.y - 13.0 + h, Stroke::new(2.0, Color32::from_rgb(120, 200, 150)));
    }
    for (x, w, now) in [(-38.0, 22.0, false), (-5.0, 34.0, true), (32.0, 28.0, false)] {
        round_fill(p, Rect::from_center_size(c + vec2(x, 20.0), vec2(w, 10.0)), 4.0, if now { ACCENT } else { Color32::from_gray(225) });
    }
}

/// A recording: noise all over it, then only the voice.
fn voice(p: &egui::Painter, r: Rect) {
    let n = 38;
    for i in 0..n {
        let k = i as f32;
        let voice = ((k * 0.42).sin() * (k * 0.13 + 0.6).sin()).abs() * 32.0;
        let noise = 5.0 + 15.0 * (k * k * 1.7).sin().abs();
        let clean = i >= n / 2;
        let (h, col) = if clean { (voice.max(1.0), Color32::from_rgb(120, 200, 150)) } else { (voice * 0.6 + noise, Color32::from_gray(112)) };
        let x = r.left() + 14.0 + (r.width() - 28.0) * k / (n - 1) as f32;
        p.vline(x, r.center().y - h..=r.center().y + h, Stroke::new(2.0, col));
    }
    p.vline(r.center().x, r.top() + 10.0..=r.bottom() - 10.0, Stroke::new(1.5, ACCENT));
}
