//! The clip equalizer in the inspector's Audio tab: a curve with a numbered handle per band, and the picked band's settings.

use eframe::egui::{self, Align2, Color32, FontId, Rect, Sense, Stroke, StrokeKind, pos2, vec2};

use super::widgets::{dial, round_fill, section_head};
use super::{ACCENT, App};
use crate::afx::{Eq, Shape};
use crate::timeline::ClipRef;

const LOW: f32 = 20.0;
const HIGH: f32 = 20_000.0;
/// The most a band adds or takes away, and what the graph shows, in dB.
const MOST: f32 = 20.0;
const SHOWN: f32 = 24.0;

impl App {
    /// The equalizer of audio clip `r`.
    pub(super) fn eq_ui(&mut self, ui: &mut egui::Ui, r: ClipRef) {
        let Some(old) = self.timeline.get(r).map(|c| c.eq) else { return };
        let mut new = old;
        eq_panel(ui, &mut new);
        if new != old {
            self.look_before.get_or_insert_with(|| self.timeline.clone()); // one undo step per drag
            if let Some(c) = self.timeline.get_mut(r) {
                c.eq = new;
            }
        }
    }
}

/// An equalizer's settings, for a clip or a track. None is flat.
pub(super) fn eq_panel(ui: &mut egui::Ui, set: &mut Option<Eq>) {
    let mut eq = set.unwrap_or_default();
    if section_head(ui, "Equalizer", "Flat again") {
        eq = Eq::default();
    }
    ui.checkbox(&mut eq.on, "Use the equalizer").on_hover_text("Switch it off to compare");
    let id = ui.make_persistent_id("eq-band");
    let mut band = ui.data(|d| d.get_temp(id)).unwrap_or(1usize);
    graph(ui, &mut eq, &mut band);

    // The bands: click one to set it, double-click to switch it on or off.
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        let w = (ui.available_width() - 5.0 * 4.0) / 6.0;
        for (i, b) in eq.bands.iter_mut().enumerate() {
            let (rect, resp) = ui.allocate_exact_size(vec2(w, 22.0), Sense::click());
            round_fill(ui.painter(), rect, 3.0, Color32::from_gray(if band == i { 78 } else if resp.hovered() { 56 } else { 40 }));
            ui.painter().text(rect.center() - vec2(5.0, 0.0), Align2::CENTER_CENTER, i + 1, FontId::proportional(12.0), Color32::from_gray(if b.on { 235 } else { 120 }));
            ui.painter().circle_filled(rect.center() + vec2(8.0, 0.0), 2.5, if b.on { ACCENT } else { Color32::from_gray(75) });
            if resp.double_clicked() {
                b.on = !b.on;
            }
            if resp.on_hover_text(format!("Band {}: {}\nDouble-click switches it on or off", i + 1, name(b.shape))).clicked() {
                band = i;
            }
        }
    });
    let start = Eq::default().bands[band];
    let b = &mut eq.bands[band];
    ui.horizontal(|ui| {
        ui.checkbox(&mut b.on, format!("Band {}", band + 1));
        egui::ComboBox::from_id_salt("eq-shape").selected_text(name(b.shape)).show_ui(ui, |ui| {
            // As usual, only the outer bands can cut everything past them.
            for (s, label) in Shape::ALL.into_iter().filter(|s| [0, 5].contains(&band) || !matches!(s.0, Shape::HighPass | Shape::LowPass)) {
                ui.selectable_value(&mut b.shape, s, label);
            }
        });
    });
    if dial(ui, "Frequency (Hz)", &mut b.freq, LOW..=HIGH, true, start.freq).changed() {
        b.freq = b.freq.round();
    }
    ui.add_enabled_ui(b.shape.has_gain(), |ui| {
        if dial(ui, "Gain (dB)", &mut b.gain, -MOST..=MOST, false, 0.0).changed() {
            b.gain = (b.gain * 10.0).round() / 10.0;
        }
    });
    ui.add_enabled_ui(b.shape.has_q(), |ui| {
        if dial(ui, "Q factor", &mut b.q, 0.3..=10.0, true, 1.0).on_hover_text("Higher is narrower").changed() {
            b.q = (b.q * 100.0).round() / 100.0;
        }
    });
    ui.data_mut(|d| d.insert_temp(id, band));

    *set = (eq != Eq::default()).then_some(eq);
}

/// A small picture of the curve, as a button.
pub(super) fn eq_button(ui: &mut egui::Ui, set: &Option<Eq>) -> egui::Response {
    let (r, resp) = ui.allocate_exact_size(vec2(44.0, 24.0), Sense::click());
    let on = set.is_some_and(|e| e.on);
    round_fill(ui.painter(), r, 3.0, Color32::from_gray(if resp.hovered() { 58 } else { 32 }));
    let y = |db: f32| r.center().y - db.clamp(-SHOWN, SHOWN) / SHOWN * (r.height() / 2.0 - 3.0);
    let n = 20;
    let hz = (0..=n).map(|i| LOW * (i as f32 / n as f32 * (HIGH / LOW).ln()).exp());
    let line = set.unwrap_or_default().curve(hz).iter().enumerate().map(|(i, db)| pos2(r.left() + 3.0 + i as f32 / n as f32 * (r.width() - 6.0), y(*db))).collect();
    ui.painter().add(egui::Shape::line(line, Stroke::new(1.5, if on { ACCENT } else { Color32::from_gray(110) })));
    resp
}

