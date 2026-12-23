//! Noise removal in the inspector, and getting NVIDIA's part of it.

use eframe::egui::{self, Color32};

use super::App;
use super::widgets::{dial, section_head};
use crate::clean::{self, Clean, Detail, Engine};
use crate::nvafx::{self, Step};
use crate::timeline::ClipRef;

const RED: Color32 = Color32::from_rgb(230, 110, 90);

impl App {
    /// The switch, the strength and how far it is, for audio clip `r`.
    pub(super) fn clean_ui(&mut self, ui: &mut egui::Ui, r: ClipRef) {
        let Some(clip) = self.timeline.get(r).cloned() else { return };
        let mut new = clip.clean;
        if section_head(ui, "Noise Removal", "Back to the sound as recorded") {
            new = None;
        }
        let mut on = new.is_some();
        if ui.checkbox(&mut on, "Remove background noise").on_hover_text("For speech: fans, hiss, hum, traffic, keyboards. Music counts as noise.").changed() {
            new = on.then(Clean::default);
        }
        if let Some(c) = &mut new {
            ui.horizontal(|ui| {
                ui.label("Method");
                egui::ComboBox::from_id_salt("clean-engine").selected_text(if c.how.engine == Engine::Standard { "Standard" } else { "NVIDIA" }).show_ui(ui, |ui| {
                    ui.selectable_value(&mut c.how.engine, Engine::Standard, "Standard").on_hover_text("Works on every PC");
                    ui.selectable_value(&mut c.how.engine, Engine::Nvidia, "NVIDIA").on_hover_text("NVIDIA Audio Effects: also takes out room echo and restores detail. Needs an RTX card.");
                });
            });
            if c.how.engine == Engine::Nvidia {
                ui.horizontal(|ui| {
                    ui.label("Take out");
                    ui.checkbox(&mut c.how.noise, "Noise");
                    ui.checkbox(&mut c.how.echo, "Room echo");
                });
                ui.horizontal(|ui| {
                    ui.label("Restore detail");
                    let all = [(Detail::Off, "Off"), (Detail::Low, "Muffled recording"), (Detail::Phone, "Telephone")];
                    egui::ComboBox::from_id_salt("clean-detail").selected_text(all.iter().find(|a| a.0 == c.how.detail).map_or("", |a| a.1)).show_ui(ui, |ui| {
                        for (d, name) in all {
                            ui.selectable_value(&mut c.how.detail, d, name);
                        }
                    });
                })
                .response
                .on_hover_text("Fill in the high tones a poor recording lacks. Leave it off for good recordings: it makes up everything over 8 kHz (Telephone: over 4 kHz) anew.");
            } else {
                c.how = Clean::default().how;
            }
            let mut percent = c.strength * 100.0;
            if dial(ui, "Strength (%)", &mut percent, 0.0..=100.0, false, 85.0).on_hover_text("How much of it goes. A little left often sounds more natural than none.").changed() {
                c.strength = percent / 100.0;
            }
        }
        if new != clip.clean {
            self.look_before.get_or_insert_with(|| self.timeline.clone()); // one undo step per drag
            if let Some(c) = self.timeline.get_mut(r) {
                c.clean = new;
            }
        }
        let Some(c) = new.filter(|c| c.how.works()) else { return };
        if c.how.engine == Engine::Nvidia && !self.nvidia_ui(ui, false) {
            return;
        }
        let (from, to) = clip.file_range();
        match clean::progress(&clean::Want { path: self.media[clip.media].path.clone(), how: c.how, from, to }) {
            Ok(p) if p < 1.0 => {
                ui.add(egui::ProgressBar::new(p).text(format!("Cleaning  {:.0}%", p * 100.0))).on_hover_text("You hear the original until it's done");
            }
            Ok(_) => {
                ui.weak("Ready");
            }
            Err(e) => {
                ui.add(egui::Label::new(egui::RichText::new(format!("Didn't work: {e}")).color(RED)).wrap());
                if ui.button("Try Again").clicked() {
                    clean::retry();
                }
            }
        }
    }

    /// What's still needed for NVIDIA's effects, with the button that gets it. True: nothing.
    pub(super) fn nvidia_ui(&mut self, ui: &mut egui::Ui, brief: bool) -> bool {
        let step = nvafx::STEP.lock().unwrap().clone();
        if nvafx::installed() {
            if step == Step::Installing {
                std::thread::spawn(nvafx::tidy);
                clean::retry();
            }
            return true;
        }
        let soon = || ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
        let text = |ui: &mut egui::Ui, t: &str| ui.add(egui::Label::new(t).wrap());
        let card = match nvafx::card() {
            None => {
                soon();
                ui.weak("Looking for a graphics card…");
                return false;
            }
            Some(Err(why)) => {
                ui.add(egui::Label::new(egui::RichText::new(format!("{why}. Standard works on every PC.")).color(RED)).wrap());
                return false;
            }
            Some(Ok(c)) => c,
        };
        let mb = card.size() / 1_000_000;
        let about = format!("Your {} can run NVIDIA Audio Effects. It needs one download from nvidia.com: {mb} MB, the version for {} cards. NVIDIA's own installer then opens, where you accept its licence. It works offline; your sound never leaves this PC.", card.name, card.series());
        let get = |ui: &mut egui::Ui, label: &str| {
            if super::widgets::round_button(ui, label, false).on_hover_text(&about).clicked() {
                *nvafx::STEP.lock().unwrap() = Step::Loading(0.0);
                std::thread::spawn(|| nvafx::get(card));
            }
        };
        match step {
            Step::Idle | Step::Failed(_) => {
                if !brief {
                    text(ui, &about);
                }
                if let Step::Failed(e) = &step {
                    ui.add(egui::Label::new(egui::RichText::new(format!("Didn't work: {e}")).color(RED)).wrap());
                }
                get(ui, &format!("Download and Install ({mb} MB)"));
            }
            Step::Loading(p) => {
                soon();
                ui.add(egui::ProgressBar::new(p).text(format!("Downloading  {:.0} of {} MB", p * card.size() as f32 / 1e6, card.size() / 1_000_000)));
                if ui.button("Cancel").clicked() {
                    nvafx::CANCEL.store(true, std::sync::atomic::Ordering::Relaxed);
                }
            }
            Step::Checking => {
                soon();
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Checking that it's from NVIDIA…");
                });
            }
            Step::Installing => {
                soon();
                text(ui, "Follow NVIDIA's installer. This carries on by itself when it's done.");
                get(ui, "Open the Installer Again");
            }
        }
        false
    }
}
