//! Color page: viewer, clip strip, colour wheels, primaries, curves and scopes for the clip under the playhead.

use eframe::egui::{self, Align, Color32, ColorImage, Layout, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, TextureOptions, pos2, vec2};

use super::effects::DragFx;
use super::grading::Pick;
use super::widgets::{BAR, GRID, LINE, PANEL, bare, dial, dropped, empty_state, grid_drag, middle_drag, mode_button, node_grid, number, pane, round_fill, round_stroke, split_line, strip, thin_slider, title, tool_button, wire};
use super::{ACCENT, App};
use crate::comp::Blend;
use crate::cst::{Cst, Gamut, PRESETS, Tf, preset_name};
use crate::grade::{LOG_RANGE, Grade, HUE_CURVES, Join, Mixer, Qualifier, Window, add_hue_points, balance, curve, hue_curve, hue_range, puck};
use crate::hdr::{Hdr, Space, ZONES};
use crate::monitor::paint_fit;
use crate::timeline::{ClipRef, Kind};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Scope {
    Waveform,
    Parade,
    Vectorscope,
    Histogram,
}

/// Wheel name, which field, how far the edge of the wheel shifts colour, and the master slider's range.
const WHEELS: [(&str, usize, f32, f32); 4] = [("Lift", 0, 0.25, 0.5), ("Gamma", 1, 0.5, 1.0), ("Gain", 2, 0.5, 1.0), ("Offset", 3, 0.25, 0.5)];

fn wheel_mut(g: &mut Grade, k: usize) -> &mut [f32; 4] {
    [&mut g.lift, &mut g.gamma, &mut g.gain, &mut g.offset, &mut g.log_shadow, &mut g.log_mid, &mut g.log_high].into_iter().nth(k).unwrap()
}

/// The other set, each for one part of the brightness. Offset is the same one.
const LOG_WHEELS: [(&str, usize, f32, f32); 4] = [("Shadow", 4, 0.25, 0.5), ("Midtone", 5, 0.25, 0.5), ("Highlight", 6, 0.25, 0.5), WHEELS[3]];

/// Draw a scope of an RGBA frame as an image (256 levels tall).
pub fn scope_image(rgba: &[u8], w: usize, h: usize, kind: Scope) -> ColorImage {
    let n = w * h;
    // About 200k samples is plenty for a scope and keeps it fast at 4K.
    let step = (n / 200_000).max(1);
    let px = || (0..n).step_by(step).map(|i| (i % w, [rgba[i * 4], rgba[i * 4 + 1], rgba[i * 4 + 2]]));
    let luma = |c: [u8; 3]| (0.2126 * c[0] as f32 + 0.7152 * c[1] as f32 + 0.0722 * c[2] as f32) as usize;
    let (sw, sh) = match kind {
        Scope::Waveform => (w.min(512), 256),
        Scope::Parade => (w.min(256) * 3, 256),
        Scope::Vectorscope => (256, 256),
        Scope::Histogram => (256, 160),
    };
    let mut hits = vec![[0u32; 3]; sw * sh];
    match kind {
        Scope::Waveform => px().for_each(|(x, c)| {
            let i = (255 - luma(c)) * sw + x * sw / w;
            hits[i].iter_mut().for_each(|v| *v += 1);
        }),
        Scope::Parade => {
            let col = sw / 3;
            px().for_each(|(x, c)| {
                for k in 0..3 {
                    hits[(255 - c[k] as usize) * sw + k * col + x * col / w][k] += 1;
                }
            })
        }
        Scope::Vectorscope => px().for_each(|(_, c)| {
            let [r, g, b] = c.map(|v| v as f32 / 255.0);
            let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
            let (cb, cr) = ((b - y) / 1.8556, (r - y) / 1.5748);
            let (x, yy) = ((128.0 + cb * 255.0) as usize, (128.0 - cr * 255.0) as usize);
            hits[yy.min(255) * sw + x.min(255)][0] += 1;
        }),
        Scope::Histogram => {
            let mut bins = [[0u32; 256]; 3];
            px().for_each(|(_, c)| (0..3).for_each(|k| bins[k][c[k] as usize] += 1));
            let top = bins.iter().flatten().copied().max().unwrap_or(1).max(1) as f32;
            for (k, b) in bins.iter().enumerate() {
                for (x, &v) in b.iter().enumerate() {
                    let tall = ((v as f32 / top).sqrt() * sh as f32) as usize;
                    (sh - tall.min(sh)..sh).for_each(|y| hits[y * sw + x][k] = 1);
                }
            }
        }
    }
    // Brightness grows with the log of how many samples landed on a spot, as on a real scope.
    let peak = hits.iter().flatten().copied().max().unwrap_or(1).max(1) as f32;
    let level = |v: u32| if v == 0 { 0 } else { (60.0 + 195.0 * ((v as f32).ln_1p() / peak.ln_1p())) as u8 };
    let mut img = ColorImage::new([sw, sh], vec![Color32::BLACK; sw * sh]);
    for (i, hit) in hits.iter().enumerate() {
        img.pixels[i] = match kind {
            Scope::Waveform | Scope::Vectorscope => {
                let v = level(hit[0]);
                Color32::from_rgb(v / 3, v, v / 2)
            }
            _ => Color32::from_rgb(level(hit[0]), level(hit[1]), level(hit[2])),
        };
    }
    img
}

/// Settings of a colour space transform: what the picture is now (input) and what it should become (output).
pub(super) fn cst_ui(ui: &mut egui::Ui, c: &mut Cst) {
    let side = |ui: &mut egui::Ui, title: &str, gamut: &mut Gamut, curve: &mut Tf| {
        ui.strong(title);
        egui::Grid::new(("cst", title)).num_columns(2).spacing([8.0, 4.0]).show(ui, |ui| {
            ui.label("Preset");
            let now = preset_name(*gamut, *curve);
            egui::ComboBox::from_id_salt(("cst-preset", title)).selected_text(now).width(230.0).show_ui(ui, |ui| {
                for (name, g, t) in PRESETS {
                    if ui.selectable_label(now == *name, *name).clicked() {
                        (*gamut, *curve) = (*g, *t);
                    }
                }
            });
            ui.end_row();
            ui.label("Gamut");
            egui::ComboBox::from_id_salt(("cst-gamut", title)).selected_text(gamut.name()).width(230.0).show_ui(ui, |ui| {
                for g in Gamut::ALL {
                    ui.selectable_value(gamut, g, g.name());
                }
            });
            ui.end_row();
            ui.label("Gamma");
            egui::ComboBox::from_id_salt(("cst-curve", title)).selected_text(curve.name()).width(230.0).show_ui(ui, |ui| {
                for t in Tf::ALL {
                    ui.selectable_value(curve, t, t.name());
                }
            });
            ui.end_row();
        });
    };
    side(ui, "Input", &mut c.in_gamut, &mut c.in_curve);
    ui.add_space(4.0);
    side(ui, "Output", &mut c.out_gamut, &mut c.out_curve);
    ui.horizontal(|ui| {
        ui.add_enabled(c.out_curve.is_display(), egui::Checkbox::new(&mut c.tone_map, "Tone mapping"))
            .on_hover_text("Roll bright highlights off smoothly into the display range instead of clipping them")
            .on_disabled_hover_text("Only for display outputs (gamma and sRGB)");
        if ui.button("⇄ Swap").on_hover_text("Swap input and output, to convert back").clicked() {
            (c.in_gamut, c.out_gamut, c.in_curve, c.out_curve) = (c.out_gamut, c.in_gamut, c.out_curve, c.in_curve);
        }
    });
    ui.weak("Work in RustCut Wide Gamut / RustCut Log: one transform in from the camera, grade, one out to Rec.709.");
}

/// A part of the circle round an HDR wheel, by what it sets: where it is (0: top, a half: bottom) and how far round it goes.
const ARCS: [(f32, f32); 3] = [(-std::f32::consts::FRAC_PI_2, 1.7), (std::f32::consts::FRAC_PI_2, -1.7), (std::f32::consts::PI, -1.2)];

fn arc_at(c: Pos2, r: f32, k: usize, f: f32) -> Pos2 {
    let a = ARCS[k].0 + (f - 0.5) * ARCS[k].1;
    c + vec2(a.sin(), -a.cos()) * r
}

/// A colour wheel in three arcs, each dragged along itself: `side` left and right, the exposure (`v[3]`) below.
/// `side`: value, range, default and the colours from its low to its high end.
fn hdr_wheel(ui: &mut egui::Ui, id: &str, v: &mut [f32; 4], lim: f32, side: [(&mut f32, [f32; 2], f32, [Color32; 2]); 2], size: f32, tip: &str) {
    let (rect, resp) = ui.allocate_exact_size(vec2(size, size), Sense::click_and_drag());
    let (c, r, inner) = (rect.center(), size / 2.0 - 2.0, size - 16.0);
    // What was pressed stays what's dragged, wherever the pointer goes.
    let key = ui.scope_id().with(("hdr-wheel", id));
    if let Some(p) = resp.interact_pointer_pos().filter(|_| resp.is_pointer_button_down_on() && ui.input(|i| i.pointer.any_pressed())) {
        let d = p - c;
        let arc: Option<usize> = (d.length() > inner / 2.0 - 1.0).then_some(if d.y > d.x.abs() { 2 } else if d.x < 0.0 { 0 } else { 1 });
        ui.data_mut(|m| m.insert_temp(key, arc));
    }
    let held: Option<usize> = ui.data(|m| m.get_temp(key)).unwrap_or_default();
    wheel_at(ui, &resp, Rect::from_center_size(c, egui::Vec2::splat(inner)), v, 1.0, None, held.is_none());
    let [left, right] = side;
    let whole = (&mut v[3], [-lim, lim], 0.0, [Color32::from_gray(70), Color32::from_gray(225)]);
    for (k, (v, [lo, hi], rest, [from, to])) in [left, right, whole].into_iter().enumerate() {
        if held == Some(k) && resp.dragged() {
            let fine = if ui.input(|i| i.modifiers.shift) { 0.1 } else { 1.0 };
            let d = if k == 2 { resp.drag_delta().x } else { -resp.drag_delta().y };
            *v = (*v + d / (r * ARCS[k].1.abs()) * (hi - lo) * fine).clamp(lo, hi);
        }
        if held == Some(k) && resp.double_clicked() {
            *v = rest;
        }
        for i in 0..24 {
            let (a, b) = (i as f32 / 24.0, (i + 1) as f32 / 24.0);
            ui.painter().line_segment([arc_at(c, r, k, a), arc_at(c, r, k, b)], Stroke::new(1.5, from.lerp_to_gamma(to, a)));
        }
        ui.painter().circle_filled(arc_at(c, r, k, (*v - lo) / (hi - lo)), 2.8, Color32::WHITE);
    }
    resp.on_hover_text(format!("{id}: drag in the wheel to shift the colour balance, the arc below it for the exposure, {tip} · Shift drags an arc finely · double-click resets"));
}

