//! What RustCut fetches from the internet: FFmpeg by itself at the first start, the rest when asked. Shown by the
//! welcome at the first start and by Settings ▸ Downloads.

use std::sync::atomic::Ordering;

use eframe::egui::{self, Color32, RichText};

use super::App;
use super::settings::section;
use crate::ff::{self, Step};
use crate::update;

const RED: Color32 = Color32::from_rgb(230, 110, 90);

fn done(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(format!("✔  {text}")).color(Color32::from_rgb(120, 190, 120)));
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
        if !self.prefs.welcomed {
            self.prefs.welcomed = true;
            if !ff::installed() || !crate::smart::installed() {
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
                if ui.button(format!("Install FFmpeg ({mb:.0} MB)")).clicked() {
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

    /// Everything there is to download, each with its state.
    pub(super) fn downloads_ui(&mut self, ui: &mut egui::Ui) {
        let text = |ui: &mut egui::Ui, t: &str| ui.add(egui::Label::new(RichText::new(t).weak()).wrap());
        section(ui, "FFmpeg");
        text(ui, "Opens ProRes, DNxHR, Ogg, EXR and more, and renders H.265, AV1, ProRes, DNxHR and MKV. Free software (GPL), from Gyan Doshi's builds on github.com.");
        self.ffmpeg_ui(ui);
        section(ui, "Smart Mask model (optional)");
        if crate::smart::installed() {
            text(ui, "Cuts out a person or thing you draw over, and follows it.");
            done(ui, "Installed");
        } else {
            self.model_ui(ui);
        }
        section(ui, "NVIDIA Audio Effects (optional)");
        if self.nvidia_ui(ui) {
            text(ui, "Noise removal, echo removal and restoring detail, on the graphics card.");
            done(ui, "Installed");
        }
    }
}