fn name(s: Shape) -> &'static str {
    Shape::ALL.iter().find(|a| a.0 == s).map_or("", |a| a.1)
}

/// The curve over frequency. Drag a band's handle for its frequency and gain (Shift: fine), double-click it for 0 dB.
fn graph(ui: &mut egui::Ui, eq: &mut Eq, band: &mut usize) {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 132.0), Sense::click_and_drag());
    let inner = rect.shrink2(vec2(8.0, 6.0));
    let span = (HIGH / LOW).ln();
    let to_x = |hz: f32| inner.left() + (hz / LOW).ln() / span * inner.width();
    let to_y = |db: f32| inner.center().y - db.clamp(-SHOWN, SHOWN) / SHOWN * inner.height() / 2.0;
    let handle = |eq: &Eq, i: usize| {
        let b = eq.bands[i];
        pos2(to_x(b.freq), to_y(if b.shape.has_gain() { b.gain } else { 0.0 }))
    };

    let grab = resp.id.with("grab");
    if ui.input(|i| i.pointer.primary_pressed()) && resp.hovered() && let Some(p) = ui.input(|i| i.pointer.press_origin()) {
        let near = (0..6).filter(|&i| eq.bands[i].on).map(|i| (handle(eq, i).distance(p), i)).filter(|d| d.0 < 14.0).min_by(|a, b| a.0.total_cmp(&b.0));
        if let Some((_, i)) = near {
            *band = i;
        }
        // Where the handle really is under a drag, before rounding.
        ui.data_mut(|d| d.insert_temp(grab, near.map(|(_, i)| handle(eq, i))));
    }
    let held = ui.data(|d| d.get_temp::<Option<egui::Pos2>>(grab)).flatten();
    if let Some(at) = held {
        let b = &mut eq.bands[*band];
        if resp.double_clicked() {
            b.gain = 0.0;
        } else if resp.dragged() && resp.drag_delta() != egui::Vec2::ZERO {
            let at = at + resp.drag_delta() * if ui.input(|i| i.modifiers.shift) { 0.1 } else { 1.0 };
            ui.data_mut(|d| d.insert_temp(grab, Some(at)));
            b.freq = (LOW * ((at.x - inner.left()) / inner.width() * span).exp()).round().clamp(LOW, HIGH);
            if b.shape.has_gain() {
                b.gain = (((inner.center().y - at.y) / (inner.height() / 2.0) * SHOWN) * 10.0).round().clamp(-MOST * 10.0, MOST * 10.0) / 10.0;
            }
        }
    }

    let near = |p: egui::Pos2| (0..6).any(|i| eq.bands[i].on && handle(eq, i).distance(p) < 14.0);
    if resp.dragged() && held.is_some() || resp.hover_pos().is_some_and(near) {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Move);
    }
    let p = ui.painter_at(rect);
    p.rect(rect, 0.0, Color32::from_rgb(28, 28, 32), Stroke::new(1.0, Color32::from_gray(18)), StrokeKind::Inside);
    let faint = FontId::proportional(9.0);
    for hz in [50.0, 100.0, 200.0, 500.0, 1000.0, 2000.0, 5000.0, 10_000.0] {
        p.vline(to_x(hz), inner.y_range(), Stroke::new(1.0, Color32::from_gray(43)));
        let label = if hz < 1000.0 { hz.to_string() } else { format!("{}k", hz / 1000.0) };
        p.text(pos2(to_x(hz), rect.bottom() - 2.0), Align2::CENTER_BOTTOM, label, faint.clone(), Color32::from_gray(115));
    }
    for db in [-20.0, -10.0, 0.0, 10.0, 20.0] {
        p.hline(inner.x_range(), to_y(db), Stroke::new(1.0, Color32::from_gray(if db == 0.0 { 70 } else { 43 })));
        p.text(pos2(rect.left() + 3.0, to_y(db)), Align2::LEFT_CENTER, format!("{db:+}").replace("+0", "0"), faint.clone(), Color32::from_gray(115));
    }
    let n = (inner.width() / 2.0) as usize;
    let x = |i: usize| inner.left() + i as f32 / n as f32 * inner.width();
    let curve = eq.curve((0..=n).map(|i| LOW * (i as f32 / n as f32 * span).exp()));
    let color = if eq.on { ACCENT } else { Color32::from_gray(110) };
    for (i, db) in curve.iter().enumerate() {
        p.rect_filled(Rect::from_two_pos(pos2(x(i) - 1.0, to_y(0.0)), pos2(x(i) + 1.0, to_y(*db))), 0.0, color.gamma_multiply(0.16));
    }
    p.add(egui::Shape::line(curve.iter().enumerate().map(|(i, db)| pos2(x(i), to_y(*db))).collect(), Stroke::new(1.5, color)));
    // The picked one last, on top.
    for i in (0..6).filter(|i| i != band).chain([*band]).filter(|&i| eq.bands[i].on) {
        let at = handle(eq, i);
        let picked = i == *band;
        p.circle(at, 7.5, Color32::from_gray(if picked { 235 } else { 60 }), Stroke::new(1.0, if picked { color } else { Color32::from_gray(150) }));
        p.text(at, Align2::CENTER_CENTER, i + 1, FontId::proportional(10.5), Color32::from_gray(if picked { 20 } else { 215 }));
    }
    resp.on_hover_text("Drag a numbered handle: sideways for the frequency, up and down for the gain (Shift: fine)\nDouble-click a handle for 0 dB");
}