/// The HDR wheels: three of the zones and the whole picture, and under them what else works in linear light.
fn hdr_ui(ui: &mut egui::Ui, g: &mut Grade, first: &mut usize, auto: Space) {
    let (grey, rgb) = (Color32::from_gray, Color32::from_rgb);
    title(ui, "HDR Wheels", |ui| {
        if tool_button(ui, "🔄", false, "Reset the HDR wheels").clicked() {
            g.hdr = Hdr { space: g.hdr.space, ..Hdr::default() };
        }
        let h = &mut g.hdr;
        let found = format!("Auto: {}", preset_name(auto.0, auto.1));
        let now = h.space.map_or(found.as_str(), |s| preset_name(s.0, s.1)).to_owned();
        super::widgets::drop_menu(ui, &now, |ui| {
            egui::ScrollArea::vertical().max_height(420.0).show(ui, |ui| {
                let all = std::iter::once((found.as_str(), None)).chain(PRESETS.iter().map(|p| (p.0, Some((p.1, p.2)))));
                for (name, space) in all {
                    if ui.selectable_label(h.space == space, name).clicked() {
                        h.space = space;
                        ui.close();
                    }
                }
            });
        })
        .on_hover_text("What the picture is in at this node. For log footage that isn't converted by a Color Space Transform node, pick the camera's log here; Auto goes by those nodes, else Rec.709");
    });
    let h = &mut g.hdr;
    // Which three zones show.
    *first = (*first).min(ZONES.len() - 3);
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::hover());
    for i in 0..ZONES.len() + 2 {
        let at = Rect::from_center_size(row.center() + vec2((i as f32 - 3.5) * 16.0, 0.0), vec2(16.0, 20.0));
        let resp = ui.interact(at, ui.scope_id().with(("hdr-bank", i)), Sense::click());
        let (c, color) = (at.center(), if resp.hovered() { grey(230) } else { grey(130) });
        if i == 0 || i == ZONES.len() + 1 {
            let d = if i == 0 { 2.0 } else { -2.0 };
            ui.painter().line(vec![c + vec2(d, -4.0), c - vec2(d, 0.0), c + vec2(d, 4.0)], Stroke::new(1.3, color));
            if resp.on_hover_text(if i == 0 { "Darker zones" } else { "Brighter zones" }).clicked() {
                *first = if i == 0 { first.saturating_sub(1) } else { (*first + 1).min(ZONES.len() - 3) };
            }
            continue;
        }
        let (z, d) = (i - 1, Hdr::default().zones[i - 1]);
        if (*first..*first + 3).contains(&z) {
            for k in 0..12 {
                let at = |k: usize| { let a = k as f32 / 12.0 * std::f32::consts::TAU; c + vec2(a.cos(), a.sin()) * 4.0 };
                ui.painter().line_segment([at(k), at(k + 1)], Stroke::new(1.5, egui::ecolor::Hsva::new(k as f32 / 12.0, 0.8, 0.9, 1.0)));
            }
        } else {
            ui.painter().circle_stroke(c, 4.0, Stroke::new(1.2, color));
        }
        if (h.zones[z].v, h.zones[z].sat) != (d.v, d.sat) {
            ui.painter().circle_filled(c, 1.6, ACCENT); // in use
        }
        if resp.on_hover_text(ZONES[z]).clicked() {
            *first = z.saturating_sub(1).min(ZONES.len() - 3);
        }
    }

    let (col, tall) = (ui.available_width() / 4.0, ui.available_height() - 34.0 - 22.0 - 24.0 - 34.0);
    let size = (col - 12.0).min(tall - 4.0).clamp(60.0, 170.0);
    let spare = (tall - size).max(0.0);
    let item = std::mem::replace(&mut ui.spacing_mut().item_spacing, egui::Vec2::ZERO);
    ui.horizontal_top(|ui| {
        for i in (*first..*first + 3).chain([ZONES.len()]) {
            let (name, lim) = (ZONES.get(i).copied().unwrap_or("Global"), if i < ZONES.len() { 4.0 } else { 6.0 });
            ui.vertical(|ui| {
                ui.set_width(col);
                let (head, _) = ui.allocate_exact_size(vec2(col, 34.0), Sense::hover());
                let y = head.top() + 10.0;
                ui.painter().text(pos2(head.center().x, y), egui::Align2::CENTER_CENTER, name, egui::FontId::proportional(12.5), grey(225));
                let at = Rect::from_center_size(pos2(head.right() - 15.0, y), vec2(22.0, 22.0));
                if tool_button(&mut ui.new_child(egui::UiBuilder::new().max_rect(at)), "🔄", false, "Reset this wheel").clicked() {
                    let d = Hdr::default();
                    match h.zones.get_mut(i) {
                        Some(z) => *z = d.zones[i],
                        None => (h.all, h.sat, h.temp, h.tint) = (d.all, d.sat, d.temp, d.tint),
                    }
                }
                if let Some(z) = h.zones.get_mut(i) {
                    // Which side of its end the zone lies on, and where that is.
                    let c = pos2(head.left() + 20.0, y - 2.0);
                    let bright = i >= 3;
                    ui.painter().circle(c, 5.0, if bright { grey(150) } else { grey(20) }, Stroke::new(1.2, grey(150)));
                    let at = Rect::from_min_size(pos2(head.left() + 2.0, head.top() + 15.0), vec2(36.0, 18.0));
                    number(&mut ui.new_child(egui::UiBuilder::new().max_rect(at)), 36.0, &mut z.at, -8.0..=8.0, (1.0, 0.0), 2, &[])
                        .on_hover_text(format!("{name} works {} this many stops from mid grey", if bright { "above" } else { "below" }));
                }
                ui.add_space(spare * 0.4);
                ui.vertical_centered(|ui| match h.zones.get_mut(i) {
                    Some(z) => {
                        let d = Hdr::default().zones[i];
                        let side = [(&mut z.at, [-8.0, 8.0], d.at, [grey(60), grey(225)]), (&mut z.soft, [0.0, 1.0], d.soft, [grey(60), ACCENT])];
                        hdr_wheel(ui, name, &mut z.v, lim, side, size, "the left one for where the zone ends, the right one for how gently");
                    }
                    None => {
                        let side = [(&mut h.temp, [-1.0, 1.0], 0.0, [rgb(55, 95, 220), rgb(230, 150, 50)]), (&mut h.tint, [-1.0, 1.0], 0.0, [rgb(45, 170, 90), rgb(210, 60, 190)])];
                        hdr_wheel(ui, name, &mut h.all, lim, side, size, "the left one for the temperature, the right one for the tint");
                    }
                });
                ui.add_space(spare * 0.4);
                let (v, sat, soft) = match h.zones.get_mut(i) {
                    Some(z) => (&mut z.v, &mut z.sat, Some(&mut z.soft)),
                    None => (&mut h.all, &mut h.sat, None),
                };
                let names = col > 125.0; // else only the numbers fit
                let word = |ui: &mut egui::Ui, t: &str, w: f32| {
                    if names {
                        let (r, _) = ui.allocate_exact_size(vec2(w, 18.0), Sense::hover());
                        ui.painter().text(r.left_center(), egui::Align2::LEFT_CENTER, t, egui::FontId::proportional(11.0), grey(150));
                    }
                };
                ui.horizontal(|ui| {
                    ui.add_space(8.0);
                    let w = (col - 20.0) / 2.0 - if names { 23.0 } else { 0.0 };
                    word(ui, "Exp", 23.0);
                    number(ui, w, &mut v[3], -lim..=lim, (1.0, 0.0), 2, &[grey(225)]).on_hover_text("Exposure in stops: +1 is twice the light");
                    ui.add_space(4.0);
                    word(ui, "Sat", 23.0);
                    number(ui, w, sat, 0.0..=2.0, (1.0, 0.0), 2, &[grey(225)]).on_hover_text("Saturation");
                });
                ui.add_space(5.0);
                ui.horizontal(|ui| {
                    let (n, w) = (if soft.is_some() { 3.0 } else { 2.0 }, ((col - 24.0) / 3.0 - if names { 11.0 } else { 0.0 }).min(40.0));
                    ui.add_space(((col - n * (w + if names { 11.0 } else { 0.0 }) - 4.0 * (n - 1.0)) / 2.0).max(4.0));
                    let mut at = puck([v[0], v[1], v[2]]);
                    for (k, t) in ["X", "Y"].into_iter().enumerate() {
                        word(ui, t, 11.0);
                        if number(ui, w, &mut at[k], -1.0..=1.0, (1.0, 0.0), 2, &[]).on_hover_text(["Colour balance, green to blue", "Colour balance, green to red"][k]).changed() {
                            v[..3].copy_from_slice(&balance(at[0], at[1]));
                        }
                        ui.add_space(4.0);
                    }
                    if let Some(soft) = soft {
                        if names {
                            let (r, _) = ui.allocate_exact_size(vec2(11.0, 18.0), Sense::hover());
                            let b = r.center() + vec2(-5.0, 4.0);
                            ui.painter().line(vec![b - vec2(0.0, 8.0), b - vec2(-2.0, 8.0), b + vec2(8.0, 0.0)], Stroke::new(1.2, grey(150)));
                        }
                        number(ui, w, soft, 0.0..=1.0, (1.0, 0.0), 2, &[]).on_hover_text("Falloff: how gently the zone ends. 0.10 is a stop");
                    }
                });
            });
        }
    });
    ui.spacing_mut().item_spacing = item;
    ui.add_space((ui.available_height() - 32.0).max(0.0));
    ui.painter().hline(ui.clip_rect().x_range(), ui.cursor().top(), Stroke::new(1.0, LINE));
    let (blue, orange) = (rgb(55, 95, 220), rgb(210, 140, 50));
    let hues = vec![rgb(215, 45, 45), rgb(200, 170, 40), rgb(45, 170, 60), rgb(40, 170, 180), blue, rgb(190, 60, 190)];
    value_row(ui, vec![
        ("Temp", &mut h.temp, -1.0..=1.0, (1.0, 0.0), 2, 0.0, vec![blue, orange]),
        ("Tint", &mut h.tint, -1.0..=1.0, (1.0, 0.0), 2, 0.0, vec![rgb(45, 170, 60), rgb(200, 60, 190)]),
        ("Hue", &mut h.hue, -180.0..=180.0, (1.0, 0.0), 1, 0.0, hues),
        ("Contrast", &mut h.contrast, 0.0..=2.0, (1.0, 0.0), 3, 1.0, vec![grey(10), grey(230)]),
        ("Pivot", &mut h.pivot, -6.0..=6.0, (1.0, 0.0), 2, 0.0, vec![grey(90)]),
        ("Mid/Det", &mut g.detail, -1.0..=1.0, (1.0, 0.0), 2, 0.0, vec![grey(90), grey(200)]),
        ("Blk/Offset", &mut h.black, -0.1..=0.1, (1.0, 0.0), 3, 0.0, vec![grey(8), grey(60)]),
    ]);
}

/// A thumbwheel: a ridged bar you roll sideways to change `v` (within ±`lim`). Shift moves it finely,
/// double-click resets it.
fn jog_wheel(ui: &mut egui::Ui, id: &str, v: &mut f32, lim: f32, width: f32) {
    let (rect, resp) = ui.allocate_exact_size(vec2(width, 12.0), Sense::click_and_drag());
    let p = ui.painter_at(rect);
    super::widgets::round_fill(&p, rect, 5.0, Color32::from_gray(12));
    // Ridges scroll with the value; they fade toward the ends like a cylinder turning away.
    let gap = 3.0;
    let shift = (*v / lim * width).rem_euclid(gap);
    let mut x = rect.left() + shift;
    while x < rect.right() {
        let t = ((x - rect.center().x) / (width / 2.0)).abs();
        let g = (110.0 * (1.0 - t * t)).max(0.0) as u8 + 30;
        p.line_segment([pos2(x, rect.top() + 3.0), pos2(x, rect.bottom() - 3.0)], Stroke::new(1.0, Color32::from_gray(g)));
        x += gap;
    }
    if resp.dragged() {
        let fine = if ui.input(|i| i.modifiers.shift) { 0.1 } else { 1.0 };
        *v = (*v + resp.drag_delta().x / width * lim * fine).clamp(-lim, lim);
    }
    if resp.double_clicked() {
        *v = 0.0;
    }
    resp.on_hover_and_drag_cursor(egui::CursorIcon::ResizeHorizontal).on_hover_text(format!("{id} master: drag sideways (Shift for fine), double-click to reset"));
}

/// A colour wheel: drag anywhere in it and the puck moves as far as the pointer does. Shift: it jumps to the
/// pointer. Ctrl: the drag turns the master instead. `v` is the R, G, B balance and the master; `range` is the
/// shift at the rim. An arc round it shows how far the master is up or down (within ±`lim`).
fn wheel(ui: &mut egui::Ui, id: &str, v: &mut [f32; 4], range: f32, lim: f32, size: f32) -> bool {
    let (rect, resp) = ui.allocate_exact_size(vec2(size, size), Sense::click_and_drag());
    let changed = wheel_at(ui, &resp, rect, v, range, Some(lim), true);
    resp.on_hover_text(format!("{id}: drag anywhere to shift the colour balance · Shift jumps to the pointer · Ctrl drags the master · double-click resets the colour"));
    changed
}

/// Draw a wheel in `rect` and, while `live`, let `resp` turn it. `lim`: how far its master goes, None if it has none.
fn wheel_at(ui: &egui::Ui, resp: &egui::Response, rect: Rect, v: &mut [f32; 4], range: f32, lim: Option<f32>, live: bool) -> bool {
    let (c, size) = (rect.center(), rect.width());
    let r = size / 2.0 - if lim.is_some() { 7.0 } else { 1.0 };
    let inner = r - 4.0;
    let p = ui.painter();
    let at = |a: f32, rr: f32| c + vec2(a.sin(), -a.cos()) * rr;
    p.circle_filled(c, size / 2.0, Color32::from_rgb(14, 14, 17));
    if let Some(lim) = lim {
        p.circle_stroke(c, size / 2.0 - 2.5, Stroke::new(2.0, Color32::from_gray(48)));
        let turn = v[3] / lim * 2.6;
        if turn.abs() > 0.01 {
            p.add(egui::Shape::line((0..=32).map(|i| at(turn * i as f32 / 32.0, size / 2.0 - 2.5)).collect(), Stroke::new(2.0, Color32::from_gray(205))));
        }
    }
    // A thin ring of hues (red at the top, as on the vectorscope).
    let n = 96;
    let hue = |a: f32, k: f32| {
        let [r, g, b] = balance(a.sin(), a.cos()).map(|x| ((0.45 + x * 1.1) * k * 255.0).clamp(0.0, 255.0) as u8);
        Color32::from_rgb(r, g, b)
    };
    let tau = std::f32::consts::TAU;
    for i in 0..n {
        let (a0, a1) = (i as f32 / n as f32 * tau, (i + 1) as f32 / n as f32 * tau);
        p.add(egui::Shape::convex_polygon(vec![at(a0, r), at(a1, r), at(a1, r - 2.6), at(a0, r - 2.6)], hue(a0, 1.25), Stroke::NONE));
    }
    // The disc: grey in the middle, a dark tint of each hue toward the rim.
    let mut disc = egui::Mesh::default();
    disc.colored_vertex(c, Color32::from_gray(56));
    for i in 0..=n {
        let a = i as f32 / n as f32 * tau;
        disc.colored_vertex(at(a, inner), hue(a, 0.28));
        if i > 0 {
            disc.add_triangle(0, i as u32, i as u32 + 1);
        }
    }
    p.add(disc);
    // Faint crosshair through the middle, with a short brighter one at the centre.
    let faint = Stroke::new(1.0, Color32::from_white_alpha(38));
    p.line_segment([c - vec2(inner, 0.0), c + vec2(inner, 0.0)], faint);
    p.line_segment([c - vec2(0.0, inner), c + vec2(0.0, inner)], faint);
    let q = puck([v[0], v[1], v[2]]).map(|x| x / range);
    let at_puck = c + vec2(q[0], -q[1]) * inner;
    if q != [0.0, 0.0] {
        p.line_segment([c, at_puck], Stroke::new(1.0, Color32::from_white_alpha(60)));
    }
    p.circle_filled(at_puck, 3.0, Color32::from_gray(235));
    let mut changed = false;
    if live
        && resp.dragged()
        && let Some(m) = resp.interact_pointer_pos()
    {
        let keys = ui.input(|i| i.modifiers);
        if let Some(lim) = lim.filter(|_| keys.command) {
            v[3] = (v[3] + resp.drag_delta().x / size * lim).clamp(-lim, lim);
        } else {
            let mut d = if keys.shift { m - c } else { at_puck + resp.drag_delta() - c } / inner;
            if d.length() > 1.0 {
                d = d.normalized();
            }
            let rgb = balance(d.x, -d.y).map(|x| x * range);
            v[..3].copy_from_slice(&rgb);
        }
        changed = true;
    }
    if live && resp.double_clicked() {
        v[..3].fill(0.0);
        changed = true;
    }
    changed
}

