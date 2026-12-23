//! Smart Mask's controls and viewer strokes, shared by the Compose page (a node) and the Color page (a tab).

use std::sync::atomic::Ordering;

use eframe::egui::{self, Color32, ColorImage, Pos2, Rect, RichText, Stroke as Line, pos2};

use super::App;
use super::compose::Target;
use super::widgets::dial;
use crate::smart::{self, Kit, N, SmartMask, Stroke};
use crate::timeline::{ClipRef, SEC};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Go {
    /// Just the frame with the newest strokes.
    Frame,
    Forward,
    Backward,
    Both,
}

/// The edge settings (on the Compose page these are the node's animatable values instead).
pub fn edge_ui(ui: &mut egui::Ui, m: &mut SmartMask) {
    dial(ui, "Refine Edge", &mut m.refine, 0.0..=1.0, false, 1.0).on_hover_text("Follow the picture's own edges: for hair and other fine detail");
    dial(ui, "Grow", &mut m.grow, -0.05..=0.05, false, 0.0);
    dial(ui, "Softness", &mut m.soft, 0.0..=50.0, false, 0.0);
}

impl App {
    /// Strokes, tracking and Invert. Returns what to run.
    pub(super) fn smart_ui(&mut self, ui: &mut egui::Ui, m: &mut SmartMask, r: ClipRef) -> Option<Go> {
        ui.add_enabled_ui(self.track_job.is_none(), |ui| {
            ui.horizontal(|ui| {
                ui.label("Model");
                ui.selectable_value(&mut self.prefs.smart_best, false, "Fast").on_hover_text("Follows a thing quickly. Its edges come from a small mask and the picture's brightness");
                ui.selectable_value(&mut self.prefs.smart_best, true, "Best").on_hover_text("A bigger model that loses things less often, and a second one that finds hair, fur and soft edges in the full picture, up to 4K. Made for graphics cards");
            });
        });
        let best = self.prefs.smart_best;
        if !Kit::of(best).installed() {
            self.model_ui(ui, best, false);
            return None;
        }
        let mut go = None;
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.smart_add, true, "Add").on_hover_text("Draw over the person or thing in the viewer");
            ui.selectable_value(&mut self.smart_add, false, "Take Away").on_hover_text("Draw over parts that don't belong (or hold Alt)");
            ui.toggle_value(&mut self.smart_show, "Show").on_hover_text("Tint the selection in the viewer");
            if ui.add_enabled(!m.strokes.is_empty() && self.track_job.is_none(), egui::Button::new("Start Over")).on_hover_text("Remove every stroke and the tracking").clicked() {
                m.strokes.clear();
                m.masks.clear();
            }
        });
        if let Some(j) = &self.track_job {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Working… (the first time takes a few seconds)");
                if ui.button("Stop").clicked() {
                    j.stop.store(true, Ordering::Relaxed);
                }
            });
        } else {
            ui.add_enabled_ui(m.strokes.iter().any(|s| s.add), |ui| {
                ui.horizontal(|ui| {
                    for (name, what, tip) in [("Track Clip", Go::Both, "Follow it through the whole clip"), ("Backward", Go::Backward, "Follow it to the start of the clip"), ("Forward", Go::Forward, "Follow it to the end of the clip")] {
                        if ui.button(name).on_hover_text(tip).clicked() {
                            go = Some(what);
                        }
                    }
                });
            });
        }
        let hint = if m.strokes.is_empty() {
            "Draw a line over a person or thing in the viewer.".to_string()
        } else {
            let frames = self.timeline.get(r).map_or(0, |c| m.masks.range(c.file_range().0..c.file_range().1).count());
            format!("{frames} frames done. Where it goes wrong, draw a correction there and track again.")
        };
        ui.add(egui::Label::new(RichText::new(hint).weak()).wrap());
        ui.checkbox(&mut m.invert, "Invert (everything but this)");
        go
    }

    /// Getting a model. `brief`: the details are in the button's hint.
    pub(super) fn model_ui(&mut self, ui: &mut egui::Ui, best: bool, brief: bool) {
        let kit = Kit::of(best);
        let (name, made) = if best {
            ("Best", "SAM 2.1 Large by Meta, converted by Diffusion Studio, and ViTMatte by HUST, converted by Xenova; both Apache 2.0")
        } else {
            ("Fast", "SAM 2.1 Tiny by Meta, Apache 2.0, converted by square-zero-labs")
        };
        if self.kit_ui(ui, kit, name, "Smart Mask needs this model once", made, brief) {
            self.prefs.smart_best = best;
        }
    }

    /// Getting a model: its button, how far it is, or what went wrong. `need`: who needs it. True when it's pressed.
    pub(super) fn kit_ui(&mut self, ui: &mut egui::Ui, kit: &'static Kit, name: &str, need: &str, made: &str, brief: bool) -> bool {
        let now = kit.download().lock().unwrap().clone();
        let mb = kit.size() as f32 / 1e6;
        let about = format!("{need}: about {mb:.0} MB ({made}) from huggingface.co. It then works offline; your video never leaves this PC.");
        if !brief {
            ui.add(egui::Label::new(&about).wrap());
        }
        if let Some(Ok(p)) = now {
            ui.add(egui::ProgressBar::new(p).text(format!("{name}  {:.0} of {mb:.0} MB", p * mb)));
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(200));
            return false;
        }
        if let Some(Err(e)) = now {
            ui.colored_label(Color32::from_rgb(230, 110, 90), format!("Didn't work: {e}"));
        }
        if super::widgets::round_button(ui, &format!("Download {name} ({mb:.0} MB)"), false).on_hover_text(about).clicked() {
            *kit.download().lock().unwrap() = Some(Ok(0.0));
            std::thread::spawn(|| smart::download(kit));
            return true;
        }
        false
    }

    /// Shows the selection and strokes over the picture (`img`) and takes new ones. True when `m` got a stroke.
    pub(super) fn smart_overlay(&mut self, ui: &egui::Ui, resp: &egui::Response, clip: Rect, img: Rect, r: ClipRef, m: &mut SmartMask) -> bool {
        let t = self.clip_time(r);
        let frame = self.clip_fps(r).time_of(1);
        let painter = ui.painter().with_clip_rect(clip);
        if self.smart_show
            // The frame on screen is the last one that has begun, not the nearest.
            && let Some(mask) = m.masks.range(..=t).next_back().map(|k| k.1).or(m.at(t))
        {
            let key = (mask.clone(), m.invert);
            if self.smart_tex.as_ref().is_none_or(|s| s.0 != key) {
                let (size, k) = match crate::matte::of(mask) {
                    Some(f) => f.small(1280),
                    None => ([N, N], smart::unpack(mask).into_iter().map(|v| (v > 0.0) as u8 as f32).collect()),
                };
                let px = k.into_iter().map(|k| Color32::from_rgba_unmultiplied(255, 70, 40, (110.0 * if m.invert { 1.0 - k } else { k }) as u8)).collect();
                self.smart_tex = Some((key, ui.ctx().load_texture("smart-mask", ColorImage::new(size, px), egui::TextureOptions::LINEAR)));
            }
            let tex = &self.smart_tex.as_ref().unwrap().1;
            painter.image(tex.id(), img, Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)), Color32::WHITE);
        }
        let draw = |points: &[[f32; 2]], add: bool| {
            let color = if add { Color32::from_rgb(110, 230, 120) } else { Color32::from_rgb(255, 90, 90) };
            let at: Vec<Pos2> = points.iter().map(|p| pos2(img.left() + p[0] * img.width(), img.top() + p[1] * img.height())).collect();
            for p in [at.first(), at.last()].into_iter().flatten() {
                painter.circle(*p, 4.0, color, Line::new(1.0, Color32::BLACK));
            }
            painter.add(egui::Shape::line(at, Line::new(3.0, color)));
        };
        for s in m.strokes.iter().filter(|s| s.t <= t + SEC / 1000 && t - s.t < frame) {
            draw(&s.points, s.add);
        }
        if self.track_job.is_some() || !Kit::of(self.prefs.smart_best).installed() {
            self.smart_stroke.clear();
            return false;
        }
        if resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
        }
        let (down, alt) = ui.input(|i| (i.pointer.primary_down(), i.modifiers.alt));
        let add = self.smart_add != alt;
        if down && resp.is_pointer_button_down_on() {
            self.timeline_mon.pause(&self.audio);
            if let Some(p) = resp.interact_pointer_pos().filter(|p| !self.smart_stroke.is_empty() || img.contains(*p)) {
                let p = [((p.x - img.left()) / img.width()).clamp(0.0, 1.0), ((p.y - img.top()) / img.height()).clamp(0.0, 1.0)];
                if self.smart_stroke.last().is_none_or(|l| (l[0] - p[0]).hypot(l[1] - p[1]) > 0.004) {
                    self.smart_stroke.push(p);
                }
            }
            draw(&self.smart_stroke, add);
            return false;
        }
        let points = std::mem::take(&mut self.smart_stroke);
        // Take Away means nothing before there's a selection.
        if points.is_empty() || !add && m.masks.is_empty() {
            return false;
        }
        // The frame's own time, where it's known.
        let here = |k: &i64| *k <= t + SEC / 1000 && t - *k < frame;
        let t = m.masks.range(..=t + SEC / 1000).next_back().map(|(k, _)| *k).filter(here).or(m.strokes.iter().map(|s| s.t).find(here)).unwrap_or(t);
        m.anchor(t);
        m.strokes.push(Stroke { t, points, add });
        true
    }

    /// Run the model for clip `r`: strokes on other frames it passes count as corrections.
    pub(super) fn start_smart(&mut self, r: ClipRef, target: Target, go: Go, ctx: &egui::Context) {
        let mask = match target {
            Target::Node(id) => self.comp_of(r).node(id).and_then(|n| if let crate::comp::Op::Smart(m) = &n.op { Some(m.clone()) } else { None }),
            Target::Grade(i) => self.grade_of(r).nodes().nth(i).and_then(|n| n.smart.clone()),
            Target::Window(_) => None,
        };
        let (Some(mask), Some(c)) = (mask, self.timeline.get(r)) else { return };
        if c.adjust || crate::decode::is_generator(&self.media[c.media].path) {
            self.status = "Smart Mask works on video clips and photos".into();
            return;
        }
        let t = self.clip_time(r);
        // Only strokes inside the clip as it's cut now, on frames that say what to select.
        let mut drawn: Vec<i64> = mask.strokes.iter().filter(|s| s.add && s.t >= c.file_range().0 - SEC / 10 && s.t < c.file_range().1).map(|s| s.t).collect();
        drawn.sort();
        let (Some(&first), Some(&last)) = (drawn.first(), drawn.last()) else {
            self.status = "Draw over the person or thing first".into();
            return;
        };
        // The first strokes say what the thing is: the model looks at that frame before any other.
        let root = mask.strokes.iter().map(|s| s.t).find(|t| drawn.contains(t)).unwrap_or(first);
        let mut passes = match go {
            Go::Frame => vec![(mask.strokes.last().map_or(first, |s| s.t), true, false)],
            Go::Forward => vec![(drawn.iter().rev().find(|k| **k <= t + SEC / 1000).copied().unwrap_or(first), true, true)],
            Go::Backward => vec![(drawn.iter().find(|k| **k + self.clip_fps(r).time_of(1) > t).copied().unwrap_or(last), false, true)],
            Go::Both => vec![(first, true, true), (first, false, true)],
        };
        if passes[0].0 != root {
            passes.insert(0, (root, true, false));
        }
        self.start_track(r, target, passes, ctx);
    }
}
