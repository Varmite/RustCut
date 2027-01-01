//! Sound page: track meters, the audio tracks and the mixer (also on the Edit page).

use eframe::egui::{self, Align2, Color32, FontId, Rect, Sense, Stroke, pos2, vec2};

use super::widgets::{FIELD, STRIP, bare, meter_column, meter_y, number, pane, round_fill, thin_slider, title};
use super::{ACCENT, App, Page};
use crate::loud::{Loud, Meter, lufs};
use crate::player::Seg;
use crate::timeline::{Clip, ClipRef, Kind, SEC, Timeline, Track};

const GREEN: Color32 = Color32::from_rgb(63, 144, 98);

impl App {
    pub(super) fn sound_page(&mut self, ui: &mut egui::Ui) {
        self.update_track_levels();
        if self.panels.sound_meters {
            egui::Panel::top("sound-top").resizable(true).default_size(ui.available_height() * 0.2).frame(bare()).show(ui, |ui| {
                let w = ui.available_width() * 0.178;
                egui::Panel::right("sound-viewer").resizable(true).default_size(w).frame(bare()).show(ui, |ui| {
                    let rect = ui.available_rect_before_wrap();
                    ui.allocate_rect(rect, Sense::hover());
                    // Too small for the zoom of the other pages' viewers.
                    let zoom = self.timeline_mon.zoom.take();
                    self.timeline_mon.paint(ui, rect, "No picture here");
                    self.timeline_mon.zoom = zoom;
                });
                egui::Panel::right("sound-main").exact_size(96.0).frame(pane()).show(ui, |ui| super::widgets::meters(ui, &self.meters, &["L", "R"]));
                egui::CentralPanel::default().frame(pane()).show(ui, |ui| {
                    let names: Vec<String> = (1..=self.track_levels.len()).map(|i| i.to_string()).collect();
                    super::widgets::meters(ui, &self.track_levels, &names.iter().map(|n| n.as_str()).collect::<Vec<_>>());
                });
            });
        }
        let fill = egui::Frame::new().fill(STRIP).inner_margin(egui::Margin::symmetric(10, 0));
        egui::Panel::top("sound-transport").exact_size(34.0).frame(fill).show(ui, |ui| {
            let row = ui.max_rect();
            ui.horizontal_centered(|ui| {
                ui.label(egui::RichText::new(self.fps().timecode(self.timeline_mon.playhead)).size(17.0).strong());
                ui.add_space(20.0);
                let name = self.timelines[self.current_tl].name.clone();
                super::widgets::drop_menu(ui, &name, |ui| self.timelines_menu(ui));
            });
            let mid = Rect::from_center_size(row.center(), vec2(190.0, row.height()));
            self.transport_buttons(&mut ui.new_child(egui::UiBuilder::new().max_rect(mid).layout(egui::Layout::left_to_right(egui::Align::Center))), false);
        });
        if self.panels.sound_inspector {
            egui::Panel::right("sound-inspector").resizable(true).default_size(320.0).frame(pane()).show(ui, |ui| self.inspector_ui(ui));
        }
        if self.panels.sound_pool || self.effects.on {
            let pool = self.panels.sound_pool;
            egui::Panel::left("sound-pool").resizable(true).default_size(340.0).frame(bare()).show(ui, |ui| {
                self.library_ui(ui, pool, |app, ui| {
                    egui::CentralPanel::default().frame(pane()).show(ui, |ui| app.pool_ui(ui, Page::Edit));
                });
            });
        }
        if self.panels.mixer[1] {
            self.mixer_panel(ui);
        }
        egui::CentralPanel::default().frame(bare()).show(ui, |ui| self.timeline_ui(ui));
    }

    /// The mixer beside the timeline, as wide as its tracks need (it scrolls past eight).
    pub(super) fn mixer_panel(&mut self, ui: &mut egui::Ui) {
        self.update_track_levels();
        let w = 62.0 * (self.timeline.audio.len().min(8) + 1) as f32 + 24.0;
        egui::Panel::right("mixer").exact_size(w.max(170.0)).frame(pane()).show(ui, |ui| {
            title(ui, "Mixer", |_| {});
            ui.add_space(4.0);
            egui::ScrollArea::horizontal().auto_shrink(false).show(ui, |ui| {
                ui.horizontal_top(|ui| {
                    let h = ui.available_height();
                    let mut top = 0.0;
                    for i in 0..self.timeline.audio.len() {
                        ui.allocate_ui_with_layout(vec2(56.0, h), egui::Layout::top_down(egui::Align::Center), |ui| top = self.channel_ui(ui, i));
                    }
                    ui.allocate_ui_with_layout(vec2(56.0, h), egui::Layout::top_down(egui::Align::Center), |ui| self.main_ui(ui, top));
                });
            });
        });
    }