/// Put a point at `at` (an untouched curve first gets its two ends) and return its index.
fn add_point(pts: &mut Vec<[f32; 2]>, at: [f32; 2]) -> usize {
    if pts.is_empty() {
        *pts = vec![[0.0, 0.0], [1.0, 1.0]];
    }
    let i = pts.partition_point(|p| p[0] < at[0]);
    // Points need distinct x: nudge inside the gap between the neighbours.
    let lo = if i > 0 { pts[i - 1][0] + 0.01 } else { 0.0 };
    let hi = if i < pts.len() { pts[i][0] - 0.01 } else { 1.0 };
    if lo > hi {
        return if i > 0 && (at[0] - pts[i - 1][0]).abs() < 0.02 { i - 1 } else { i.min(pts.len() - 1) };
    }
    pts.insert(i, [at[0].clamp(lo, hi), at[1].clamp(0.0, 1.0)]);
    i
}

/// Move point `i` to `at`, never past its neighbours (so the order, and every index, stays put).
fn move_point(pts: &mut [[f32; 2]], i: usize, at: [f32; 2]) {
    let lo = if i > 0 { pts[i - 1][0] + 0.01 } else { 0.0 };
    let hi = if i + 1 < pts.len() { pts[i + 1][0] - 0.01 } else { 1.0 };
    pts[i] = [at[0].clamp(lo.min(hi), hi.max(lo)), at[1].clamp(0.0, 1.0)];
}

/// Remove point `i`; a curve back to the plain diagonal becomes "untouched" again.
fn remove_point(pts: &mut Vec<[f32; 2]>, i: usize) {
    if pts.len() > 2 {
        pts.remove(i);
    }
    if pts.len() == 2 && pts[0] == [0.0, 0.0] && pts[1] == [1.0, 1.0] {
        pts.clear();
    }
}

/// Y, R, G, B.
const CHANNELS: [Color32; 4] = [Color32::from_rgb(222, 222, 222), Color32::from_rgb(226, 40, 40), Color32::from_rgb(40, 180, 50), Color32::from_rgb(40, 85, 235)];

/// One number box: name, value, range, how it's shown (times, plus), decimals, default, underline.
type Value<'a> = (&'a str, &'a mut f32, std::ops::RangeInclusive<f32>, (f32, f32), usize, f32, Vec<Color32>);

/// Named number boxes spread over a row; double-click a name to reset it.
fn value_row(ui: &mut egui::Ui, values: Vec<Value>) {
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 32.0), Sense::hover());
    let w = row.width() / values.len() as f32;
    for (i, (name, v, range, show, decimals, default, line)) in values.into_iter().enumerate() {
        let cell = Rect::from_min_size(pos2(row.left() + i as f32 * w, row.top()), vec2(w, row.height()));
        let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(cell).layout(Layout::right_to_left(Align::Center)));
        ui.spacing_mut().item_spacing.x = 5.0;
        number(&mut ui, 40.0f32.min(w * 0.46), v, range, show, decimals, &line);
        let text = RichText::new(name).size(11.5).color(Color32::from_gray(165));
        if ui.add(egui::Label::new(text).truncate().sense(Sense::click())).on_hover_text(format!("{name} (double-click to reset)")).double_clicked() {
            *v = default;
        }
    }
}

/// The curves editor. Press anywhere to put a point there (and keep dragging it), press a point to
/// move it, right-click or double-click a point to remove it. Shift+click adds a point on the curve as it is;
/// Alt keeps a dragged point where it changes nothing.
/// `hue`: one of `HUE_CURVES` rather than a plain curve.
fn curves_ui(ui: &mut egui::Ui, pts: &mut Vec<[f32; 2]>, color: Color32, size: egui::Vec2, behind: &[[f32; 128]; 3], hue: Option<usize>) -> bool {
    let curve = |pts: &[[f32; 2]], x: f32| hue.map_or_else(|| curve(pts, x), |k| hue_curve(k, pts, x));
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click_and_drag());
    let inner = rect.shrink(6.0);
    let p = ui.painter_at(rect);
    p.rect(rect, 0.0, Color32::from_rgb(35, 35, 40), Stroke::new(1.0, Color32::from_gray(18)), StrokeKind::Inside);
    for i in 0..=16 {
        let f = i as f32 / 16.0;
        let s = Stroke::new(1.0, Color32::from_gray(if i % 4 == 0 { 52 } else { 42 }));
        p.vline(inner.left() + inner.width() * f, inner.y_range(), s);
        p.hline(inner.x_range(), inner.top() + inner.height() * f, s);
    }
    if let Some(kind) = hue {
        // What the curve runs over, along the middle: the hues, dark to bright, or grey to strong.
        let n = 72;
        for i in 0..n {
            let (x, w) = (i as f32 / n as f32, inner.width() / n as f32);
            let c = match kind {
                0..=2 => egui::ecolor::Hsva::new(x, 0.85, 0.8, 1.0).into(),
                3 => Color32::from_gray((x * 235.0) as u8 + 10),
                _ => Color32::from(egui::ecolor::Hsva::new(0.0, x, 0.75, 1.0)),
            };
            let at = pos2(inner.left() + i as f32 * w, inner.top());
            p.rect_filled(Rect::from_min_size(at, vec2(w + 0.5, inner.height())), 0.0, c.gamma_multiply(0.2));
            p.rect_filled(Rect::from_min_size(pos2(at.x, inner.bottom() - 5.0), vec2(w + 0.5, 5.0)), 0.0, c);
        }
        p.hline(inner.x_range(), inner.center().y, Stroke::new(1.0, Color32::from_gray(120)));
    }
    for (b, c) in behind.iter().zip(&CHANNELS[1..]).filter(|_| hue.is_none()) {
        let w = inner.width() / 128.0;
        let top: Vec<Pos2> = b.iter().enumerate().map(|(i, v)| pos2(inner.left() + (i as f32 + 0.5) * w, inner.bottom() - v * inner.height())).collect();
        for q in &top {
            p.rect_filled(Rect::from_min_max(pos2(q.x - w / 2.0, q.y), pos2(q.x + w / 2.0, inner.bottom())), 0.0, c.gamma_multiply(0.13));
        }
        p.add(egui::Shape::line(top, Stroke::new(1.0, c.gamma_multiply(0.55))));
    }
    let to_s = |q: [f32; 2]| pos2(inner.left() + q[0] * inner.width(), inner.bottom() - q[1] * inner.height());
    let to_n = |s: Pos2| [((s.x - inner.left()) / inner.width()).clamp(0.0, 1.0), ((inner.bottom() - s.y) / inner.height()).clamp(0.0, 1.0)];
    let near = |s: Pos2, pts: &[[f32; 2]]| {
        let d = |i: &usize| to_s(pts[*i]).distance(s);
        (0..pts.len()).filter(|i| d(i) < 10.0).min_by(|a, b| d(a).total_cmp(&d(b)))
    };
    let grab = resp.id.with("grab");
    let mut changed = false;

    let keys = ui.input(|i| i.modifiers);
    let pressed = ui.input(|i| i.pointer.primary_pressed()) && resp.hovered();
    if pressed && let Some(s) = ui.input(|i| i.pointer.interact_pos()) {
        let i = match near(s, pts) {
            Some(i) => i,
            None => {
                changed = true;
                match hue {
                    // The rest of the curve stays put: neutral points beside the first one, or at both ends.
                    Some(k) if pts.is_empty() => {
                        let x = to_n(s)[0];
                        *pts = if k > 2 { vec![[0.0, 0.5], [1.0, 0.5]] } else { [x - 0.1, x + 0.1].map(|x: f32| [x.rem_euclid(1.0), 0.5]).to_vec() };
                        pts.sort_by(|a, b| a[0].total_cmp(&b[0]));
                    }
                    _ => {}
                }
                let [x, y] = to_n(s);
                add_point(pts, [x, if keys.shift { curve(pts, x) } else { y }])
            }
        };
        if !keys.shift {
            ui.data_mut(|d| d.insert_temp(grab, i));
        }
    }
    let held = ui.data(|d| d.get_temp::<usize>(grab));
    if let (Some(i), Some(s)) = (held, ui.input(|i| i.pointer.interact_pos()))
        && ui.input(|i| i.pointer.primary_down())
        && i < pts.len()
    {
        let before = pts[i];
        let mut to = to_n(s);
        if keys.alt {
            to[1] = if hue.is_some() { 0.5 } else { to[0] };
        }
        move_point(pts, i, to);
        changed |= pts[i] != before;
    }
    if !ui.input(|i| i.pointer.primary_down()) {
        ui.data_mut(|d| d.remove::<usize>(grab));
    }
    if (resp.secondary_clicked() || resp.double_clicked())
        && let Some(i) = resp.interact_pointer_pos().and_then(|s| near(s, pts))
    {
        match hue {
            None => remove_point(pts, i),
            Some(_) => {
                pts.remove(i);
                if pts.iter().all(|p| p[1] == 0.5) {
                    pts.clear();
                }
            }
        }
        changed = true;
    }

    let line: Vec<Pos2> = (0..=96).map(|i| i as f32 / 96.0).map(|x| to_s([x, curve(pts, x).clamp(0.0, 1.0)])).collect();
    p.add(egui::Shape::line(line, Stroke::new(1.3, color)));
    let hover = resp.hover_pos();
    let hot = held.or_else(|| hover.and_then(|s| near(s, pts)));
    if hot.is_some() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Move);
    }
    for (i, q) in pts.iter().enumerate() {
        let r = if hot == Some(i) { 6.0 } else { 4.5 };
        p.circle(to_s(*q), r, if hot == Some(i) { color } else { Color32::from_gray(20) }, Stroke::new(1.5, color));
    }
    // Input → output readout under the pointer (or of the point being dragged).
    if let Some(n) = held.filter(|&i| i < pts.len()).map(|i| pts[i]).or_else(|| hover.map(|s| { let x = to_n(s)[0]; [x, curve(pts, x)] })) {
        let (x, y) = (n[0], n[1].clamp(0.0, 1.0));
        let text = match hue {
            None => format!("in {:.0}  out {:.0}", x * 255.0, y * 255.0),
            Some(0) => format!("hue {:.0}°  turned {:+.0}°", x * 360.0, y * 180.0 - 90.0),
            Some(k @ 1..=2) => format!("hue {:.0}°  {} {:.0}%", x * 360.0, if k == 1 { "saturation" } else { "brightness" }, y * 200.0),
            Some(k) => format!("{} {:.0}%  saturation {:.0}%", if k == 3 { "brightness" } else { "saturation" }, x * 100.0, y * 200.0),
        };
        p.text(inner.left_top() + vec2(4.0, 2.0), egui::Align2::LEFT_TOP, text, egui::FontId::monospace(10.0), Color32::from_gray(150));
    }
    changed
}

