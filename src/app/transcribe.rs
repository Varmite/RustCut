//! Captions made from what's said: the Transcribe window, laying what was heard on a subtitle track, sharing the
//! words out again, and the settings for how captions look and move.

use std::sync::atomic::Ordering;

use eframe::egui::{self, Color32, ColorImage, RichText, Sense, TextureHandle, TextureOptions, vec2};
use serde::{Deserialize, Serialize};

use super::settings::{choice, row, section};
use super::widgets::{dial, round_fill, round_image, round_stroke, section_head};
use super::{ACCENT, App, Msg};
use crate::caption::{Case, Enter, Look, Show, presets};
use crate::smart::SPEECH;
use crate::speech::{self, Job, Split, Word};
use crate::text::Text;
use crate::timeline::{ClipRef, Kind, SEC};

/// What to make captions of.
#[derive(Clone, PartialEq, Debug)]
pub enum Source {
    Clips(Vec<ClipRef>),
    Timeline,
    /// The captions of this video track: their words are shared out again.
    Again(usize),
}

/// The last choices in the Transcribe window.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Choices {
    pub split: Split,
    pub style: Text,
}

impl Default for Choices {
    fn default() -> Self {
        Self { split: Split::default(), style: crate::text::captions() }
    }
}

/// Ways to share words out, to begin with.
fn splits() -> [(&'static str, Split); 4] {
    let d = Split::default();
    [
        ("Subtitles", d),
        ("One Line", Split { letters: 32, lines: 1, ..d }),
        ("Few Words", Split { words: 3, letters: 18, lines: 1, pause: 0.4, shortest: 0.3, stay: 0.2, ..d }),
        ("One Word", Split { words: 1, letters: 18, lines: 1, pause: 0.4, shortest: 0.1, stay: 0.1, ..d }),
    ]
}

impl App {
    /// The selected audio clips, also those that are linked to a selected picture.
    pub(super) fn heard(&self) -> Vec<ClipRef> {
        let mut v: Vec<ClipRef> = self.selection.iter().flat_map(|&r| self.timeline.with_links(r)).filter(|r| r.kind == Kind::Audio).collect();
        v.sort_by_key(|r| (r.track, r.start));
        v.dedup();
        v
    }

    pub(super) fn transcribe_label(&self) -> &'static str {
        match () {
            _ if self.listening.is_some() => "Stop Transcribing",
            _ if self.heard().is_empty() => "Transcribe Current Timeline",
            _ => "Transcribe Selected Clips",
        }
    }

    /// Open the window for the selected clips or the timeline, or stop what's running.
    pub(super) fn open_transcribe(&mut self) {
        if let Some(job) = self.listening.take() {
            job.stop.store(true, Ordering::Relaxed);
            return self.status = "Stopped: no captions were made".into();
        }
        let heard = self.heard();
        if self.timeline.audio.iter().all(|t| t.clips.is_empty()) {
            return self.status = "There's no sound on the timeline to transcribe".into();
        }
        self.dialog = Some(super::Dialog::Transcribe(if heard.is_empty() { Source::Timeline } else { Source::Clips(heard) }));
    }

    /// What was being listened to belongs to a project that's closing.
    pub(super) fn stop_listening(&mut self) {
        self.transcript = None;
        if let Some(job) = self.listening.take() {
            job.stop.store(true, Ordering::Relaxed);
        }
    }

    /// Begin listening to these clips alone, or to the whole timeline.
    pub(super) fn transcribe(&mut self, clips: Option<&[ClipRef]>, ctx: &egui::Context) {
        let mut only = self.timeline.clone();
        only.video.clear();
        only.main_off = false;
        if let Some(refs) = clips {
            for (track, t) in only.audio.iter_mut().enumerate() {
                t.clips.retain(|c| refs.contains(&ClipRef { kind: Kind::Audio, track, start: c.start }));
                (t.off, t.solo) = (false, false);
            }
        }
        let len = only.duration();
        let all = std::mem::replace(&mut self.timeline, only);
        let tracks = self.output_program().audio;
        self.timeline = all;
        let job = Job { stop: Default::default(), percent: Default::default() };
        let (stop, percent, tx, tl, ctx) = (job.stop.clone(), job.percent.clone(), self.tx.clone(), self.current_tl, ctx.clone());
        self.listening = Some(job);
        std::thread::spawn(move || {
            let words = speech::transcribe(tracks, len, &stop, &|p| percent.store((p * 100.0) as u32, Ordering::Relaxed));
            if !stop.load(Ordering::Relaxed) {
                let _ = tx.send(Msg::Transcribed { tl, words, stop });
            }
            ctx.request_repaint();
        });
    }

    pub(super) fn on_transcribed(&mut self, tl: usize, words: Result<Vec<Word>, String>, stop: &std::sync::Arc<std::sync::atomic::AtomicBool>) {
        // Stopped, or from a project that was closed.
        if !self.listening.as_ref().is_some_and(|j| std::sync::Arc::ptr_eq(&j.stop, stop)) {
            return;
        }
        self.listening = None;
        match words {
            Ok(w) if w.is_empty() => self.status = "No speech was found".into(),
            Ok(w) => self.transcript = Some((tl, w)),
            Err(e) => self.status = format!("Couldn't transcribe: {e}"),
        }
    }

    /// Runs every frame: how far it is in the status line, and the captions once their timeline is the open one.
    pub(super) fn show_listening(&mut self, ctx: &egui::Context) {
        if let Some(j) = &self.listening {
            self.status = format!("Transcribing… {}%", j.percent.load(Ordering::Relaxed));
            ctx.request_repaint_after(std::time::Duration::from_millis(200));
        }
        // Not in the middle of a drag: it works on a copy of the timeline.
        if let Some((_, words)) = self.transcript.take_if(|t| t.0 == self.current_tl && self.drag.is_none() && self.look_before.is_none()) {
            let c = self.prefs.captions.clone();
            let n = self.lay(speech::captions(&words, &c.split), Some(&c.style));
            self.status = format!("{n} captions made. Select one to change its words, or how all of them look");
        } else if self.transcript.is_some() && self.drag.is_none() {
            self.status = "The captions are ready: open the timeline they are for".into();
        }
    }

    /// The words of a subtitle track, with their times on the timeline.
    fn words_on(&self, track: usize) -> Vec<Word> {
        let mut out: Vec<Word> = Vec::new();
        for c in self.timeline.video.get(track).into_iter().flat_map(|t| &t.clips).filter(|c| c.caption) {
            for (text, start) in c.name.split_whitespace().zip(super::subtitles::times(c)) {
                let start = (c.start + start - c.src_in).clamp(c.start, c.end());
                // It isn't known when a word ended, but about how long one takes.
                out.push(Word { start, end: (start + SEC * (text.chars().count() as i64 * 6 + 12) / 100).min(c.end()), text: text.into() });
            }
        }
        for i in 1..out.len() {
            out[i - 1].end = out[i - 1].end.min(out[i].start);
        }
        out
    }

    fn split_again(&mut self, track: usize) {
        let words = self.words_on(track);
        if words.is_empty() || self.timeline.video[track].locked {
            return;
        }
        let before = self.timeline.clone();
        let clips = self.caption_clips(speech::captions(&words, &self.prefs.captions.split));
        let n = clips.len();
        self.timeline.video[track].clips = clips;
        self.selection.clear();
        self.commit(before);
        self.status = format!("Now {n} captions");
    }

    /// The Transcribe window. True when it's done with.
    pub(super) fn transcribe_ui(&mut self, ui: &mut egui::Ui, from: &Source) -> bool {
        ui.set_width(620.0);
        let ready = speech::ready();
        let again = matches!(from, Source::Again(_));
        ui.label(RichText::new(match from {
            Source::Clips(_) => "Transcribe Selected Clips",
            Source::Timeline => "Transcribe Current Timeline",
            Source::Again(_) => "Split Captions Again",
        }).size(18.0).color(Color32::from_gray(240)));
        let clips = |n: usize| if n == 1 { "the selected clip".into() } else { format!("the {n} selected clips") };
        ui.add(egui::Label::new(RichText::new(match from {
            Source::Clips(r) => format!("Writes down the English spoken in {} and lays it on a subtitle track. It works on this PC; no sound leaves it.", clips(r.len())),
            Source::Timeline => "Writes down the English spoken on this timeline and lays it on a subtitle track. It works on this PC; no sound leaves it.".into(),
            Source::Again(_) => "The same words, shared out differently. How they look stays as it is.".into(),
        }).weak()).wrap());
        if !ready && !again {
            ui.add_space(8.0);
            self.speech_item(ui);
            if !crate::ff::installed() {
                ui.label("FFmpeg is needed too:");
                self.ffmpeg_ui(ui);
            }
        }
        let room = (ui.ctx().content_rect().height() - if ready || again { 230.0 } else { 390.0 }).max(120.0);
        egui::ScrollArea::vertical().max_height(room).show(ui, |ui| {
            if !again {
                section(ui, "Style");
                let now = self.prefs.captions.style.clone();
                if let Some(t) = self.style_tiles(ui, &now) {
                    self.prefs.captions.style = t;
                }
                ui.weak("All of it can be changed later: select a caption and see the inspector.");
            }
            section(ui, "Captions");
            let s = &mut self.prefs.captions.split;
            ui.horizontal(|ui| {
                for (name, preset) in splits() {
                    if ui.selectable_label(*s == preset, name).clicked() {
                        *s = preset;
                    }
                }
            });
            ui.add_space(4.0);
            let secs = |v| egui::DragValue::new(v).speed(0.01).fixed_decimals(2).suffix(" s");
            row(ui, "Words at once", "The most words in one caption", |ui| {
                ui.add(egui::DragValue::new(&mut s.words).speed(0.05).range(0..=20).custom_formatter(|v, _| if v == 0.0 { "As many as fit".into() } else { format!("{v}") }))
            });
            row(ui, "Letters in a line", "Longer lines go on in the next line or the next caption", |ui| ui.add(egui::DragValue::new(&mut s.letters).speed(0.1).range(5..=80)));
            row(ui, "Lines", "The most lines in one caption", |ui| ui.add(egui::DragValue::new(&mut s.lines).speed(0.02).range(1..=4)));
            row(ui, "New one after a pause of", "A pause this long always starts a new caption", |ui| ui.add(secs(&mut s.pause).range(0.1..=5.0)));
            row(ui, "New one for each sentence", "", |ui| ui.checkbox(&mut s.sentences, ""));
            row(ui, "Shown for at least", "Unless the next caption comes sooner", |ui| ui.add(secs(&mut s.shortest).range(0.0..=5.0)));
            row(ui, "Stays after its last word", "Unless the next caption comes sooner", |ui| ui.add(secs(&mut s.stay).range(0.0..=5.0)));
        });
        ui.add_space(10.0);
        let (mut go, mut done) = (false, false);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
            go = ui.add_enabled(ready || again, egui::Button::new(if again { "Split" } else { "Transcribe" })).on_disabled_hover_text("Download the speech recognition first").clicked();
            done = ui.button("Cancel").clicked();
        });
        if go || (ready || again) && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            let ctx = ui.ctx().clone();
            match from {
                Source::Clips(r) => self.transcribe(Some(r), &ctx),
                Source::Timeline => self.transcribe(None, &ctx),
                Source::Again(track) => self.split_again(*track),
            }
            done = true;
        }
        done
    }

    /// The speech model for Settings ▸ Downloads, the welcome and the Transcribe window.
    pub(super) fn speech_item(&mut self, ui: &mut egui::Ui) {
        super::downloads::item(ui, super::downloads::subtitles, "Transcription", "Optional", "Writes down what's said in English and makes captions of it, word by word if you like. Works offline.", |ui| {
            if SPEECH.installed() {
                return super::downloads::done(ui, "Installed");
            }
            self.kit_ui(ui, &SPEECH, "Transcription", "Transcribing needs this model once", "Whisper large-v3-turbo by OpenAI, converted by the whisper.cpp project; both MIT", true);
        });
    }

    /// Every style as a small moving picture. Returns the one that was clicked.
    fn style_tiles(&mut self, ui: &mut egui::Ui, now: &Text) -> Option<Text> {
        const SIZE: egui::Vec2 = vec2(110.0, 46.0);
        let own = self.prefs.caption_styles.clone();
        let all = presets().into_iter().map(|(n, t)| (n.to_string(), t, false)).chain(own.into_iter().map(|(n, t)| (n, t, true)));
        let (mut pick, mut drop) = (None, None);
        let time = ui.input(|i| i.time);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
            for (name, style, own) in all {
                let (rect, resp) = ui.allocate_exact_size(SIZE + vec2(0.0, 18.0), Sense::click());
                resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &name));
                if !ui.is_rect_visible(rect) {
                    continue;
                }
                let pic = egui::Rect::from_min_size(rect.min, SIZE);
                let id = resp.id.with("picture");
                let old: Option<TextureHandle> = ui.data(|d| d.get_temp(id));
                // They only move while this is animated at all; one still picture otherwise.
                let moving = self.prefs.animations;
                if moving || old.is_none() {
                    let img = sample(&style, if moving { time % 2.4 } else { 0.8 }, ui.pixels_per_point());
                    let img = ColorImage::from_rgba_premultiplied([img.w, img.h], &img.to_rgba());
                    match old {
                        Some(mut t) => t.set(img, TextureOptions::LINEAR),
                        None => {
                            let t = ui.ctx().load_texture("caption-style", img, TextureOptions::LINEAR);
                            ui.data_mut(|d| d.insert_temp(id, t));
                        }
                    }
                    if moving {
                        ui.ctx().request_repaint_after(std::time::Duration::from_millis(50));
                    }
                }
                let p = ui.painter();
                round_fill(p, pic, 6.0, Color32::from_gray(62));
                if let Some(t) = ui.data(|d| d.get_temp::<TextureHandle>(id)) {
                    round_image(p, &t, pic, 6.0);
                }
                let on = Text { text: now.text.clone(), times: now.times.clone(), ..style.clone() } == *now;
                if on || resp.hovered() {
                    round_stroke(p, pic, 6.0, egui::Stroke::new(1.5, if on { ACCENT } else { Color32::from_gray(150) }), egui::StrokeKind::Inside);
                }
                p.with_clip_rect(rect).text(egui::pos2(rect.center().x, rect.bottom() - 6.0), egui::Align2::CENTER_CENTER, &name, egui::FontId::proportional(11.0), Color32::from_gray(if on { 240 } else { 185 }));
                if resp.clicked() {
                    pick = Some(Text { text: now.text.clone(), times: now.times.clone(), ..style });
                }
                if own {
                    resp.context_menu(|ui| {
                        if ui.button("Delete Style").clicked() {
                            drop = Some(name.clone());
                            ui.close();
                        }
                    });
                }
            }
        });
        if let Some(name) = drop {
            self.prefs.caption_styles.remove(&name);
        }
        pick
    }

    /// Everything about how a track's captions look, in the inspector.
    pub(super) fn caption_look_ui(&mut self, ui: &mut egui::Ui, t: &mut Text) {
        if section_head(ui, "Track Style", "The usual look again") {
            *t = crate::text::captions();
        }
        ui.weak("For every caption on this track");
        if let Some(new) = self.style_tiles(ui, t) {
            *t = new;
        }
        ui.horizontal(|ui| {
            let id = ui.scope_id().with("own-style");
            let mut name: String = ui.data(|d| d.get_temp(id)).unwrap_or_default();
            ui.add(egui::TextEdit::singleline(&mut name).hint_text("Name of your own style").desired_width((ui.available_width() - 60.0).max(60.0)));
            let ok = !name.trim().is_empty() && !presets().iter().any(|p| p.0 == name.trim());
            if ui.add_enabled(ok, egui::Button::new("Save")).on_hover_text("Keep this look for other tracks and projects. Right-click its picture to delete it").clicked() {
                self.prefs.caption_styles.insert(name.trim().into(), Text { text: String::new(), times: Vec::new(), ..t.clone() });
                name.clear();
            }
            ui.data_mut(|d| d.insert_temp(id, name));
        });

        let d = crate::text::captions();
        let mut l = t.look.unwrap_or_default();
        let usual = Look::default();
        section_head(ui, "Letters", "");
        super::compose::text_style_ui(ui, t);
        row(ui, "Capitals", "", |ui| choice(ui, "caption-case", &mut l.case, &[(Case::AsWritten, "As written".into()), (Case::Upper, "ALL CAPITALS".into()), (Case::Lower, "all small".into())]));
        let mut signs = !l.bare;
        row(ui, "Punctuation", "Full stops, commas and such", |ui| ui.checkbox(&mut signs, ""));
        l.bare = !signs;
        let [x, y] = &mut t.center;
        for (name, v, range, d) in [
            ("Size", &mut t.size, 0.02..=0.3, d.size),
            ("Letter spacing", &mut t.tracking, -0.1..=0.5, d.tracking),
            ("Position X", x, 0.0..=1.0, d.center[0]),
            ("Position Y", y, 0.0..=1.0, d.center[1]),
            ("Line width", &mut t.wrap, 0.2..=1.0, d.wrap),
            ("Line spacing", &mut t.leading, 0.8..=2.0, d.leading),
            ("Outline", &mut t.outline, 0.0..=0.02, d.outline),
            ("Opacity", &mut t.opacity, 0.0..=1.0, d.opacity),
        ] {
            dial(ui, name, v, range, false, d);
        }

        section_head(ui, "Words", "");
        row(ui, "Shown", "", |ui| choice(ui, "caption-show", &mut l.show, &[(Show::All, "All at once".into()), (Show::Grow, "Each as it's said".into()), (Show::One, "Only the one being said".into())]));
        let color = |ui: &mut egui::Ui, name: &str, tip: &str, on: &mut bool, c: &mut [f32; 4]| {
            row(ui, name, tip, |ui| {
                ui.checkbox(on, "");
                ui.add_enabled_ui(*on, |ui| ui.color_edit_button_rgba_unmultiplied(c));
            })
        };
        color(ui, "Spoken word's colour", "The colour of the word being said", &mut l.mark, &mut l.mark_color);
        color(ui, "Box behind it", "A box behind the word being said", &mut l.chip, &mut l.chip_color);
        row(ui, "Line under it", "In the spoken word's colour", |ui| ui.checkbox(&mut l.underline, ""));
        row(ui, "Words said keep it", "Words that were said keep the colour and line, as in karaoke", |ui| ui.checkbox(&mut l.keep, ""));
        dial(ui, "Spoken word's size", &mut l.grow, 0.5..=2.0, false, usual.grow);
        dial(ui, "Other words", &mut l.others, 0.0..=1.0, false, usual.others).on_hover_text("How much of the words that aren't being said shows");

        section_head(ui, "Animation", "");
        let ways = [(Enter::None, "None"), (Enter::Fade, "Fade"), (Enter::Pop, "Pop"), (Enter::Rise, "Rise"), (Enter::Drop, "Drop"), (Enter::Slide, "Slide")].map(|(e, n)| (e, n.to_string()));
        row(ui, "Comes in", "The caption, or each word while they come one by one", |ui| choice(ui, "caption-enter", &mut l.enter, &ways));
        ui.add_enabled_ui(l.enter != Enter::None, |ui| {
            row(ui, "Leaves the same way", "", |ui| ui.checkbox(&mut l.leave, ""));
            dial(ui, "Seconds", &mut l.secs, 0.05..=1.0, false, usual.secs);
        });

        section_head(ui, "Box and Shadow", "");
        ui.weak("Their colours are with the letters'. A clear box colour: no box.");
        row(ui, "A box for each line", "", |ui| ui.checkbox(&mut l.each_line, ""));
        dial(ui, "Box roundness", &mut l.round, 0.0..=1.0, false, usual.round);
        dial(ui, "Box padding", &mut t.padding, 0.0..=0.1, false, d.padding);
        dial(ui, "Shadow distance", &mut t.shadow, 0.0..=0.05, false, d.shadow);
        dial(ui, "Shadow softness", &mut l.soft, 0.0..=0.1, false, usual.soft).on_hover_text("Without a distance it's a glow");
        t.look = (l != usual).then_some(l);
    }
}

/// A style on a tile, `at` seconds into three words said over two seconds.
fn sample(style: &Text, at: f64, scale: f32) -> crate::comp::Img {
    // Big enough to be read there, everything in proportion.
    let k = 0.38 / style.size.max(0.01) * if style.look.is_some_and(|l| l.show == Show::One) { 1.25 } else { 1.0 };
    let t = |s: f64| (s * SEC as f64) as i64;
    let mut s = Text { text: "Say it loud".into(), center: [0.5, 0.5], align: crate::text::Align::Center, size: style.size * k, outline: style.outline * k, shadow: style.shadow * k, padding: (style.padding * k).min(0.12), wrap: 0.0, times: vec![0, t(0.1), t(0.7), t(1.3), t(2.3)], ..style.clone() };
    if let Some(l) = &mut s.look {
        l.soft = (l.soft * k).min(0.15);
    }
    crate::text::render_at(&s, t(at), (110.0 * scale) as usize, (46.0 * scale) as usize)
}