    /// The whole mix's fader, with its dB box at `top` like the tracks' own.
    fn main_ui(&mut self, ui: &mut egui::Ui, top: f32) {
        let before = self.timeline.clone();
        channel_head(ui, "Main", Color32::from_rgb(60, 130, 190)).on_hover_text("Everything together, as it's rendered");
        ui.add_space((top - ui.cursor().top() - 17.0 - 4.0 - ui.spacing().item_spacing.y).max(4.0));
        small_letter(ui, "M", &mut self.timeline.main_off, ACCENT).on_hover_text("Mute everything, in renders too");
        ui.add_space(4.0);
        fader(ui, &mut self.timeline.main_db, &self.meters);
        if self.timeline != before {
            self.look_before.get_or_insert(before);
        }
    }

    /// One track's strip. Returns where its dB box starts.
    fn channel_ui(&mut self, ui: &mut egui::Ui, i: usize) -> f32 {
        let before = self.timeline.clone();
        let level = self.track_levels.get(i).copied().unwrap_or(0.0);
        let name = self.timeline.track_name(Kind::Audio, i);
        let t = &mut self.timeline.audio[i];
        let short = if t.name.is_empty() { format!("A{}", i + 1) } else { name.clone() };
        channel_head(ui, &short, t.color.map_or(GREEN, super::edit::palette)).on_hover_text(name);
        ui.add_space(6.0);
        ui.small("Pan");
        thin_slider(ui, 52.0, &mut t.pan, -1.0..=1.0, 0.0, Color32::from_gray(190)).on_hover_text("Left and right (double-click: middle)");
        number(ui, 44.0, &mut t.pan, -1.0..=1.0, (100.0, 0.0), 0, &[]);
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.add_space(6.0);
            small_letter(ui, "S", &mut t.solo, Color32::from_rgb(205, 165, 40)).on_hover_text("Solo: hear only soloed tracks");
            small_letter(ui, "M", &mut t.off, ACCENT).on_hover_text("Mute");
        });
        ui.add_space(4.0);
        let on = t.fx.iter().filter(|f| !f.off).count();
        let label = if t.fx.is_empty() { "FX".to_string() } else { format!("FX {on}") };
        let fx = ui.add(egui::Button::new(egui::RichText::new(label).size(11.0)).selected(on > 0).min_size(vec2(44.0, 18.0))).on_hover_text("Effects on everything this track plays: equalizer, compressor, echo…");
        egui::Popup::menu(&fx).id(fx.id.with("track-fx")).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
            ui.set_width(330.0);
            ui.horizontal(|ui| {
                ui.strong(format!("Effects on A{}", i + 1));
                ui.menu_button("Add Effect", |ui| {
                    for s in crate::fx::SPECS.iter().filter(|s| s.group == crate::fx::Group::Audio) {
                        if ui.button(s.name).clicked() {
                            t.fx.push(crate::fx::Fx::new(s));
                        }
                    }
                });
            });
            ui.separator();
            egui::ScrollArea::vertical().max_height(420.0).show(ui, |ui| super::effects::sound_list(ui, &mut t.fx));
            if t.fx.is_empty() {
                ui.weak("None yet. They run from top to bottom, before the fader.");
            }
        });
        ui.add_space(4.0);
        let eq = super::eq::eq_button(ui, &t.eq).on_hover_text("Equalizer for everything this track plays, after its effects");
        egui::Popup::menu(&eq).id(eq.id.with("track-eq")).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
            ui.set_width(330.0);
            super::eq::eq_panel(ui, &mut t.eq);
        });
        ui.add_space(4.0);
        let top = ui.cursor().top();
        fader(ui, &mut t.volume, &[level]);
        if self.timeline != before {
            self.look_before.get_or_insert(before); // one undo step per drag
        }
        top
    }

    /// Turn clips up or down to a level, one undo step. Loudness has to be listened to first, on a thread.
    pub(super) fn normalize_audio(&mut self, refs: &[ClipRef], how: Normalize, ctx: &egui::Context) {
        let clips: Vec<(ClipRef, Clip)> = refs.iter().filter(|r| !self.timeline.audio[r.track].locked).filter_map(|&r| Some((r, self.timeline.get(r)?.clone()))).collect();
        if how.loudness {
            let jobs: Vec<(ClipRef, Clip, Vec<Seg>)> = clips.into_iter().map(|(r, c)| { let s = self.alone(&c); (r, c, s) }).collect();
            self.status = "Measuring the loudness…".into();
            let (tx, tl) = (self.tx.clone(), self.current_tl);
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let _ = tx.send(match measure(jobs) {
                    Ok(found) => super::Msg::Loudness { tl, found, how },
                    Err(e) => super::Msg::Note(format!("Couldn't measure the loudness: {e}")),
                });
                ctx.request_repaint();
            });
            return;
        }
        let mut found = Vec::new();
        for (r, c) in clips {
            let wave = self.waves.get(&self.media[c.media].path).filter(|w| !w.is_empty());
            let (Some(a), Some(b)) = c.file_marks() else { continue };
            let Some(w) = wave else { return self.status = "Still reading the sound; try again in a moment".into() };
            let at = |t: i64| ((t * super::WAVE_RATE / SEC).max(0) as usize).min(w.len());
            // Peaks are rounded down to 1/255: one more is never too little, so it can't clip.
            let Some(peak) = w[at(a)..(at(b) + 1).min(w.len())].iter().max().filter(|p| **p > 0) else { continue };
            found.push((r, c, Loud { peak: (*peak as f32 + 1.0) / 256.0, blocks: Vec::new() }));
        }
        self.normalize_to(found, how);
    }

    /// What this clip sounds like by itself, at 0 dB: with its effects, but no fades.
    pub(super) fn alone(&mut self, c: &Clip) -> Vec<Seg> {
        let mut c = Clip { start: 0, volume: 0.0, pan: 0.0, fade_in: 0, fade_out: 0, trans_in: None, trans_out: None, disabled: false, ..c.clone() };
        let top = level_of(&c);
        c.volume_keys.keys.iter_mut().for_each(|k| k.v -= top);
        let by_itself = Timeline { video: Vec::new(), audio: vec![Track { clips: vec![c], ..Track::default() }], ..Timeline::default() };
        let all = std::mem::replace(&mut self.timeline, by_itself);
        let segs = self.timeline_program().audio.swap_remove(0);
        self.timeline = all;
        segs
    }

    /// Set the levels `normalize_audio` found.
    pub(super) fn normalize_to(&mut self, mut found: Vec<(ClipRef, Clip, Loud)>, how: Normalize) {
        found.retain(|(r, c, l)| self.timeline.get(*r) == Some(c) && !self.timeline.audio[r.track].locked && l.peak > 0.0 && (!how.loudness || lufs(&l.blocks).is_some()));
        let db = |v: f32| 20.0 * v.log10();
        let (before, mut held) = (self.timeline.clone(), 0);
        // How far to go from `level`, and never so far that a peak passes -1 dB.
        let mut change = |level: f32, peak: f32| {
            let want = if how.loudness { how.lufs } else { how.peak } - level;
            let most = if how.loudness { -1.0 - peak } else { f32::MAX };
            held += (want > most + 0.05) as usize;
            want.min(most)
        };
        let together = how.relative.then(|| {
            let peak = found.iter().map(|(_, c, l)| db(l.peak) + level_of(c)).fold(f32::MIN, f32::max);
            let blocks: Vec<f32> = found.iter().flat_map(|(_, c, l)| { let g = 10f32.powf(level_of(c) / 10.0); l.blocks.iter().map(move |b| b * g) }).collect();
            if found.is_empty() { 0.0 } else { change(if how.loudness { lufs(&blocks).unwrap_or(how.lufs) } else { peak }, peak) }
        });
        for (r, c, l) in &found {
            // With keyframes, the loudest key is what's set; the shape between them stays.
            let old = level_of(c);
            let new = match together {
                Some(d) => old + d,
                None => change(if how.loudness { lufs(&l.blocks).unwrap_or(how.lufs) } else { db(l.peak) }, db(l.peak)),
            };
            let Some(c) = self.timeline.get_mut(*r) else { continue };
            c.volume_keys.keys.iter_mut().for_each(|k| k.v = (k.v - old + new).clamp(-60.0, 20.0));
            c.volume = new.clamp(-60.0, 20.0);
        }
        let to = if how.loudness { format!("{} LUFS", how.lufs) } else { format!("{} dB", how.peak) };
        self.status = match found.len() {
            0 => "Nothing to hear in these clips, or they were changed meanwhile".into(),
            n => format!("{n} clip{} normalized to {to}{}", if n == 1 { "" } else { "s" }, if held > 0 { "; less where the peaks would have gone over -1 dB" } else { "" }),
        };
        self.commit(before);
    }

    /// What each track is playing now, read from the waveforms: the clip under the playhead with its gains.
    /// shortcut: before the clip's effects and fades; tap the audio thread if meters must show those too.
    fn update_track_levels(&mut self) {
        let (at, playing) = (self.timeline_mon.playhead, self.timeline_mon.is_playing());
        let solo = self.timeline.audio.iter().any(|t| t.solo);
        let now: Vec<f32> = (self.timeline.audio.iter().enumerate())
            .map(|(i, track)| {
                let clip = self.timeline.at(Kind::Audio, i, at).and_then(|r| self.timeline.get(r)).filter(|c| playing && !c.disabled && !track.off && (!solo || track.solo));
                clip.map_or(0.0, |c| {
                    let wave = self.waves.get(&self.media[c.media].path);
                    let t = c.src_in + at - c.start;
                    let k = (c.rate.file(t) * super::WAVE_RATE / SEC).max(0) as usize;
                    let peak = wave.and_then(|w| w.get(k..(k + 4).min(w.len()))).and_then(|w| w.iter().max()).copied().unwrap_or(0);
                    peak as f32 / 255.0 * 10f32.powf((c.volume_at(t) + track.volume) / 20.0)
                })
            })
            .collect();
        self.track_levels.resize(now.len(), 0.0);
        self.track_levels.iter_mut().zip(now).for_each(|(l, n)| *l = n.max(*l * 0.85));
    }
}