/// Returns the ways to track the window in, when asked: true is forwards.
fn window_ui(ui: &mut egui::Ui, g: &mut Grade, job: Option<&super::compose::TrackJob>) -> Vec<bool> {
    let running = job.is_some();
    ui.horizontal(|ui| {
        for (name, kind) in [("None", None), ("Circle", Some(true)), ("Rectangle", Some(false))] {
            if ui.selectable_label(g.window.as_ref().map(|w| w.ellipse) == kind, name).clicked() {
                let old = g.window.take().unwrap_or_else(|| Window::new(true));
                g.window = kind.map(|ellipse| Window { ellipse, ..old });
            }
        }
    });
    let Some(w) = &mut g.window else {
        ui.weak("Pick a shape: this node then only works inside it. Drag it in the viewer: inside to move it, white points to size and turn it, pink for its soft edge.");
        return Vec::new();
    };
    let mut go = Vec::new();
    ui.horizontal_wrapped(|ui| {
        ui.label("Follow the picture");
        for (label, tip, ways) in [
            ("Track Clip", "From this frame to both ends of the clip", &[true, false][..]),
            ("Backward", "From this frame to the clip's start", &[false]),
            ("Forward", "From this frame to the clip's end", &[true]),
        ] {
            if ui.add_enabled(!running, egui::Button::new(label)).on_hover_text(tip).clicked() {
                go = ways.to_vec();
            }
        }
        if let Some(j) = job
            && ui.button("Stop").clicked()
        {
            j.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        if !w.track.is_empty() && ui.add_enabled(!running, egui::Button::new("Clear")).on_hover_text("Forget the movement: the window stays put").clicked() {
            w.track.clear();
        }
    });
    ui.weak(match w.track.len() {
        _ if running => "Tracking…".to_string(),
        0 => "Put the window on something with detail, then track it.".into(),
        n => format!("{n} frames tracked. Moving the window moves it on every frame. If it slips, track again from the last good frame."),
    });
    ui.separator();
    let s = &mut w.shape;
    dial(ui, "Position X", &mut s.center[0], 0.0..=1.0, false, 0.5);
    dial(ui, "Position Y", &mut s.center[1], 0.0..=1.0, false, 0.5);
    dial(ui, "Width", &mut s.size[0], 0.02..=4.0, true, 0.5);
    dial(ui, "Height", &mut s.size[1], 0.02..=4.0, true, 0.5);
    dial(ui, "Rotation", &mut s.angle, -180.0..=180.0, false, 0.0);
    dial(ui, "Softness", &mut s.softness, 0.0..=1.0, false, 0.1);
    if !w.ellipse {
        dial(ui, "Corners", &mut s.corner, 0.0..=0.5, false, 0.0);
    }
    ui.checkbox(&mut s.invert, "Invert (work outside it)");
    go
}

fn mixer_ui(ui: &mut egui::Ui, g: &mut Grade) {
    let mut m = g.mixer.clone().unwrap_or_default();
    ui.horizontal(|ui| {
        ui.checkbox(&mut m.mono, "Monochrome").on_hover_text("Black and white, mixed from the three channels");
        ui.checkbox(&mut m.preserve, "Preserve Luminance").on_hover_text("Greys stay as bright as they are, whatever the mix");
        if ui.add_enabled(g.mixer.is_some(), egui::Button::new("Reset")).clicked() {
            m = Mixer::default();
        }
    });
    let usual = Mixer::default();
    let rows: Vec<(&str, &mut [f32; 3], [f32; 3])> =
        if m.mono { vec![("Black and White", &mut m.grey, usual.grey)] } else { ["Red Output", "Green Output", "Blue Output"].into_iter().zip(&mut m.rows).zip(usual.rows).map(|((n, r), u)| (n, r, u)).collect() };
    for (name, row, usual) in rows {
        ui.strong(name);
        ui.push_id(name, |ui| {
            for (i, from) in ["Red", "Green", "Blue"].into_iter().enumerate() {
                dial(ui, from, &mut row[i], -2.0..=2.0, false, usual[i]);
            }
        });
    }
    g.mixer = (m != Mixer::default()).then_some(m);
}

/// A clip in the strip: number and start, picture, name.
pub(super) const STRIP_TILE: egui::Vec2 = vec2(140.0, 118.0);
const PORT: Color32 = Color32::from_rgb(140, 190, 40);
const KEY: Color32 = Color32::from_rgb(90, 150, 235);

/// A colour node tile: 4 by 3 grid cells.
const CNODE: egui::Vec2 = vec2(4.0 * GRID, 3.0 * GRID);

/// Where node `i` sits: its saved place, or in a row after the one before.
pub(super) fn node_pos(n: &Grade, i: usize) -> [f32; 2] {
    n.pos.unwrap_or([2.0 * GRID + i as f32 * (CNODE.x + GRID), 2.0 * GRID])
}

/// Give serial node `i` the place right of what's before it: a node, or a group and its mixer.
pub(super) fn seat(g: &mut Grade, i: usize) {
    let new = match i.checked_sub(1).map(|k| g.group(k)) {
        Some(group) => {
            let gap = if group.len() > 1 { 3.0 } else { 1.0 };
            [node_pos(g.node_mut(group.start), group.start)[0] + CNODE.x + gap * GRID, node_pos(g.node_mut(group.start), group.start)[1]]
        }
        None => node_pos(&Grade::default(), 0),
    };
    g.node_mut(i).pos = Some(new);
    make_room(g, i);
}

/// Add a node beside node `sel`, sharing its input, under those that already do. A group is of one kind: `join`
/// only counts for a new one. Returns its number.
pub(super) fn add_branch(g: &mut Grade, sel: usize, join: Join) -> usize {
    let group = g.group(sel);
    let join = if group.len() > 1 { g.node_mut(group.end - 1).join } else { join };
    let below = |g: &mut Grade, i: usize| node_pos(g.node_mut(i), i)[1] + CNODE.y + GRID;
    let y = group.clone().map(|i| below(g, i)).fold(0.0, f32::max);
    let x = node_pos(g.node_mut(group.start), group.start)[0];
    g.insert_node(group.end, Grade { join, pos: Some([x, y]), ..Grade::default() });
    // The mixer stands between the group and what follows.
    let room = 3.0 * GRID;
    let mut after: Vec<&mut [f32; 2]> = g.more[group.end..].iter_mut().filter_map(|n| n.pos.as_mut()).filter(|p| p[0] > x).collect();
    let next = after.iter().map(|p| p[0] - x - CNODE.x).fold(room, f32::min);
    after.iter_mut().for_each(|p| p[0] += room - next.max(0.0));
    group.end
}

/// Nodes after node `i` move right if one of them is under it (ones without a place of their own do anyway).
pub(super) fn make_room(g: &mut Grade, i: usize) {
    let new = egui::Vec2::from(node_pos(g.node_mut(i), i));
    let mut after: Vec<&mut [f32; 2]> = g.more[i..].iter_mut().filter_map(|n| n.pos.as_mut()).collect();
    if after.iter().any(|q| (q[0] - new.x).abs() < CNODE.x && (q[1] - new.y).abs() < CNODE.y) {
        after.iter_mut().for_each(|q| q[0] += CNODE.x + GRID);
    }
}

impl App {
    /// Put a node after the selected one and select it.
    pub(super) fn add_color_node(&mut self, g: &mut Grade, node: Grade) {
        if let Some(r) = self.look_clip() {
            self.end_grade_track(r);
        }
        let at = g.group(self.color_node.min(g.more.len())).end;
        g.insert_node(at, node);
        seat(g, at);
        self.color_node = at;
        self.panels.color_nodes = true;
    }

    pub(super) fn color_page(&mut self, ui: &mut egui::Ui) {
        let target = self.look_clip();
        self.desk.picked.retain(|&r| self.timeline.get(r).is_some());
        if target.is_none_or(|r| !self.desk.picked.contains(&r)) {
            self.desk.picked.clear();
        }
        let orig = target.map(|r| self.grade_of(r));
        let mut g = orig.clone().unwrap_or_default();
        let on = target.is_some();
        self.color_node = self.color_node.min(g.more.len());
        let sel = self.color_node;
        let tall = self.vertical();
        if tall {
            // Tall picture: the viewer is a full-height column on the right.
            let w = self.vertical_viewer_width(ui);
            egui::Panel::right("color-viewer").resizable(true).default_size(w).frame(pane()).show(ui, |ui| self.color_viewer(ui, target, &mut g));
        }
        let h = (ui.available_height() * 0.37).clamp(312.0, 470.0);
        egui::Panel::bottom("palettes").resizable(true).default_size(h).min_size(300.0).frame(bare()).show(ui, |ui| {
            self.palette_bar(ui, &g);
            let w = ui.available_width();
            if self.panels.scopes {
                egui::Panel::right("scopes").resizable(true).default_size(w * 0.25).frame(pane()).show(ui, |ui| self.scopes_ui(ui));
            }
            let w = ui.available_width();
            egui::Panel::left("wheels").resizable(true).default_size(w * 0.5).min_size(400.0).frame(pane()).show(ui, |ui| ui.add_enabled_ui(on, |ui| { let space = g.space(sel); self.wheels_ui(ui, g.node_mut(sel), space) }));
            egui::CentralPanel::default().frame(pane()).show(ui, |ui| ui.add_enabled_ui(on, |ui| self.node_tools(ui, g.node_mut(sel))));
        });
        if self.panels.color_timeline {
            let h = 34.0 + 13.0 * self.timeline.video.len().min(4) as f32;
            egui::Panel::bottom("color-timeline").exact_size(h).frame(bare()).show(ui, |ui| self.mini_timeline(ui, target));
        }
        if self.panels.strip {
            egui::Panel::bottom("clip-strip").exact_size(STRIP_TILE.y + 16.0).frame(pane()).show(ui, |ui| self.clip_strip(ui, target));
        }
        if self.panels.color_fx {
            egui::Panel::right("color-effects").resizable(true).default_size(268.0).size_range(200.0..=460.0).frame(pane()).show(ui, |ui| ui.add_enabled_ui(on, |ui| self.node_effects_ui(ui, &mut g)));
        }
        let w = ui.available_width();
        if let Some(which) = self.panels.gallery {
            let share = if tall { 0.5 } else { 0.26 };
            egui::Panel::left("gallery").resizable(true).default_size(w * share).frame(bare()).show(ui, |ui| self.gallery_ui(ui, which, &mut g, on));
        }
        if !tall {
            if self.panels.color_nodes {
                egui::Panel::right("color-nodes").resizable(true).default_size(w * 0.32).frame(pane()).show(ui, |ui| ui.add_enabled_ui(on, |ui| self.color_nodes_ui(ui, &mut g, target)));
            }
            egui::CentralPanel::default().frame(pane()).show(ui, |ui| self.color_viewer(ui, target, &mut g));
        } else {
            egui::CentralPanel::default().frame(pane()).show(ui, |ui| {
                if self.panels.color_nodes {
                    ui.add_enabled_ui(on, |ui| self.color_nodes_ui(ui, &mut g, target));
                }
            });
        }
        if let (Some(r), Some(orig)) = (target, orig)
            && g != orig
        {
            self.set_grade(r, g);
        }
        if let Some(id) = self.desk.act.take() {
            self.color_action(id, ui.ctx());
        }
        if let Some((file, g)) = self.desk.give.take() {
            self.apply_grade(&file, &g);
        }
        if let Some(like) = self.desk.like.take() {
            self.shot_match(like, ui.ctx());
        }
        if let (Some(r), Some(go)) = (target, self.smart_go.take()) {
            self.start_smart(r, super::compose::Target::Grade(sel), go, ui.ctx());
        }
        let go = std::mem::take(&mut self.window_go);
        if let Some(r) = target.filter(|_| !go.is_empty()) {
            let t = self.clip_time(r);
            self.start_track(r, super::compose::Target::Window(sel), go.into_iter().map(|forward| (t, forward, true)).collect(), ui.ctx());
        }
    }

    /// The row of tools above the palettes: which one sits beside the wheels, and the scopes.
    fn palette_bar(&mut self, ui: &mut egui::Ui, g: &Grade) {
        let fill = egui::Frame::new().fill(PANEL).inner_margin(egui::Margin::symmetric(12, 0));
        egui::Panel::top("palette-bar").exact_size(38.0).frame(fill).show(ui, |ui| {
            let n = g.nodes().nth(self.color_node).cloned().unwrap_or_default();
            let row = ui.max_rect();
            ui.horizontal_centered(|ui| {
                for (hdr, icon, tip, used) in [(false, "wheel", "Primaries: the colour wheels", false), (true, "hdr", "HDR Wheels: exposure in stops, for everything and for six parts of the brightness. Made for log footage; they run before the other wheels", !n.hdr.rests())] {
                    let r = tool_button(ui, icon, self.desk.hdr == hdr, tip);
                    if used {
                        ui.painter().circle_filled(r.rect.right_top() + vec2(-2.0, 3.0), 2.5, ACCENT);
                    }
                    if r.clicked() {
                        self.desk.hdr = hdr;
                    }
                }
                ui.add_space((row.left() + row.width() * if self.panels.scopes { 0.41 } else { 0.55 } - ui.cursor().left()).max(8.0));
                let tools = [
                    ("curve", "Curves", n.curves.iter().chain(&n.hue_curves).any(|c| !c.is_empty())),
                    ("dropper", "Qualifier: work on some colours only", n.qualifier.is_some()),
                    ("window", "Window: work inside a shape", n.window.is_some()),
                    ("person", "Smart Mask: work on a person or thing", n.smart.is_some()),
                    ("key", "Key: how strongly this node works", n.key_gain != 1.0 || n.key_invert),
                    ("mixer", "RGB Mixer: make each channel from all three", n.mixer.is_some()),
                ];
                for (i, (icon, tip, used)) in tools.into_iter().enumerate() {
                    let r = tool_button(ui, icon, self.color_tab == i, tip);
                    if used {
                        ui.painter().circle_filled(r.rect.right_top() + vec2(-2.0, 3.0), 2.5, ACCENT); // in use on this node
                    }
                    if r.clicked() {
                        self.color_tab = i;
                        if i == 1 {
                            self.color_pick.get_or_insert(Pick::Set);
                        }
                    }
                    split_line(ui);
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if tool_button(ui, "scope", self.panels.scopes, "Scopes").clicked() {
                        self.panels.scopes = !self.panels.scopes;
                    }
                });
            });
            ui.painter().hline(ui.clip_rect().x_range(), row.bottom(), Stroke::new(1.0, LINE));
        });
    }

    /// The whole timeline in a few lines: a bar per clip. Press or drag to move the playhead.
    fn mini_timeline(&mut self, ui: &mut egui::Ui, current: Option<ClipRef>) {
        let (rect, resp) = ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
        let p = ui.painter_at(rect);
        let area = Rect::from_min_max(rect.min + vec2(32.0, 0.0), rect.max - vec2(8.0, 0.0));
        let dur = self.timeline.duration().max(1);
        let fps = self.fps();
        let x = |t: i64| area.left() + area.width() * (t as f64 / dur as f64) as f32;
        // Up to ten labels, each on a whole frame.
        let n = (area.width() / 150.0).clamp(1.0, 10.0) as i64;
        for i in 0..n {
            let t = fps.snap(dur * i / n);
            p.vline(x(t), rect.top() + 2.0..=rect.top() + 24.0, Stroke::new(1.0, Color32::from_gray(85)));
            p.text(pos2(x(t) + 4.0, rect.top() + 11.0), egui::Align2::LEFT_CENTER, fps.timecode(t), egui::FontId::proportional(10.0), Color32::from_gray(150));
        }
        let rows = self.timeline.video.len().min(4);
        for (k, i) in (0..self.timeline.video.len()).rev().take(4).enumerate() {
            let y = rect.top() + 34.0 + 13.0 * k as f32;
            p.text(pos2(rect.left() + 16.0, y), egui::Align2::CENTER_CENTER, format!("V{}", i + 1), egui::FontId::proportional(10.0), Color32::from_gray(215));
            for c in &self.timeline.video[i].clips {
                let r = Rect::from_x_y_ranges(x(c.start)..=(x(c.end()) - 1.0).max(x(c.start) + 1.0), y - 4.0..=y + 4.0);
                p.rect_filled(r, 0.0, super::edit::VIDEO_CLIP.gamma_multiply(if c.disabled { 0.4 } else { 1.0 }));
                if current == Some(ClipRef { kind: Kind::Video, track: i, start: c.start }) {
                    p.rect_stroke(r, 0.0, Stroke::new(1.0, ACCENT), StrokeKind::Outside);
                }
            }
        }
        for m in self.timeline.markers.iter().filter(|m| m.t <= dur) {
            super::edit::paint_marker(&p, x(m.t), rect.top() + 2.0, m.color);
        }
        let head = x(self.timeline_mon.playhead.min(dur));
        super::edit::paint_playhead(&p, head, rect.top() + 2.0, rect.top() + 40.0 + 13.0 * rows.saturating_sub(1) as f32);
        if resp.is_pointer_button_down_on()
            && let Some(q) = resp.interact_pointer_pos()
        {
            let t = ((q.x - area.left()) / area.width()).clamp(0.0, 1.0) as f64 * dur as f64;
            self.timeline_mon.seek(&self.audio.clone(), fps.snap(t as i64).min(fps.snap(dur - 1)));
        }
    }

    /// The colour nodes on a grid, wired Source → 01 → 02 … → Output in the order they apply.
    /// Select, drag (snaps to the grid; onto a wire: into the chain there), click the number to switch off,
    /// double-click to name, right-click for the rest.
    fn color_nodes_ui(&mut self, ui: &mut egui::Ui, g: &mut Grade, target: Option<ClipRef>) {
        title(ui, "Nodes", |ui| ui.menu_button("Add and Grade  ▾", |ui| {
            self.color_menu(ui);
            ui.separator();
            if ui.button("Add CST Node").on_hover_text("Add a Color Space Transform node after the selected one").clicked() {
                self.add_color_node(g, Grade { cst: Some(Cst::default()), ..Grade::default() });
            }
            ui.separator();
            let file = self.look_clip().map(|r| self.clip_file(r)).unwrap_or_default();
            if ui.button("Copy Grade").clicked() {
                self.grade_clipboard = Some((file.clone(), g.clone()));
            }
            if ui.add_enabled(self.grade_clipboard.is_some(), egui::Button::new("Paste Grade")).clicked()
                && let Some((from, new)) = self.grade_clipboard.clone()
            {
                *g = if from == file { new } else { new.portable() };
                self.color_node = 0; // it may have fewer nodes
            }
        }));
        let (rect, bg) = ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
        let painter = ui.painter_at(rect);
        node_grid(&painter, rect, self.color_pan, 1.0);
        bg.context_menu(|ui| self.nodes_menu(ui, g));
        self.color_pan += middle_drag(ui, rect);
        if bg.dragged_by(egui::PointerButton::Primary) {
            self.color_pan += bg.drag_delta();
        }
        if bg.hovered() {
            self.color_pan += ui.input(|i| i.smooth_scroll_delta);
        }
        let origin = rect.min + self.color_pan;
        let count = 1 + g.more.len();
        let tiles: Vec<Rect> = (0..count).map(|i| Rect::from_min_size(origin + egui::Vec2::from(node_pos(g.node_mut(i), i)), CNODE)).collect();
        let port = |r: &Rect, out: bool| pos2(if out { r.right() } else { r.left() }, r.center().y);
        // Source on the left edge, Output on the right, wires in order between.
        let y = rect.top() + (rect.height() * 0.54).min(rect.height() - 20.0);
        let (src, dst) = (pos2(rect.left() + 10.0, y), pos2(rect.right() - 10.0, y));
        // Wires from what's before to each node; a group's nodes meet in a mixer. With the number a node dropped on
        // the wire gets (None: inside a group, where only branches of one node fit).
        let mut wires: Vec<([Pos2; 2], Option<usize>)> = Vec::new();
        let mut mixers: Vec<(Pos2, usize)> = Vec::new();
        let (mut from, mut i) = (src, 0);
        while i < count {
            let group = g.group(i);
            i = group.end;
            let own = &tiles[group.clone()];
            wires.extend(own.iter().map(|t| ([from, port(t, false)], Some(group.start))));
            from = port(&own[0], true);
            if own.len() > 1 {
                let x = own.iter().map(|t| t.right()).fold(f32::MIN, f32::max) + 1.5 * GRID;
                let mixer = pos2(x, own.iter().map(|t| t.center().y).sum::<f32>() / own.len() as f32);
                wires.extend(own.iter().map(|t| ([port(t, true), mixer], None)));
                mixers.push((mixer, group.start));
                from = mixer;
            }
        }
        wires.push(([from, dst], Some(count)));
        // The wire under a tile being dragged, other than its own: it goes in there.
        let under = |i: usize| {
            let (c, own) = (tiles[i].center(), [port(&tiles[i], false), port(&tiles[i], true)]);
            let far = |[a, b]: [Pos2; 2]| (a + (b - a) * ((c - a).dot(b - a) / (b - a).length_sq().max(1.0)).clamp(0.0, 1.0)).distance(c);
            let near = |k: &usize| wires[*k].1.is_some() && !wires[*k].0.iter().any(|p| own.contains(p)) && far(wires[*k].0) < 14.0;
            (0..wires.len()).filter(near).min_by(|&a, &b| far(wires[a].0).total_cmp(&far(wires[b].0)))
        };
        let dragged = ui.data(|d| d.get_temp::<usize>(bg.id)).filter(|&i| i < count);
        let into = dragged.and_then(under);
        for (i, ([a, b], _)) in wires.iter().enumerate() {
            wire(&painter, *a, *b, if into == Some(i) { ACCENT } else { Color32::from_gray(125) });
        }
        let into = into.and_then(|k| wires[k].1);
        for (at, first) in mixers {
            let r = Rect::from_center_size(at, vec2(20.0, 20.0));
            let join = g.node_mut(first + 1).join;
            let parallel = join == Join::Parallel;
            round_fill(&painter, r, 5.0, Color32::from_rgb(56, 57, 66));
            round_stroke(&painter, r, 5.0, Stroke::new(1.0, Color32::from_gray(16)), StrokeKind::Outside);
            painter.text(at, egui::Align2::CENTER_CENTER, if parallel { "+" } else { "L" }, egui::FontId::proportional(13.0), PORT);
            let resp = ui.interact(r, ui.make_persistent_id(("color-mixer", first)), Sense::click());
            let mut to = join;
            resp.context_menu(|ui| {
                if ui.selectable_label(parallel, if parallel { "Parallel Mixer" } else { "Turn into Parallel" }).clicked() {
                    to = Join::Parallel;
                }
                if ui.selectable_label(!parallel, if parallel { "Turn into Layers" } else { "Layer Mixer" }).clicked() && parallel {
                    to = Join::Layer(Blend::Normal);
                }
                if let Join::Layer(now) = join {
                    ui.separator();
                    ui.weak("Composite Mode");
                    for b in Blend::ALL {
                        if ui.radio(b == now, b.label()).clicked() {
                            to = Join::Layer(b);
                        }
                    }
                }
            });
            if to != join {
                (first + 1..g.group(first).end).for_each(|i| g.node_mut(i).join = to);
            }
            resp.on_hover_text(if parallel { "Parallel: adds up what these nodes change · right-click for more" } else { "Layers: each node covers those above it, where its key says so · right-click for more" });
        }
        // The alpha output, below the other one, wired to the key of the node that cuts the clip out.
        let (key, alpha) = (|r: &Rect| pos2(r.right(), r.bottom() - 10.0), dst + vec2(0.0, 40.0));
        let cutter = g.nodes().position(|n| n.alpha);
        if let Some(i) = cutter {
            wire(&painter, key(&tiles[i]) + vec2(5.0, 0.0), alpha, KEY);
            let r = Rect::from_center_size(alpha, vec2(12.0, 20.0));
            round_fill(&painter, r, 3.0, BAR);
            painter.circle_filled(alpha, 3.5, KEY);
            let empty = !g.node_mut(i).limited();
            let resp = ui.interact(r.expand(4.0), ui.make_persistent_id("color-alpha"), Sense::click());
            resp.context_menu(|ui| {
                if ui.button("Remove Alpha Output").clicked() {
                    g.cut_by(None);
                }
            });
            resp.on_hover_text(if empty { "Alpha Output: pick out what should stay with that node's Smart Mask, window or qualifier" } else { "Alpha Output: the tracks below show where that node's key is empty · drag another node's blue key here · right-click to remove" });
        }
        for (p, tip) in [(src, "Source"), (dst, "Output")] {
            round_fill(&painter, Rect::from_center_size(p, vec2(12.0, 20.0)), 3.0, BAR);
            painter.circle_filled(p, 3.5, PORT);
            ui.interact(Rect::from_center_size(p, vec2(12.0, 20.0)), ui.make_persistent_id(("color-port", tip)), Sense::hover()).on_hover_text(tip);
        }

        let pictures = self.node_pictures(ui.ctx(), target, g);
        let mut act: Option<(usize, &str)> = None;
        for (i, tile) in tiles.iter().enumerate() {
            if let Some(f) = dropped::<DragFx>(&ui.interact(*tile, ui.make_persistent_id(("color-drop", i)), Sense::hover())) {
                self.color_node = i;
                self.add_node_effect(g, f.0);
            }
            let n = g.node_mut(i);
            let resp = ui.interact(*tile, ui.make_persistent_id(("color-node", i)), Sense::click_and_drag());
            if let Some(to) = grid_drag(ui, &resp, node_pos(n, i), 1.0) {
                n.pos = Some(to);
            }
            if resp.clicked() || resp.drag_started_by(egui::PointerButton::Primary) {
                self.color_node = i;
            }
            if resp.drag_started_by(egui::PointerButton::Primary) {
                ui.data_mut(|d| d.insert_temp(bg.id, i));
            }
            if resp.drag_stopped_by(egui::PointerButton::Primary) {
                ui.data_mut(|d| d.remove::<usize>(bg.id));
                act = into.map(|_| (i, "into"));
            }
            if resp.double_clicked() {
                self.desk.naming = Some(i);
            }
            let selected = i == self.color_node;
            round_fill(&painter, *tile, 5.0, Color32::from_rgb(56, 57, 66));
            let pic = Rect::from_min_max(tile.min + vec2(3.0, 3.0), tile.max - vec2(3.0, 20.0));
            painter.rect_filled(pic, 0.0, Color32::BLACK);
            if let Some(t) = pictures.get(i) {
                paint_fit(&painter, t, pic);
            }
            if n.off {
                painter.rect_filled(pic, 0.0, Color32::from_black_alpha(175));
            }
            painter.hline(pic.x_range(), pic.bottom() + 1.5, Stroke::new(1.5, Color32::from_rgb(90, 130, 190)));
            round_stroke(&painter, *tile, 5.0, if selected { Stroke::new(1.5, ACCENT) } else { Stroke::new(1.0, Color32::from_gray(16)) }, StrokeKind::Outside);
            let label = if n.label.is_empty() && n.cst.is_some() { "CST" } else { &n.label };
            let name = if label.is_empty() { format!("{:02}", i + 1) } else { format!("{:02} {label}", i + 1) };
            painter.with_clip_rect(tile.shrink(2.0)).text(tile.left_bottom() + vec2(10.0, -9.0), egui::Align2::LEFT_CENTER, name, egui::FontId::proportional(11.0), Color32::from_gray(if n.off { 130 } else { 235 }));
            let number = Rect::from_min_size(tile.left_bottom() - vec2(0.0, 18.0), vec2(24.0, 18.0));
            let number = ui.interact(number, ui.make_persistent_id(("color-node-number", i)), Sense::click()).on_hover_text(format!("Switch this node off or on ({})", self.keymap.label("node_toggle")));
            if number.clicked() {
                act = Some((i, "toggle"));
            }
            if self.desk.naming == Some(i) {
                let at = Rect::from_min_max(pos2(tile.left() + 24.0, tile.bottom() - 19.0), tile.max - vec2(2.0, 1.0));
                let edit = ui.put(at, egui::TextEdit::singleline(&mut n.label).font(egui::FontId::proportional(11.0)));
                if edit.lost_focus() {
                    self.desk.naming = None;
                } else {
                    edit.request_focus();
                }
            }
            if n.settings() != Grade::default() && !n.off {
                painter.circle_filled(pos2(tile.right() - 9.0, tile.bottom() - 9.0), 2.5, ACCENT); // has changes
            }
            if n.key_gain != 1.0 {
                painter.text(tile.right_bottom() + vec2(-15.0, -9.0), egui::Align2::RIGHT_CENTER, format!("{:.0}%", n.key_gain * 100.0), egui::FontId::proportional(10.0), Color32::from_gray(160));
            }
            let (a, b) = (port(tile, false), port(tile, true));
            painter.add(egui::Shape::convex_polygon(vec![a + vec2(-6.0, -4.0), a + vec2(0.0, 0.0), a + vec2(-6.0, 4.0)], PORT, Stroke::NONE));
            painter.rect_filled(Rect::from_center_size(b + vec2(3.0, 0.0), vec2(6.0, 6.0)), 0.0, PORT);
            let k = key(tile);
            painter.add(egui::Shape::convex_polygon(vec![k + vec2(0.0, -4.0), k + vec2(6.0, 0.0), k + vec2(0.0, 4.0)], KEY, Stroke::NONE));
            if cutter.is_some() {
                let pull = ui.interact(Rect::from_center_size(k + vec2(4.0, 0.0), vec2(14.0, 14.0)), ui.make_persistent_id(("color-key", i)), Sense::drag()).on_hover_text("Key: drag to the Alpha Output");
                if let Some(to) = pull.interact_pointer_pos() {
                    let near = to.distance(alpha) < 24.0;
                    wire(&painter, k + vec2(5.0, 0.0), to, if near { ACCENT } else { KEY });
                    if near && pull.drag_stopped() {
                        act = Some((i, "alpha"));
                    }
                }
            }
            resp.on_hover_text("Click to select · click its number to switch it off or on · double-click to name it · drag to move, onto a wire to put it in there · right-click for more").context_menu(|ui| {
                ui.add(egui::TextEdit::singleline(&mut n.label).hint_text("Node name").desired_width(140.0));
                for (label, what, id) in [(if n.off { "Enable Node" } else { "Disable Node" }, "toggle", "node_toggle"), (if n.alpha { "Remove Alpha Output" } else { "Add Alpha Output" }, "cut", "alpha_output"), ("Reset Node", "reset", "node_reset"), ("Move Earlier", "up", ""), ("Move Later", "down", ""), ("Delete Node", "delete", "ripple_delete")] {
                    let enabled = match what {
                        "up" => i > 0,
                        "down" => i + 1 < count,
                        "delete" => count > 1,
                        _ => true,
                    };
                    // The shortcuts act on the selected node.
                    let keys = if selected { self.keymap.label(id) } else { String::new() };
                    if ui.add_enabled(enabled, egui::Button::new(label).shortcut_text(keys)).clicked() {
                        act = Some((i, what));
                        ui.close();
                    }
                }
            });
        }
        if let (Some(r), Some((_, "into" | "up" | "down" | "delete"))) = (target, act) {
            self.end_grade_track(r);
        }
        match act {
            Some((i, "toggle")) => g.node_mut(i).off ^= true,
            Some((i, "into")) => {
                let to = into.map_or(i, |k| if k > i { k - 1 } else { k });
                g.move_node(i, to);
                seat(g, to);
                self.color_node = to;
            }
            Some((i, "reset")) => g.reset_node(i),
            Some((i, "cut")) => self.alpha_output(g, i),
            Some((i, "alpha")) if !g.node_mut(i).alpha => self.alpha_output(g, i),
            Some((i, "up")) => {
                g.swap_nodes(i, i - 1);
                self.color_node = i - 1;
            }
            Some((i, "down")) => {
                g.swap_nodes(i, i + 1);
                self.color_node = i + 1;
            }
            Some((i, "delete")) => {
                g.remove_node(i);
                self.color_node = self.color_node.min(g.more.len());
            }
            _ => {}
        }
    }

    fn color_viewer(&mut self, ui: &mut egui::Ui, target: Option<ClipRef>, g: &mut Grade) {
        let name = self.timelines[self.current_tl].name.clone();
        self.viewer_strip(ui, false, &name, |_, _| {});
        strip(ui, |ui| {
            if tool_button(ui, "still", false, &format!("Grab a still for the gallery ({})", self.keymap.label("grab_still"))).clicked() {
                self.grab_still(g);
            }
            if tool_button(ui, "glow", self.color_highlight, &format!("Highlight ({}): show what the selected node's qualifier, window and smart mask pick out, the rest in grey", self.keymap.label("highlight"))).clicked() {
                self.color_highlight = !self.color_highlight;
            }
            self.wipe_buttons(ui);
            if let Some(pick) = self.color_pick {
                ui.label(RichText::new(match pick {
                    Pick::Balance => "Click something that should be grey",
                    Pick::Black => "Click something that should be black",
                    Pick::White => "Click something that should be white",
                    _ => "Click or drag over colours",
                }).color(ACCENT));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if mode_button(ui, "bypass", self.grade_bypass, &format!("Bypass ({}): show every clip without its grade", self.keymap.label("bypass"))).clicked() {
                    self.grade_bypass = !self.grade_bypass;
                }
                if self.timeline_mon.on_gpu {
                    ui.weak("GPU").on_hover_text("The graphics card decodes this clip");
                }
            });
        });
        let (rect, resp) = ui.allocate_exact_size((ui.available_size() - vec2(0.0, 52.0)).max(vec2(10.0, 10.0)), Sense::click_and_drag());
        let moving = self.timeline_mon.navigate(ui, &resp);
        self.timeline_mon.paint(ui, rect, "Move the playhead over a clip to grade it");
        resp.context_menu(|ui| {
            if ui.add_enabled(target.is_some(), egui::Button::new("Grab Still")).clicked() {
                self.grab_still(g);
            }
            if ui.button("Export Frame as Still…").clicked() {
                self.export_still(ui.ctx());
            }
            ui.checkbox(&mut self.color_highlight, "Highlight");
            ui.checkbox(&mut self.grade_bypass, "Bypass Grades");
        });
        // A middle-drag over a handle moves the picture, not the handle: it draws, but gets no drag.
        let resp = if moving { ui.interact(rect, resp.id.with("moving"), Sense::hover()) } else { resp };
        let img = self.timeline_mon.image_rect(rect);
        let held = img.is_some_and(|img| self.wipe_grab(ui, &resp, img));
        // A window, picker or mask takes the drags.
        let mut busy = held;
        if !held
            && let Some(r) = target
            && let (Some(img), Some(own)) = (img, self.clip_rect(r, rect))
        {
            busy = self.color_pick.is_some() || self.color_tab == 3 || self.color_tab == 0 && self.curve_kind > 0;
            let space = g.space(self.color_node);
            let node = g.node_mut(self.color_node);
            if let Some(pick) = self.color_pick {
                if let Some(colours) = self.pick_colours(ui, &resp, img) {
                    self.qualify(pick, &colours, resp.clicked(), node, space);
                }
            } else if self.color_tab == 0 && self.curve_kind > 0 {
                let kind = self.curve_kind - 1;
                if let Some(colours) = self.pick_colours(ui, &resp, img) {
                    match hue_range(kind, &colours) {
                        Some(range) => add_hue_points(kind, &mut node.hue_curves[kind], range),
                        None => self.status = "Greys have no hue to pick".into(),
                    }
                }
            } else if self.color_tab == 3 {
                let mut m = node.smart.clone().unwrap_or_default();
                if self.smart_overlay(ui, &resp, rect, own, r, &mut m) {
                    node.smart = Some(m);
                    self.smart_go = Some(super::smart::Go::Frame);
                }
            } else if let Some(w) = &mut node.window {
                let t = self.clip_time(r);
                busy = self.window_overlay(ui, &resp, rect, own, w, t);
            }
        }
        if let Some(img) = img {
            self.wipe_overlay(ui, &resp, img, !busy);
        }
        self.transport_ui(ui, false);
    }

    /// Curves, qualifier, window or smart mask of the selected node, as picked in the row above.
    fn node_tools(&mut self, ui: &mut egui::Ui, g: &mut Grade) {
        if self.color_tab != 0 {
            title(ui, ["", "Qualifier", "Window", "Smart Mask", "Key", "RGB Mixer"][self.color_tab.min(5)], |_| {});
            ui.add_space(6.0);
        }
        if self.color_tab != 1 && self.color_pick.is_some_and(Pick::qualifies) {
            self.color_pick = None;
        }
        match self.color_tab {
            1 => {
                egui::ScrollArea::vertical().show(ui, |ui| self.qualifier_ui(ui, g));
            }
            2 => {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    self.window_go = window_ui(ui, g, self.track_job.as_ref());
                });
            }
            3 => {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.toggle_value(&mut self.color_highlight, "Highlight").on_hover_text("Show the selection in the viewer, the rest in grey");
                        if ui.add_enabled(g.smart.is_some() && self.track_job.is_none(), egui::Button::new("Remove")).clicked() {
                            g.smart = None;
                        }
                    });
                    let Some(r) = self.look_clip() else { return };
                    let mut m = g.smart.clone().unwrap_or_default();
                    // The viewer may already have asked for a run this frame.
                    let go = self.smart_ui(ui, &mut m, r);
                    self.smart_go = self.smart_go.or(go);
                    crate::app::smart::edge_ui(ui, &mut m);
                    if g.smart.is_some() || m != Default::default() {
                        g.smart = Some(m);
                    }
                });
            }
            4 => {
                dial(ui, "Key Output Gain", &mut g.key_gain, 0.0..=2.0, false, 1.0).on_hover_text("0: the node does nothing. 1: all of it. Above 1 also strengthens the soft parts of its key");
                ui.checkbox(&mut g.key_invert, "Invert (work outside the qualifier, window and smart mask)");
            }
            5 => {
                egui::ScrollArea::vertical().show(ui, |ui| mixer_ui(ui, g));
            }
            _ => self.curves_panel(ui, g),
        }
    }

    fn qualifier_ui(&mut self, ui: &mut egui::Ui, g: &mut Grade) {
        ui.horizontal(|ui| {
            for (pick, name, tip) in [
                (Pick::Set, "Pick", "Click a colour in the viewer, or drag over several: this node then only changes those"),
                (Pick::Add, "+", "Click or drag over colours to add them to the selection"),
                (Pick::Subtract, "−", "Click or drag over colours to leave them out"),
                (Pick::Softer, "+ Soft", "Click or drag over colours the soft edge should reach"),
                (Pick::Harder, "− Soft", "Click or drag over colours the soft edge should stop short of"),
            ] {
                if ui.selectable_label(self.color_pick == Some(pick), name).on_hover_text(tip).clicked() {
                    self.color_pick = Some(pick).filter(|_| self.color_pick != Some(pick));
                }
            }
            ui.toggle_value(&mut self.color_highlight, "Highlight").on_hover_text("Show the selection in the viewer, the rest in grey");
            ui.toggle_value(&mut self.desk.matte, "B/W").on_hover_text("Highlight as white on black");
            if ui.add_enabled(g.qualifier.is_some(), egui::Button::new("Remove")).clicked() {
                g.qualifier = None;
            }
        });
        // Untouched, the full-range values change nothing, so only an edit adds a qualifier.
        let mut q = g.qualifier.clone().unwrap_or_default();
        dial(ui, "Hue", &mut q.hue, 0.0..=360.0, false, 0.0);
        dial(ui, "Hue Width", &mut q.width, 0.0..=360.0, false, 360.0);
        dial(ui, "Sat Low", &mut q.sat[0], 0.0..=1.0, false, 0.0);
        dial(ui, "Sat High", &mut q.sat[1], 0.0..=1.0, false, 1.0);
        dial(ui, "Luma Low", &mut q.lum[0], 0.0..=1.0, false, 0.0);
        dial(ui, "Luma High", &mut q.lum[1], 0.0..=1.0, false, 1.0);
        let mut softs = q.softness();
        for (v, name) in softs.iter_mut().zip(["Hue Soft", "Sat Soft", "Luma Soft"]) {
            dial(ui, name, v, 0.0..=0.5, false, 0.1);
        }
        if softs != q.softness() {
            q.softs = Some(softs);
        }
        ui.checkbox(&mut q.invert, "Invert (everything but these colours)");
        ui.separator();
        ui.strong("Matte Finesse");
        dial(ui, "Clean Black", &mut q.clean[0], 0.0..=1.0, false, 0.0).on_hover_text("Drop weakly selected spots");
        dial(ui, "Clean White", &mut q.clean[1], 0.0..=1.0, false, 0.0).on_hover_text("Fill weak spots inside the selection");
        dial(ui, "Blur Radius", &mut q.blur, 0.0..=200.0, false, 0.0);
        dial(ui, "In/Out Ratio", &mut q.ratio, -1.0..=1.0, false, 0.0).on_hover_text("Where the blurred edge lies: inside the selection, or outside it");
        if g.qualifier.is_some() || q != Qualifier::default() {
            g.qualifier = Some(q);
        }
    }

    /// Every clip in order; a click moves the playhead to it. On the Color page Ctrl or Shift picks more, and a
    /// middle click gives the picked clips that clip's grade.
    pub(super) fn clip_strip(&mut self, ui: &mut egui::Ui, current: Option<ClipRef>) {
        let fps = self.fps();
        let clips = self.strip_clips();
        let grading = self.page == super::Page::Color;
        // Middle-drag pans, as on the timeline: from where the strip was before the press. The scroll bar takes a
        // press over it for its own, so our offset also holds for two frames after the release.
        let id = ui.scope_id().with("strip");
        let mut area = egui::ScrollArea::horizontal();
        let (from, now) = ui.input(|i| (i.pointer.press_origin().filter(|_| i.pointer.middle_down()), i.pointer.latest_pos()));
        let (was, before, held, frames) = ui.data(|d| d.get_temp::<(Rect, f32, f32, u8)>(id)).unwrap_or((Rect::NOTHING, 0.0, 0.0, 0));
        let pan = match (from, now) {
            (Some(from), Some(now)) if was.contains(from) => Some(((before + from.x - now.x).max(0.0), 3)),
            _ => (frames > 0).then_some((held, frames)),
        };
        if let Some((x, n)) = pan {
            area = area.horizontal_scroll_offset(x);
            if n == 3 {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
            }
            ui.ctx().request_repaint();
        }
        let mut budget = 4; // pictures to make this frame
        let out = area.show(ui, |ui| {
            ui.horizontal(|ui| {
                if clips.is_empty() {
                    ui.weak("No clips on the timeline yet.");
                }
                for (n, r) in clips.into_iter().enumerate() {
                    let Some((start, media, graded)) = self.timeline.get(r).map(|c| (c.start, c.media, c.grade.is_some())) else { continue };
                    let (rect, resp) = ui.allocate_exact_size(STRIP_TILE, Sense::click());
                    let p = ui.painter();
                    let on = current == Some(r);
                    let grey = |v| Color32::from_gray(v);
                    // Number, start and track over the picture, the clip's name under it.
                    let small = egui::FontId::proportional(11.0);
                    let tag = Rect::from_min_size(rect.min + vec2(0.0, 3.0), vec2(22.0, 15.0));
                    p.rect_stroke(tag, 0.0, Stroke::new(1.0, grey(if on { 150 } else { 80 })), StrokeKind::Inside);
                    p.text(tag.center(), egui::Align2::CENTER_CENTER, format!("{:02}", n + 1), small.clone(), grey(if on { 245 } else { 170 }));
                    p.text(pos2(tag.right() + 8.0, tag.center().y), egui::Align2::LEFT_CENTER, fps.timecode(start), small.clone(), grey(if on { 240 } else { 150 }));
                    p.text(pos2(rect.right() - 4.0, tag.center().y), egui::Align2::RIGHT_CENTER, format!("V{}", r.track + 1), small.clone(), grey(135));
                    let thumb = Rect::from_min_max(pos2(rect.left(), tag.bottom() + 5.0), pos2(rect.right(), rect.bottom() - 19.0));
                    round_fill(p, thumb, 3.2, Color32::BLACK);
                    if let Some(t) = &self.strip_picture(ui.ctx(), r, &mut budget) {
                        paint_fit(p, t, thumb.shrink(1.0));
                    }
                    round_stroke(p, thumb, 3.2, if on { Stroke::new(2.0, ACCENT) } else { Stroke::new(1.0, grey(20)) }, StrokeKind::Inside);
                    let name = self.media.get(media).map_or(String::new(), |m| m.name.clone());
                    let version = self.timeline.get(r).and_then(|c| c.versions.get(c.version)).map(|v| v.name.clone());
                    let mut right = if graded { 12.0 } else { 0.0 };
                    if let Some(v) = version {
                        // At most half the tile, the clip's name gets the rest.
                        let v = p.layout_no_wrap(v, small.clone(), grey(if on { 230 } else { 150 }));
                        let w = v.size().x.min(rect.width() / 2.0);
                        let at = pos2(rect.right() - right - w, rect.bottom() - 9.0 - v.size().y / 2.0);
                        p.with_clip_rect(Rect::from_min_size(at, vec2(w, v.size().y))).galley(at, v, Color32::WHITE);
                        right += w + 6.0;
                    }
                    p.with_clip_rect(Rect::from_min_max(pos2(rect.left(), thumb.bottom()), rect.max - vec2(right, 0.0))).text(pos2(rect.left(), rect.bottom() - 9.0), egui::Align2::LEFT_CENTER, &name, small, grey(if on { 230 } else { 150 }));
                    if graded {
                        p.circle_filled(pos2(rect.right() - 5.0, rect.bottom() - 9.0), 3.0, ACCENT);
                    }
                    if grading && !on && self.desk.picked.contains(&r) {
                        round_stroke(p, thumb, 3.2, Stroke::new(2.0, Color32::from_rgb(110, 150, 215)), StrokeKind::Inside);
                    }
                    if resp.clicked() {
                        let m = if grading { ui.input(|i| i.modifiers) } else { Default::default() };
                        self.pick_strip(r, current, m);
                    }
                    if !grading {
                        resp.context_menu(|ui| self.comp_menu(ui, &[r]));
                        resp.on_hover_text(name);
                        continue;
                    }
                    let mut give = resp.middle_clicked();
                    resp.context_menu(|ui| {
                        if ui.button("Apply Grade").on_hover_text("Give this clip's grade to the picked clips, or to the one at the playhead").clicked() {
                            give = true;
                        }
                        if ui.button("Shot Match to This Clip").on_hover_text("Make the picked clips, or the one at the playhead, look like this one: they get a node called Match that you can change").clicked() {
                            self.desk.like = Some(super::grading::Like::Clip(r));
                        }
                        ui.menu_button("Local Versions", |ui| self.versions_menu(ui, r));
                    });
                    if give {
                        self.desk.give = Some((self.clip_file(r), self.grade_of(r)));
                    }
                    resp.on_hover_text(format!("{name}\nCtrl+click or Shift+click picks more clips · middle-click gives them this clip's grade"));
                }
            });
        });
        let x = out.state.clamped_offset().x;
        let next = match pan {
            Some((held, 3)) => (out.inner_rect, before, held, 2),
            Some((held, n)) => (out.inner_rect, held, held, n - 1),
            None => (out.inner_rect, x, x, 0),
        };
        ui.data_mut(|d| d.insert_temp(id, next));
    }

    /// The colour wheels between two rows of number boxes. `space`: what the node works in, by the nodes around it.
    fn wheels_ui(&mut self, ui: &mut egui::Ui, g: &mut Grade, space: Space) {
        if let Some(c) = &mut g.cst {
            title(ui, "Color Space Transform", |ui| {
                if tool_button(ui, "🔄", false, "Reset this node").clicked() {
                    *c = Cst::default();
                }
            });
            ui.add_space(6.0);
            egui::ScrollArea::vertical().show(ui, |ui| cst_ui(ui, c));
            return;
        }
        if self.desk.hdr {
            return hdr_ui(ui, g, &mut self.desk.zone, space);
        }
        title(ui, "Primaries", |ui| {
            if tool_button(ui, "🔄", false, "Reset this node").clicked() {
                g.reset_node(0);
            }
            ui.menu_button("…", |ui| {
                let mut on = g.s_curve == Some(true);
                if ui.checkbox(&mut on, "S-curve contrast").on_hover_text("Contrast above 1 bends towards black and white. Off: a straight line, which cuts them off").changed() {
                    g.s_curve = Some(on);
                }
            });
            if tool_button(ui, "autocolor", false, "Auto Color: balance this node from the picture (white, black and grey)").clicked() {
                self.desk.act = Some("auto_color");
            }
            for (pick, icon, tip) in [
                (Pick::White, "whitepoint", "White point: click something in the viewer that should be white"),
                (Pick::Black, "blackpoint", "Black point: click something in the viewer that should be black"),
                (Pick::Balance, "dropper", "White balance: click something in the viewer that should be grey"),
            ] {
                if tool_button(ui, icon, self.color_pick == Some(pick), tip).clicked() {
                    self.color_pick = Some(pick).filter(|_| self.color_pick != Some(pick));
                }
            }
            ui.weak(format!("Node {:02}", self.color_node + 1));
            let used = [g.log_shadow, g.log_mid, g.log_high] != [[0.0; 4]; 3];
            super::widgets::drop_menu(ui, if self.desk.log { "Log Wheels" } else { "Color Wheels" }, |ui| {
                for (log, name) in [(false, "Color Wheels"), (true, if used { "Log Wheels  •" } else { "Log Wheels" })] {
                    if ui.selectable_label(self.desk.log == log, name).on_hover_text(if log { "Shadow, Midtone and Highlight: each moves only its own part of the brightness" } else { "Lift, Gamma and Gain: each reaches over the whole brightness" }).clicked() {
                        self.desk.log = log;
                        ui.close();
                    }
                }
            });
        });
        let rgb = Color32::from_rgb;
        let (red, green, blue) = (rgb(215, 45, 45), rgb(45, 170, 60), rgb(55, 95, 220));
        let hues = [red, rgb(200, 170, 40), green, rgb(40, 170, 180), blue, rgb(190, 60, 190)];
        let grey = |v| Color32::from_gray(v);

        value_row(ui, vec![
            ("Temp", &mut g.temperature, -1.0..=1.0, (4000.0, 0.0), 0, 0.0, vec![blue, rgb(210, 140, 50)]),
            ("Tint", &mut g.tint, -1.0..=1.0, (100.0, 0.0), 1, 0.0, vec![green, rgb(200, 60, 190)]),
            ("Contrast", &mut g.contrast, 0.0..=2.0, (1.0, 0.0), 3, 1.0, vec![grey(10), grey(230)]),
            ("Pivot", &mut g.pivot, 0.0..=1.0, (1.0, 0.0), 3, 0.435, vec![grey(90)]),
            ("Mid/Detail", &mut g.detail, -1.0..=1.0, (100.0, 0.0), 1, 0.0, vec![grey(90), grey(200)]),
        ]);
        let (y, x) = (ui.cursor().top(), ui.clip_rect().x_range());
        ui.painter().hline(x, y, Stroke::new(1.0, LINE));

        // The wheels take the height left between the rows, up to a column's width.
        let col = ui.available_width() / 4.0;
        let size = (col - 14.0).min(ui.available_height() - 24.0 - 24.0 - 20.0 - 36.0 - 14.0).clamp(60.0, 150.0);
        let spare = (ui.available_height() - size - 24.0 - 24.0 - 20.0 - 36.0).max(0.0);
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.horizontal_top(|ui| {
            for (name, k, range, master) in if self.desk.log { LOG_WHEELS } else { WHEELS } {
                ui.vertical(|ui| {
                    ui.set_width(col);
                    let (row, _) = ui.allocate_exact_size(vec2(col, 24.0), Sense::hover());
                    ui.painter().text(row.center(), egui::Align2::CENTER_CENTER, name, egui::FontId::proportional(12.5), Color32::from_gray(225));
                    let mut luma = g.luma;
                    let v = wheel_mut(g, k);
                    let at = Rect::from_center_size(pos2((row.center().x + 38.0).min(row.right() - 13.0), row.center().y), vec2(26.0, 22.0));
                    if tool_button(&mut ui.new_child(egui::UiBuilder::new().max_rect(at)), "🔄", false, "Reset this wheel").clicked() {
                        *v = [0.0; 4];
                        luma.get_mut(k).into_iter().for_each(|l| *l = 0.0);
                    }
                    ui.add_space(spare * 0.3);
                    ui.vertical_centered(|ui| wheel(ui, name, v, range, master, size));
                    ui.add_space(spare * 0.35);
                    // Y R G B, each draggable, underlined in its colour: the master moves all four, Y alone is the
                    // brightness. Shown as the usual scales: gain rests at 1, offset at 25.
                    let scale = match k {
                        2 => (1.0, 1.0),
                        3 => (100.0, 25.0),
                        _ => (1.0, 0.0),
                    };
                    ui.horizontal(|ui| {
                        ui.add_space(6.0);
                        ui.spacing_mut().item_spacing.x = 2.0;
                        let w = (col - 12.0 - 6.0) / 4.0;
                        for (i, c) in [(3, grey(225)), (0, red), (1, green), (2, blue)] {
                            // Offset has no brightness of its own: its Y is the master.
                            let y = i == 3;
                            let (mut shown, lim) = match luma.get(k) {
                                Some(l) if y => (v[3] + l, 2.0 * master),
                                _ if y => (v[3], master),
                                _ => (v[3] + v[i], range + master),
                            };
                            if number(ui, w, &mut shown, -lim..=lim, scale, if k == 3 && w < 32.0 { 1 } else { 2 }, &[c]).changed() {
                                match luma.get_mut(k) {
                                    Some(l) if y => *l = shown - v[3],
                                    _ if y => v[3] = shown,
                                    _ => v[i] = shown - v[3],
                                }
                            }
                        }
                    });
                    ui.add_space(5.0);
                    ui.vertical_centered(|ui| jog_wheel(ui, name, &mut v[3], master, col - 14.0));
                    g.luma = luma;
                });
            }
        });
        let left = ui.available_height() - 32.0;
        ui.add_space(left.max(0.0));
        let y = ui.cursor().top();
        ui.painter().hline(ui.clip_rect().x_range(), y, Stroke::new(1.0, LINE));
        let [low, high] = g.log_range;
        let [lo, hi] = &mut g.log_range;
        let tones = if self.desk.log {
            [
                ("Low Range", lo, 0.05..=(high - 0.05).max(0.05), (1.0, 0.0), 3, LOG_RANGE[0], vec![grey(8), grey(120)]),
                ("High Range", hi, (low + 0.05).min(0.95)..=0.95, (1.0, 0.0), 3, LOG_RANGE[1], vec![grey(120), grey(235)]),
            ]
        } else {
            [("Shadows", &mut g.shadows, -1.0..=1.0, (100.0, 0.0), 1, 0.0, vec![grey(8)]), ("Highlights", &mut g.highlights, -1.0..=1.0, (100.0, 0.0), 1, 0.0, vec![grey(235)])]
        };
        let [dark, light] = tones;
        value_row(ui, vec![
            ("Color Boost", &mut g.boost, -1.0..=1.0, (100.0, 0.0), 1, 0.0, hues.to_vec()),
            dark,
            light,
            ("Saturation", &mut g.saturation, 0.0..=2.0, (50.0, 0.0), 1, 1.0, hues.to_vec()),
            ("Hue", &mut g.hue, -180.0..=180.0, (50.0 / 180.0, 50.0), 1, 0.0, hues.to_vec()),
        ]);
    }

    fn curves_panel(&mut self, ui: &mut egui::Ui, g: &mut Grade) {
        let kind = self.curve_kind;
        title(ui, "Curves", |ui| {
            if kind > 0 && tool_button(ui, "🔄", false, "Reset this curve").clicked() {
                g.hue_curves[kind - 1].clear();
            }
            if kind == 0 && tool_button(ui, "🔄", false, "Reset every curve and the soft clip").clicked() {
                g.curves = Default::default();
                (g.curve_mix, g.soft_clip) = ([1.0; 4], [0.0; 4]);
            }
            ui.weak("?").on_hover_text("Press anywhere to add a point there and keep dragging it\nDrag a point to move it · right-click or double-click a point removes it\nShift+click adds a point without changing the curve · hold Alt while dragging to put a point where it changes nothing\nHue curves: click or drag over the viewer to put three points round those colours, then drag the middle one");
            let names = || std::iter::once("Custom").chain(HUE_CURVES);
            super::widgets::drop_menu(ui, names().nth(kind).unwrap_or("Custom"), |ui| {
                for (i, name) in names().enumerate() {
                    let used = i > 0 && !g.hue_curves[i - 1].is_empty();
                    if ui.selectable_label(kind == i, format!("{name}{}", if used { "  •" } else { "" })).clicked() {
                        self.curve_kind = i;
                        ui.close();
                    }
                }
            });
        });
        ui.add_space(6.0);
        if kind > 0 {
            let pts = &mut g.hue_curves[kind - 1];
            let hues = kind <= 3;
            let size = (ui.available_size() - vec2(0.0, if hues { 26.0 } else { 0.0 })).max(vec2(100.0, 80.0));
            curves_ui(ui, pts, Color32::from_gray(235), size, &self.histogram.1, Some(kind - 1));
            if hues {
                // Three points for each of six ranges of hue.
                ui.horizontal(|ui| {
                    for (i, name) in ["Reds", "Yellows", "Greens", "Cyans", "Blues", "Magentas"].into_iter().enumerate() {
                        let x = i as f32 / 6.0;
                        let (r, resp) = ui.allocate_exact_size(vec2(26.0, 18.0), Sense::click());
                        let c = Color32::from(egui::ecolor::Hsva::new(x, 0.8, 0.75, 1.0));
                        round_fill(ui.painter(), r.shrink(2.0), 3.0, c.gamma_multiply(if resp.hovered() { 1.0 } else { 0.8 }));
                        if resp.on_hover_text(format!("{name}: put three points round them")).clicked() {
                            add_hue_points(kind - 1, pts, [x - 1.0 / 12.0, x + 1.0 / 12.0]);
                        }
                    }
                });
            }
            return;
        }
        let mut side = |ui: &mut egui::Ui, wide: bool| {
            ui.spacing_mut().item_spacing.y = 3.0;
            // Which channel is edited, and how strongly each curve applies.
            ui.horizontal(|ui| {
                // Without the word the row fits the narrowest column.
                if !wide || ui.available_width() > 185.0 {
                    ui.label("Edit");
                    ui.add_space(if wide { 14.0 } else { 0.0 });
                }
                for (i, l) in ["Y", "R", "G", "B"].into_iter().enumerate() {
                    let (r, resp) = ui.allocate_exact_size(vec2(18.0, 18.0), Sense::click());
                    let on = self.curve_channel == i;
                    round_fill(ui.painter(), r, 3.0, CHANNELS[i].gamma_multiply(if on { 1.0 } else { 0.38 }));
                    ui.painter().text(r.center(), egui::Align2::CENTER_CENTER, l, egui::FontId::proportional(11.0), if on { Color32::BLACK } else { Color32::from_gray(190) });
                    if !g.curves[i].is_empty() {
                        ui.painter().circle_filled(r.right_top(), 2.5, Color32::WHITE); // has points
                    }
                    if resp.on_hover_text(["Luminance (all channels)", "Red", "Green", "Blue"][i]).clicked() {
                        self.curve_channel = i;
                    }
                }
                if tool_button(ui, "🔄", false, "Reset this channel's curve").clicked() {
                    g.curves[self.curve_channel].clear();
                }
            });
            let slide = |ui: &mut egui::Ui, label: &str, v: &mut f32, default: f32, color: Color32| {
                ui.horizontal(|ui| {
                    if !label.is_empty() {
                        let (r, _) = ui.allocate_exact_size(vec2(56.0, 18.0), Sense::hover());
                        ui.painter().text(r.left_center(), egui::Align2::LEFT_CENTER, label, egui::FontId::proportional(11.5), Color32::from_gray(150));
                    }
                    let w = (ui.available_width() - 46.0 - ui.spacing().item_spacing.x).max(24.0);
                    thin_slider(ui, w, v, 0.0..=1.0, default, color);
                    number(ui, 32.0, v, 0.0..=1.0, (100.0, 0.0), 0, &[]);
                });
            };
            for i in 0..4 {
                slide(ui, "", &mut g.curve_mix[i], 1.0, CHANNELS[i]);
            }
            ui.separator();
            ui.horizontal(|ui| {
                ui.label("Soft Clip");
                if tool_button(ui, "🔄", false, "Reset the soft clip").clicked() {
                    g.soft_clip = [0.0; 4];
                }
            });
            for (label, v) in ["Low", "Low Soft", "High", "High Soft"].into_iter().zip(&mut g.soft_clip) {
                slide(ui, label, v, 0.0, Color32::from_gray(160));
            }
        };
        let w = ui.available_width();
        if w > 330.0 {
            egui::Panel::right("curve-side").exact_size((w * 0.32).clamp(164.0, 210.0)).frame(pane()).show_separator_line(false).show(ui, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| side(ui, true));
            });
        } else {
            egui::Panel::bottom("curve-under").exact_size(96.0).frame(bare()).show_separator_line(false).show(ui, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| side(ui, false));
            });
        }
        egui::CentralPanel::default().frame(bare()).show(ui, |ui| self.curve_canvas(ui, g));
    }

    fn curve_canvas(&mut self, ui: &mut egui::Ui, g: &mut Grade) {
        // The viewer's picture, as a histogram behind the curve.
        if let Some(f) = self.timeline_mon.frame.as_ref().filter(|_| self.histogram.0 != self.timeline_mon.frame_no) {
            let step = (f.rgba.len() / 4 / 60_000).max(1) * 4;
            let mut bins = [[0.0f32; 128]; 3];
            f.rgba.chunks_exact(4).step_by(step / 4).for_each(|p| (0..3).for_each(|c| bins[c][p[c] as usize / 2] += 1.0));
            // Crushed blacks and blown whites shouldn't flatten the rest.
            let top = bins.iter().flat_map(|b| &b[1..127]).fold(1.0f32, |a, &b| a.max(b));
            self.histogram = (self.timeline_mon.frame_no, bins.map(|b| b.map(|v| (v / top).min(1.0).sqrt() * 0.6)));
        }
        curves_ui(ui, &mut g.curves[self.curve_channel], CHANNELS[self.curve_channel], ui.available_size().max(vec2(100.0, 80.0)), &self.histogram.1, None);
    }

    fn scopes_ui(&mut self, ui: &mut egui::Ui) {
        title(ui, "Scopes", |ui| {
            let all = [(Scope::Parade, "Parade"), (Scope::Waveform, "Waveform"), (Scope::Vectorscope, "Vectorscope"), (Scope::Histogram, "Histogram")];
            let now = all.iter().find(|a| a.0 == self.scope).map_or("", |a| a.1);
            super::widgets::drop_menu(ui, now, |ui| {
                for (s, l) in all {
                    if ui.selectable_value(&mut self.scope, s, l).clicked() {
                        ui.close();
                    }
                }
            });
        });
        let rect = ui.available_rect_before_wrap();
        ui.painter().rect_filled(rect, 0.0, Color32::BLACK);
        let Some(f) = &self.timeline_mon.frame else {
            empty_state(ui, rect, "No picture", "Scopes show the frame in the viewer");
            return;
        };
        let key = (self.timeline_mon.frame_no, self.scope);
        if self.scope_tex.as_ref().is_none_or(|t| (t.1, t.2) != key) {
            let img = scope_image(&f.rgba, f.width, f.height, self.scope);
            match &mut self.scope_tex {
                Some((tex, ..)) => tex.set(img, TextureOptions::LINEAR),
                None => self.scope_tex = Some((ui.ctx().load_texture("scope", img, TextureOptions::LINEAR), 0, self.scope)),
            }
            if let Some(t) = &mut self.scope_tex {
                (t.1, t.2) = key;
            }
        }
        // Room for the scale at the left.
        let scale = self.scope == Scope::Waveform || self.scope == Scope::Parade;
        let inner = Rect::from_min_max(rect.min + vec2(if scale { 34.0 } else { 8.0 }, 8.0), rect.max - vec2(6.0, 10.0));
        let area = if self.scope == Scope::Vectorscope { Rect::from_center_size(inner.center(), egui::Vec2::splat(inner.width().min(inner.height()))) } else { inner };
        let p = ui.painter_at(rect);
        if let Some((tex, ..)) = &self.scope_tex {
            p.image(tex.id(), area, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        }
        match self.scope {
            Scope::Vectorscope => {
                let grid = Stroke::new(1.0, Color32::from_white_alpha(28));
                p.circle_stroke(area.center(), area.width() / 2.0, grid);
                p.circle_stroke(area.center(), area.width() / 4.0, grid);
                // Targets for the 75% primaries and secondaries.
                for (name, rgb) in [("R", [0.75, 0.0, 0.0]), ("Y", [0.75, 0.75, 0.0]), ("G", [0.0, 0.75, 0.0]), ("C", [0.0, 0.75, 0.75]), ("B", [0.0, 0.0, 0.75]), ("M", [0.75, 0.0, 0.75])] {
                    let [r, g, b]: [f32; 3] = rgb;
                    let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
                    let (cb, cr) = ((b - y) / 1.8556, (r - y) / 1.5748);
                    let at = area.center() + vec2(cb, -cr) * area.width();
                    p.rect_stroke(Rect::from_center_size(at, vec2(10.0, 10.0)), 0.0, Stroke::new(1.0, Color32::from_white_alpha(70)), StrokeKind::Middle);
                    p.text(at + vec2(9.0, -9.0), egui::Align2::LEFT_BOTTOM, name, egui::FontId::proportional(10.0), Color32::from_white_alpha(110));
                }
            }
            _ => {
                // 10-bit levels, as on a waveform monitor.
                let amber = Color32::from_rgb(150, 125, 45);
                for i in 0..=8 {
                    let y = area.bottom() - area.height() * i as f32 / 8.0;
                    p.hline(area.x_range(), y, Stroke::new(1.0, amber.gamma_multiply(0.45)));
                    if scale {
                        p.text(pos2(area.left() - 5.0, y), egui::Align2::RIGHT_CENTER, format!("{}", (i * 128).min(1023)), egui::FontId::proportional(10.0), Color32::from_rgb(190, 165, 80));
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lit(img: &ColorImage) -> Vec<(usize, usize)> {
        let w = img.size[0];
        img.pixels.iter().enumerate().filter(|(_, c)| **c != Color32::BLACK).map(|(i, _)| (i % w, i / w)).collect()
    }

    #[test]
    fn curve_points_go_where_you_press_and_stay_grabbed() {
        let mut pts = Vec::new();
        let i = add_point(&mut pts, [0.25, 0.6]);
        assert_eq!((i, pts.clone()), (1, vec![[0.0, 0.0], [0.25, 0.6], [1.0, 1.0]]), "the point lands where pressed, between the ends");
        let j = add_point(&mut pts, [0.75, 0.2]);
        assert_eq!(j, 2);
        move_point(&mut pts, j, [0.1, 0.5]); // can't jump over its left neighbour
        assert_eq!(pts[2], [0.26, 0.5]);
        assert_eq!(add_point(&mut pts, [0.255, 0.9]), 1, "a press right on top of a point grabs that point");
        remove_point(&mut pts, 2);
        remove_point(&mut pts, 1);
        assert!(pts.is_empty(), "back to the diagonal: untouched");
    }

    #[test]
    fn scopes_put_colours_where_they_belong() {
        let (w, h) = (64, 36);
        let gray: Vec<u8> = (0..w * h).flat_map(|_| [128, 128, 128, 255]).collect();
        // A mid-grey frame is one flat line half way up the waveform, and a dot in the vectorscope's centre.
        let wf = lit(&scope_image(&gray, w, h, Scope::Waveform));
        assert!(!wf.is_empty() && wf.iter().all(|&(_, y)| y == 255 - 128 || y == 255 - 127), "{:?}", &wf[..3]);
        assert_eq!(lit(&scope_image(&gray, w, h, Scope::Vectorscope)), vec![(128, 128)]);
        // Pure red sits up and to the left of centre (Cr high, Cb low) on the vectorscope.
        let red: Vec<u8> = (0..w * h).flat_map(|_| [255, 0, 0, 255]).collect();
        let v = lit(&scope_image(&red, w, h, Scope::Vectorscope));
        assert!(v.len() == 1 && v[0].0 < 128 && v[0].1 < 128, "{v:?}");
        // On the parade, red's red third is at the top, its green and blue thirds at the bottom.
        let pa = scope_image(&red, w, h, Scope::Parade);
        assert!(pa.pixels[0].r() > 0 && pa.pixels[255 * pa.size[0] + w].g() > 0);
    }
}