/// A fader with its dB box and, beside it, meters. They share the dB scale up to 0; the fader goes on to +20.
fn fader(ui: &mut egui::Ui, volume: &mut f32, levels: &[f32]) {
    number(ui, 44.0, volume, -60.0..=20.0, (1.0, 0.0), 1, &[]).on_hover_text("Fader, in dB");
    ui.add_space(4.0);
    let (r, resp) = ui.allocate_exact_size(vec2(44.0, (ui.available_height() - 8.0).max(40.0)), Sense::click_and_drag());
    let y_of = |db: f32| r.top() + r.height() * fader_y(db);
    if resp.dragged() {
        // Drags move it from where it is, so a click never makes it jump.
        *volume = fader_move(*volume, resp.drag_delta().y / r.height());
    }
    if resp.double_clicked() {
        *volume = 0.0;
    }
    let p = ui.painter();
    let x = r.left() + 14.0;
    p.vline(x, r.y_range(), Stroke::new(3.0, FIELD));
    for db in [20.0, 10.0, 0.0, -5.0, -10.0, -20.0, -30.0, -50.0] {
        p.hline(x - 8.0..=x + 8.0, y_of(db), Stroke::new(1.0, Color32::from_gray(if db == 0.0 { 110 } else { 62 })));
    }
    let knob = Rect::from_center_size(pos2(x, y_of(*volume)), vec2(18.0, 24.0));
    round_fill(p, knob, 4.0, Color32::from_gray(if resp.hovered() { 125 } else { 98 }));
    p.hline(knob.x_range(), knob.center().y, Stroke::new(1.5, Color32::from_gray(230)));
    let w = 9.0;
    for (k, l) in levels.iter().rev().enumerate() {
        let right = r.right() - k as f32 * (w + 1.0);
        meter_column(p, Rect::from_min_max(pos2(right - w, y_of(0.0)), pos2(right, r.bottom())), *l);
    }
    resp.on_hover_and_drag_cursor(egui::CursorIcon::ResizeVertical).on_hover_text("Drag to change the volume, double-click for 0 dB");
}

/// What Normalize Audio Levels does.
#[derive(Clone, Copy, PartialEq, Debug, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Normalize {
    /// By loudness (LUFS) instead of the loudest moment.
    pub loudness: bool,
    pub peak: f32,
    pub lufs: f32,
    /// All clips change by the same amount, so the balance between them stays.
    pub relative: bool,
}

impl Default for Normalize {
    fn default() -> Self {
        Self { loudness: false, peak: -1.0, lufs: -14.0, relative: false }
    }
}

impl Normalize {
    pub(super) fn ui(&mut self, ui: &mut egui::Ui, clips: usize) {
        use super::settings::row;
        row(ui, "Go by", "Loudness is how loud it seems over the whole clip (ITU-R BS.1770); the peak is only its loudest moment", |ui| {
            ui.radio_value(&mut self.loudness, false, "Peak");
            ui.radio_value(&mut self.loudness, true, "Loudness");
        });
        if self.loudness {
            row(ui, "Target", "-14 suits most video sites, -23 is the European broadcast level, -16 is common for podcasts", |ui| ui.add(egui::DragValue::new(&mut self.lufs).range(-40.0..=-5.0).speed(0.1).fixed_decimals(1).suffix(" LUFS")));
        } else {
            row(ui, "Target", "The loudest moment lands here", |ui| ui.add(egui::DragValue::new(&mut self.peak).range(-40.0..=0.0).speed(0.1).fixed_decimals(1).suffix(" dB")));
        }
        if clips > 1 {
            row(ui, "Set level", "Independent brings each clip to the target; Relative treats them as one, so quiet clips stay quieter", |ui| {
                ui.radio_value(&mut self.relative, false, "Independent");
                ui.radio_value(&mut self.relative, true, "Relative");
            });
        }
    }
}

/// A clip's level, or that of its loudest key.
pub(super) fn level_of(c: &Clip) -> f32 {
    c.volume_keys.keys.iter().map(|k| k.v).reduce(f32::max).unwrap_or(c.volume)
}

type Measured = Vec<(ClipRef, Clip, Loud)>;

fn measure(jobs: Vec<(ClipRef, Clip, Vec<Seg>)>) -> Result<Measured, String> {
    crate::mf::init_thread().map_err(|e| e.message())?;
    let one = |(r, c, segs): (ClipRef, Clip, Vec<Seg>)| {
        crate::clean::finish(&crate::clean::wants(std::slice::from_ref(&segs), 0), &Default::default())?;
        let (mut source, mut decoders, mut meter) = ([crate::audio::Source::new(segs, 0)], Vec::new(), Meter::default());
        let mut left = c.len() * crate::mf::RATE / SEC;
        while left > 0 {
            let n = left.min(48_000);
            meter.push(&crate::audio::mix(&mut source, &mut decoders, n as usize));
            left -= n;
        }
        Ok((r, c, meter.finish()))
    };
    jobs.into_iter().map(one).collect()
}

/// How far down a fader `db` (-60..20) sits, 0..1.
pub(super) fn fader_y(db: f32) -> f32 {
    let top = 0.22; // where 0 dB sits
    if db > 0.0 { top * (1.0 - db / 20.0) } else { top + (1.0 - top) * meter_y(db) }
}

/// `db` after moving its fader down by `by` of its height.
pub(super) fn fader_move(db: f32, by: f32) -> f32 {
    let want = fader_y(db) + by;
    let (mut lo, mut hi) = (-60.0, 20.0);
    for _ in 0..24 {
        let mid = (lo + hi) / 2.0;
        if fader_y(mid) > want { lo = mid } else { hi = mid }
    }
    (lo + hi) / 2.0
}

fn channel_head(ui: &mut egui::Ui, name: &str, color: Color32) -> egui::Response {
    let (r, resp) = ui.allocate_exact_size(vec2(56.0, 22.0), Sense::hover());
    ui.painter().rect_filled(r, 0.0, STRIP);
    ui.painter().hline(r.x_range(), r.top(), Stroke::new(2.0, color));
    let mut job = egui::text::LayoutJob::simple_singleline(name.into(), FontId::proportional(11.5), Color32::from_gray(225));
    job.wrap = egui::text::TextWrapping::truncate_at_width(r.width() - 4.0);
    let text = ui.painter().layout_job(job);
    ui.painter().galley(r.center() - text.size() / 2.0, text, Color32::WHITE);
    resp
}

/// A small lettered switch (S, M), filled with `color` while on.
pub(super) fn small_letter(ui: &mut egui::Ui, letter: &str, on: &mut bool, color: Color32) -> egui::Response {
    let (r, resp) = ui.allocate_exact_size(vec2(18.0, 17.0), Sense::click());
    if resp.clicked() {
        *on = !*on;
    }
    round_fill(ui.painter(), r, 3.0, if *on { color } else { Color32::from_gray(if resp.hovered() { 78 } else { 58 }) });
    ui.painter().text(r.center(), Align2::CENTER_CENTER, letter, FontId::proportional(11.0), if *on { Color32::WHITE } else { Color32::from_gray(165) });
    resp
}
