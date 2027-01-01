//! Pieces shared by several pages: bins, media pool, transport bar, audio meters.

use eframe::egui::{self, Align, Align2, Color32, FontId, Layout, Rect, RichText, Sense, Stroke, StrokeKind, pos2, vec2};

use super::{ACCENT, App, Dialog, DragFiles, DragMedia, DragTimeline, Page, Sort};
use crate::decode::is_made;
use crate::project::{Rule, SmartBin, Test};
use crate::monitor::{Fps, Monitor, paint_fit};

/// Panels, the strips along their tops, and the bars above and below the page.
pub const PANEL: Color32 = Color32::from_rgb(40, 40, 46);
pub const STRIP: Color32 = Color32::from_rgb(33, 32, 37);
pub const BAR: Color32 = Color32::from_rgb(22, 23, 26);
/// Number boxes, drop-downs and other fields.
pub const FIELD: Color32 = Color32::from_rgb(25, 25, 28);
pub const LINE: Color32 = Color32::from_rgb(16, 16, 19);
/// Height of a panel's title strip.
pub const STRIP_H: f32 = 28.0;

/// A clip or timeline in the media pool: picture over name.
const TILE: egui::Vec2 = vec2(114.0, 86.0);

fn tile_picture(tile: Rect) -> Rect {
    Rect::from_min_size(tile.min + vec2(4.0, 4.0), vec2(106.0, 60.0))
}

/// The name under a tile's picture, cut short with dots.
fn tile_name(p: &egui::Painter, tile: Rect, name: &str, on: bool) {
    let font = FontId::proportional(11.0);
    let c = Color32::from_gray(if on { 235 } else { 160 });
    let mut job = egui::text::LayoutJob::simple_singleline(name.into(), font, c);
    job.wrap = egui::text::TextWrapping::truncate_at_width(tile.width() - 8.0);
    let g = p.layout_job(job);
    p.galley(pos2(tile.center().x - g.size().x / 2.0, tile.bottom() - 19.0), g, c);
}

/// A panel whose content sits a little in from its sides, under a `strip`.
pub fn pane() -> egui::Frame {
    egui::Frame::new().fill(PANEL).inner_margin(egui::Margin { left: 8, right: 8, top: 0, bottom: 4 })
}

/// A panel that only holds other panels.
pub fn bare() -> egui::Frame {
    egui::Frame::new().fill(PANEL)
}

/// A section's heading in an inspector, with a button that resets it. True when pressed.
pub fn section_head(ui: &mut egui::Ui, name: &str, tip: &str) -> bool {
    ui.add_space(4.0);
    let y = ui.cursor().top();
    ui.painter().hline(ui.clip_rect().x_range(), y, Stroke::new(1.0, Color32::from_gray(26)));
    ui.add_space(3.0);
    ui.horizontal(|ui| {
        ui.label(RichText::new(name).size(12.5).color(Color32::from_gray(232)));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| tool_button(ui, "🔄", false, tip).clicked()).inner
    })
    .inner
}

/// The strip along a `pane`'s top (or under another strip), from side to side.
pub fn strip<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), STRIP_H), Sense::hover());
    let gap = ui.spacing().item_spacing.y;
    let bar = Rect::from_x_y_ranges(row.left() - 8.0..=row.right() + 8.0, row.y_range());
    ui.painter().rect_filled(bar, 0.0, STRIP);
    ui.painter().hline(bar.x_range(), bar.bottom(), Stroke::new(1.0, LINE));
    ui.add_space(1.0 - gap); // strips stack without a gap
    add(&mut ui.new_child(egui::UiBuilder::new().max_rect(row).layout(Layout::left_to_right(Align::Center))))
}

/// A title strip: the name on the left, buttons from the right.
pub fn title<R>(ui: &mut egui::Ui, name: &str, right: impl FnOnce(&mut egui::Ui) -> R) -> R {
    strip(ui, |ui| {
        ui.add(egui::Label::new(RichText::new(name).strong()).truncate().selectable(false));
        ui.with_layout(Layout::right_to_left(Align::Center), right).inner
    })
}

/// A thin upright line between groups of buttons.
pub fn split_line(ui: &mut egui::Ui) {
    let (r, _) = ui.allocate_exact_size(vec2(9.0, 18.0), Sense::hover());
    ui.painter().vline(r.center().x, r.y_range(), Stroke::new(1.0, Color32::from_gray(62)));
}

/// A button in the top bar that shows or hides a panel: icon and name, bright while the panel is open.
pub fn panel_toggle(ui: &mut egui::Ui, icon: &str, label: &str, on: bool) -> bool {
    let font = FontId::proportional(12.5);
    let w = ui.painter().layout_no_wrap(label.into(), font.clone(), Color32::WHITE).size().x;
    let (r, resp) = ui.allocate_exact_size(vec2(w + 38.0, 26.0), Sense::click());
    let fade = hover_fade(ui, &resp, Color32::from_gray(125), Color32::from_gray(200));
    let c = if on { Color32::from_gray(238) } else { fade };
    paint_icon(ui.painter(), icon, pos2(r.left() + 14.0, r.center().y), 7.0, c);
    ui.painter().text(pos2(r.left() + 28.0, r.center().y), Align2::LEFT_CENTER, label, font, c);
    ui.painter().vline(r.right() + 2.0, r.shrink(4.0).y_range(), Stroke::new(1.0, Color32::from_gray(48)));
    resp.clicked()
}

/// A colour that fades from `rest` to `hot` while the pointer is over `resp`.
pub fn hover_fade(ui: &egui::Ui, resp: &egui::Response, rest: Color32, hot: Color32) -> Color32 {
    rest.lerp_to_gamma(hot, ui.ctx().animate_bool(resp.id.with("hover"), resp.hovered()))
}

/// A small toolbar icon button, white while `on`. Known symbols are drawn as grey vector icons
/// (`paint_icon`); anything else is shown as text.
pub fn tool_button(ui: &mut egui::Ui, icon: &str, on: bool, tip: &str) -> egui::Response {
    icon_button(ui, icon, on, Color32::from_gray(245), tip)
}

/// The same for the mode the mouse is in: in the accent colour while `on`.
pub fn mode_button(ui: &mut egui::Ui, icon: &str, on: bool, tip: &str) -> egui::Response {
    icon_button(ui, icon, on, ACCENT, tip)
}

fn icon_button(ui: &mut egui::Ui, icon: &str, on: bool, lit: Color32, tip: &str) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(26.0, 22.0), Sense::click());
    let p = ui.painter();
    let back = hover_fade(ui, &resp, Color32::TRANSPARENT, Color32::from_gray(58));
    if back != Color32::TRANSPARENT {
        round_fill(p, rect, 4.8, back);
    }
    let fade = hover_fade(ui, &resp, Color32::from_gray(if ui.is_enabled() { 140 } else { 75 }), Color32::from_gray(225));
    let color = if on { lit } else { fade };
    if !paint_icon(p, icon, rect.center(), 6.5, color) {
        p.text(rect.center(), Align2::CENTER_CENTER, icon, FontId::proportional(14.0), color);
    }
    resp.on_hover_text(tip)
}

/// How big a viewer shows its picture (`width` pixels wide), and the menu to change that.
pub fn zoom_menu(ui: &mut egui::Ui, mon: &mut Monitor, width: Option<u32>, prefs: &mut super::settings::Prefs) {
    mon.full = width.unwrap_or(0);
    let now = width.and_then(|w| mon.scale(w)).map_or("Fit".into(), |k| format!("{:.0}%", k * 100.0));
    drop_menu(ui, &now, |ui| {
        ui.radio_value(&mut mon.zoom, None, "Fit");
        for k in [0.25, 0.5, 1.0, 2.0, 4.0] {
            ui.radio_value(&mut mon.zoom, Some(k), format!("{:.0}%", k * 100.0));
        }
        ui.separator();
        ui.menu_button("Playback Resolution", |ui| resolutions(ui, &mut prefs.playback));
        ui.checkbox(&mut prefs.safe_areas, "Safe Areas").on_hover_text("Frames for action (93 %) and titles (90 %) in every viewer; never rendered");
    })
    .on_hover_text("How big the picture is shown. The wheel zooms at the pointer, a middle-drag moves the picture");
}

pub const RESOLUTIONS: [(usize, &str); 4] = [(1, "Full"), (2, "Half"), (3, "Third"), (4, "Quarter")];
pub const RESOLUTION_TIP: &str = "How big the pictures are that viewers play. Smaller ones play smoother and take less memory. Once you stop, the picture shows in full. Renders always have the full size.";

/// The playback resolutions, in a menu.
pub fn resolutions(ui: &mut egui::Ui, n: &mut usize) {
    for (v, name) in RESOLUTIONS {
        ui.radio_value(n, v, name).on_hover_text(RESOLUTION_TIP);
    }
}

/// Text that opens a menu, with a small arrow after it.
pub fn drop_menu(ui: &mut egui::Ui, text: &str, add: impl FnOnce(&mut egui::Ui)) -> egui::Response {
    ui.scope(|ui| {
        let w = &mut ui.style_mut().visuals.widgets;
        (w.inactive.bg_stroke, w.inactive.weak_bg_fill) = (Stroke::NONE, Color32::TRANSPARENT);
        ui.menu_button(RichText::new(format!("{text}  ▾")).strong(), add).response
    })
    .inner
}

/// A number box in display units (`v * k + add`), underlined in `line`. Drag it or type into it.
#[allow(clippy::too_many_arguments)]
pub fn number(ui: &mut egui::Ui, w: f32, v: &mut f32, range: std::ops::RangeInclusive<f32>, (k, add): (f32, f32), decimals: usize, line: &[Color32]) -> egui::Response {
    let (lo, hi) = (range.start() * k + add, range.end() * k + add);
    let resp = ui
        .scope(|ui| {
            ui.style_mut().text_styles.insert(egui::TextStyle::Button, FontId::proportional(11.5));
            ui.spacing_mut().button_padding.x = 1.0;
            let mut shown = *v * k + add;
            let resp = ui.add_sized([w, 18.0], egui::DragValue::new(&mut shown).range(lo..=hi).speed((hi - lo) / 800.0).fixed_decimals(decimals));
            if resp.changed() {
                *v = (shown - add) / k;
            }
            resp
        })
        .inner;
    let y = resp.rect.bottom() + 2.0;
    let part = resp.rect.width() / line.len().max(1) as f32;
    for (i, c) in line.iter().enumerate() {
        let x = resp.rect.left() + i as f32 * part;
        ui.painter().hline(x..=x + part, y, Stroke::new(1.6, *c));
    }
    resp
}

/// A thin track with a round knob, in `color`, for `v` in `range`. Double-click sets `default`.
pub fn thin_slider(ui: &mut egui::Ui, w: f32, v: &mut f32, range: std::ops::RangeInclusive<f32>, default: f32, color: Color32) -> egui::Response {
    let (r, mut resp) = ui.allocate_exact_size(vec2(w, 20.0), Sense::click_and_drag());
    let (lo, hi, x0, x1) = (*range.start(), *range.end(), r.left() + 6.0, r.right() - 6.0);
    if (resp.dragged() || resp.clicked())
        && let Some(p) = resp.interact_pointer_pos()
    {
        *v = dial_value((p.x - x0) / (x1 - x0), lo, hi, false);
        resp.mark_changed();
    }
    if resp.double_clicked() {
        *v = default;
        resp.mark_changed();
    }
    ui.painter().hline(x0..=x1, r.center().y, Stroke::new(1.0, Color32::from_gray(12)));
    ui.painter().circle_filled(pos2(x0 + dial_pos(*v, lo, hi, false) * (x1 - x0), r.center().y), 5.5, color);
    resp
}

/// Draw `name` (the symbol a button used to show) in a box `2s` wide around `c`. False if unknown.
pub fn paint_icon(p: &egui::Painter, name: &str, c: egui::Pos2, s: f32, col: Color32) -> bool {
    use egui::Shape;
    let at = |x: f32, y: f32| c + vec2(x * s, y * s);
    let tri = |pts: [(f32, f32); 3]| Shape::convex_polygon(pts.iter().map(|&(x, y)| at(x, y)).collect(), col, Stroke::NONE);
    let bar = |x0: f32, y0: f32, x1: f32, y1: f32| Shape::rect_filled(Rect::from_two_pos(at(x0, y0), at(x1, y1)), 0.0, col);
    let line = |pts: &[(f32, f32)], w: f32| Shape::line(pts.iter().map(|&(x, y)| at(x, y)).collect(), Stroke::new(w, col));
    let boxed = |x0: f32, y0: f32, x1: f32, y1: f32| Shape::rect_stroke(Rect::from_min_max(at(x0, y0), at(x1, y1)), 0.0, Stroke::new(1.3, col), StrokeKind::Middle);
    let arc = |r: f32, a0: f32, a1: f32| (0..=20).map(|i| a0 + (a1 - a0) * i as f32 / 20.0).map(|a: f32| (r * a.to_radians().cos(), r * a.to_radians().sin())).collect::<Vec<_>>();
    let shapes: Vec<Shape> = match name {
        "▶" => vec![tri([(-0.7, -0.9), (-0.7, 0.9), (0.9, 0.0)])],
        "⏸" => vec![bar(-0.7, -0.85, -0.2, 0.85), bar(0.2, -0.85, 0.7, 0.85)],
        "⏹" => vec![bar(-0.7, -0.7, 0.7, 0.7)],
        "⏮" => vec![bar(-0.9, -0.8, -0.6, 0.8), tri([(0.8, -0.8), (0.8, 0.8), (-0.6, 0.0)])],
        "⏭" => vec![bar(0.6, -0.8, 0.9, 0.8), tri([(-0.8, -0.8), (-0.8, 0.8), (0.6, 0.0)])],
        "⏪" => vec![tri([(0.0, -0.7), (0.0, 0.7), (-1.0, 0.0)]), tri([(1.0, -0.7), (1.0, 0.7), (0.0, 0.0)])],
        "⏩" => vec![tri([(0.0, -0.7), (0.0, 0.7), (1.0, 0.0)]), tri([(-1.0, -0.7), (-1.0, 0.7), (0.0, 0.0)])],
        "🔁" | "🔄" => {
            let a = arc(0.8, -60.0, 230.0);
            let tip = at(a[0].0, a[0].1);
            vec![line(&a, 1.6), Shape::convex_polygon(vec![tip + vec2(-0.45, -0.5) * s, tip + vec2(0.5, -0.05) * s, tip + vec2(-0.25, 0.5) * s], col, Stroke::NONE)]
        }
        "🔊" | "🔇" => {
            let mut v = vec![
                bar(-0.95, -0.35, -0.55, 0.35),
                Shape::convex_polygon(vec![at(-0.6, -0.35), at(0.0, -0.85), at(0.0, 0.85), at(-0.6, 0.35)], col, Stroke::NONE),
            ];
            if name == "🔊" {
                v.push(line(&arc(0.45, -45.0, 45.0).iter().map(|&(x, y)| (x + 0.1, y)).collect::<Vec<_>>(), 1.3));
                v.push(line(&arc(0.85, -45.0, 45.0).iter().map(|&(x, y)| (x + 0.1, y)).collect::<Vec<_>>(), 1.3));
            } else {
                v.push(line(&[(0.3, -0.4), (1.0, 0.4)], 1.4));
                v.push(line(&[(0.3, 0.4), (1.0, -0.4)], 1.4));
            }
            v
        }
        "↖" => vec![Shape::convex_polygon(vec![at(-0.6, -1.0), at(0.6, 0.25), at(0.0, 0.25), at(-0.6, 0.85)], col, Stroke::NONE), line(&[(-0.05, 0.2), (0.35, 1.0)], 1.6)],
        "✂" => vec![
            Shape::convex_polygon(vec![at(-0.25, -1.0), at(0.25, -1.0), at(0.25, 0.3), at(0.0, 0.6), at(-0.25, 0.3)], col, Stroke::NONE),
            line(&[(-0.9, 0.9), (0.9, 0.9)], 1.4),
        ],
        // Trim: two clip edges with arrows either side of the cut.
        "trim" => vec![bar(-0.12, -0.9, 0.12, 0.9), tri([(-1.0, 0.0), (-0.4, -0.5), (-0.4, 0.5)]), tri([(1.0, 0.0), (0.4, -0.5), (0.4, 0.5)])],
        "🧲" => vec![line(&arc(0.6, 0.0, 180.0).iter().map(|&(x, y)| (x, y + 0.1)).collect::<Vec<_>>(), 3.0), bar(-0.85, -0.9, -0.35, 0.1), bar(0.35, -0.9, 0.85, 0.1)],
        "📋" => (0..3).map(|i| bar(-0.9, -0.75 + i as f32 * 0.6, 0.9, -0.45 + i as f32 * 0.6)).collect(),
        "▦" => [(-0.9, -0.9), (0.1, -0.9), (-0.9, 0.1), (0.1, 0.1)].iter().map(|&(x, y)| bar(x, y, x + 0.8, y + 0.8)).collect(),
        "ℹ" => vec![Shape::circle_stroke(c, s * 0.95, Stroke::new(1.3, col)), bar(-0.1, -0.15, 0.1, 0.6), Shape::circle_filled(at(0.0, -0.45), s * 0.13, col)],
        "⬇" => vec![bar(-0.2, -0.95, 0.2, 0.1), tri([(-0.7, 0.0), (0.7, 0.0), (0.0, 0.75)]), bar(-0.9, 0.8, 0.9, 1.0)],
        "-" => vec![bar(-0.8, -0.1, 0.8, 0.1)],
        "◀" => vec![tri([(0.7, -0.9), (0.7, 0.9), (-0.9, 0.0)])],
        "…" => [-0.7, 0.0, 0.7].map(|x| Shape::circle_filled(at(x, 0.0), 1.4, col)).to_vec(),
        // Panels and pages: a drawer of pictures, sparkle, sliders, drive, bars, label, boxes on a wire, clip bars.
        "pool" => vec![boxed(-1.0, -0.8, 0.6, 0.35), line(&[(-0.6, 0.75), (1.0, 0.75), (1.0, -0.4)], 1.3), tri([(-0.7, 0.1), (0.3, 0.1), (-0.1, -0.45)])],
        "fx" => vec![Shape::convex_polygon(vec![at(-0.2, -1.0), at(0.02, -0.02), at(-0.2, 0.96), at(-0.42, -0.02)], col, Stroke::NONE), Shape::convex_polygon(vec![at(-1.0, 0.0), at(-0.2, -0.2), at(0.6, 0.0), at(-0.2, 0.2)], col, Stroke::NONE), Shape::circle_filled(at(0.75, -0.7), s * 0.2, col)],
        "inspector" => [(-0.65, 0.4), (0.0, -0.4), (0.65, 0.1)].iter().flat_map(|&(y, x)| [line(&[(-1.0, y), (1.0, y)], 1.2), Shape::circle_filled(at(x, y), s * 0.24, col)]).collect(),
        "storage" => vec![boxed(-1.0, -0.2, 1.0, 0.7), line(&[(-0.8, -0.2), (-0.5, -0.8), (0.5, -0.8), (0.8, -0.2)], 1.3), Shape::circle_filled(at(0.6, 0.25), s * 0.16, col)],
        "sound" => [(-0.9, 0.35), (-0.45, 0.9), (0.0, 0.55), (0.45, 1.0), (0.9, 0.4)].iter().map(|&(x, h)| line(&[(x, -h), (x, h)], 1.6)).collect(),
        "tag" => vec![line(&[(-0.9, -0.9), (0.0, -0.9), (0.95, 0.05), (0.05, 0.95), (-0.9, 0.0), (-0.9, -0.9)], 1.3), Shape::circle_filled(at(-0.45, -0.45), s * 0.18, col)],
        "nodes" => vec![boxed(-1.0, -0.8, -0.2, -0.1), boxed(0.2, 0.1, 1.0, 0.8), line(&[(-0.2, -0.45), (0.05, -0.45), (0.05, 0.45), (0.2, 0.45)], 1.3)],
        "timeline" => vec![bar(-1.0, -0.8, 0.2, -0.4), bar(-0.4, -0.2, 1.0, 0.2), bar(-0.9, 0.4, 0.5, 0.8)],
        "clips" => vec![boxed(-1.0, -0.65, 1.0, 0.65), line(&[(-0.5, -0.65), (-0.5, 0.65)], 1.2), line(&[(0.5, -0.65), (0.5, 0.65)], 1.2)],
        "keys" => [(-0.55, 0.5), (0.45, 0.8)].iter().map(|&(x, r)| line(&[(x, -r), (x + r * 0.7, 0.0), (x, r), (x - r * 0.7, 0.0), (x, -r)], 1.3)).collect(),
        "spline" => vec![line(&(0..=16).map(|i| i as f32 / 8.0 - 1.0).map(|x| (x, -0.7 * (x * 1.7).sin())).collect::<Vec<_>>(), 1.5), Shape::circle_filled(at(-1.0, 0.7), 1.8, col), Shape::circle_filled(at(1.0, -0.7), 1.8, col)],
        "render" => vec![line(&[(0.2, -0.9), (-0.9, -0.9), (-0.9, 0.9), (0.9, 0.9), (0.9, 0.2)], 1.3), line(&[(-0.2, 0.2), (0.9, -0.9)], 1.5), line(&[(0.35, -0.9), (0.9, -0.9), (0.9, -0.35)], 1.5)],
        "queue" => vec![bar(-1.0, -0.75, 0.3, -0.5), bar(-1.0, -0.12, 0.3, 0.12), bar(-1.0, 0.5, 0.0, 0.75), tri([(0.45, -0.1), (0.45, 0.9), (1.1, 0.4)])],
        "gallery" => vec![boxed(-1.0, -0.8, 1.0, 0.8), tri([(-0.8, 0.55), (0.4, 0.55), (-0.2, -0.25)]), Shape::circle_filled(at(0.5, -0.3), s * 0.2, col)],
        "lut" | "cube" => vec![line(&[(0.0, -1.0), (0.9, -0.5), (0.9, 0.5), (0.0, 1.0), (-0.9, 0.5), (-0.9, -0.5), (0.0, -1.0)], 1.3), line(&[(-0.9, -0.5), (0.0, 0.0), (0.9, -0.5)], 1.2), line(&[(0.0, 0.0), (0.0, 1.0)], 1.2)],
        "mixer" => [(-0.7, 0.3), (0.0, -0.4), (0.7, 0.05)].iter().flat_map(|&(x, y)| [line(&[(x, -0.95), (x, 0.95)], 1.2), bar(x - 0.26, y - 0.2, x + 0.26, y + 0.2)]).collect(),
        "home" => vec![line(&[(-1.0, 0.0), (0.0, -0.9), (1.0, 0.0)], 1.5), line(&[(-0.65, -0.2), (-0.65, 0.85), (0.65, 0.85), (0.65, -0.2)], 1.4)],
        "wheel" => vec![Shape::circle_stroke(c, s * 0.95, Stroke::new(1.4, col)), Shape::circle_filled(c, s * 0.25, col)],
        "hdr" => vec![Shape::circle_stroke(at(-0.15, -0.25), s * 0.85, Stroke::new(1.4, col)), Shape::circle_filled(at(-0.15, -0.25), s * 0.25, col), line(&[(0.35, 1.0), (1.15, 1.0)], 1.6), line(&[(0.75, 0.6), (0.75, 1.4)], 1.6)],
        "colour" => [(-90.0f32, 0.62), (30.0, 0.62), (150.0, 0.62)].iter().map(|&(a, r)| Shape::circle_stroke(at(r * a.to_radians().cos() * 0.75, r * a.to_radians().sin() * 0.75), s * 0.5, Stroke::new(1.4, col))).collect(),
        // Color page tools: curve, dropper, window, person, scope trace.
        "curve" => vec![boxed(-0.95, -0.95, 0.95, 0.95), line(&(0..=12).map(|i| i as f32 / 6.0 - 1.0).map(|x| (x * 0.85, -0.8 * (x * 1.2).tanh())).collect::<Vec<_>>(), 1.5)],
        "dropper" => vec![line(&[(-0.9, 0.9), (0.2, -0.2)], 1.8), line(&[(-0.2, -0.6), (0.6, 0.2)], 1.6), line(&[(0.3, -0.3), (0.8, -0.8)], 3.2)],
        "window" => vec![Shape::circle_stroke(c, s * 0.7, Stroke::new(1.4, col)), Shape::circle_filled(at(-0.7, 0.0), 1.8, col), Shape::circle_filled(at(0.7, 0.0), 1.8, col), Shape::circle_filled(at(0.0, -0.7), 1.8, col), Shape::circle_filled(at(0.0, 0.7), 1.8, col)],
        "person" => vec![Shape::circle_filled(at(0.0, -0.5), s * 0.38, col), Shape::convex_polygon(arc(0.8, 180.0, 360.0).iter().map(|&(x, y)| at(x, y + 0.9)).collect(), col, Stroke::NONE)],
        "key" => vec![Shape::circle_stroke(at(-0.5, 0.0), s * 0.42, Stroke::new(1.6, col)), line(&[(-0.08, 0.0), (1.0, 0.0)], 1.6), line(&[(0.55, 0.0), (0.55, 0.5)], 1.6), line(&[(0.92, 0.0), (0.92, 0.5)], 1.6)],
        "scope" => vec![line(&[(-1.0, 0.8), (-0.65, -0.2), (-0.35, 0.35), (0.0, -0.9), (0.3, 0.2), (0.6, -0.4), (1.0, 0.8)], 1.4)],
        "bypass" => vec![Shape::circle_stroke(c, s * 0.8, Stroke::new(1.3, col)), line(&[(-0.75, 0.75), (0.75, -0.75)], 1.4)],
        "glow" => vec![Shape::circle_filled(c, s * 0.4, col), Shape::circle_stroke(c, s * 0.85, Stroke::new(1.2, col))],
        "blackpoint" => vec![Shape::circle_stroke(c, s * 0.75, Stroke::new(1.3, col)), Shape::circle_filled(c, s * 0.45, Color32::BLACK)],
        "whitepoint" => vec![Shape::circle_stroke(c, s * 0.75, Stroke::new(1.3, col)), Shape::circle_filled(c, s * 0.45, Color32::WHITE)],
        "autocolor" => vec![Shape::circle_stroke(c, s * 0.95, Stroke::new(1.3, col)), line(&[(-0.42, 0.5), (0.0, -0.55), (0.42, 0.5)], 1.4), line(&[(-0.25, 0.15), (0.25, 0.15)], 1.2)],
        "wipe" => vec![boxed(-1.0, -0.7, 1.0, 0.7), Shape::rect_filled(Rect::from_min_max(at(-1.0, -0.7), at(0.0, 0.7)), 0.0, col.gamma_multiply(0.6)), line(&[(0.0, -1.0), (0.0, 1.0)], 1.3)],
        "still" => vec![boxed(-1.0, -0.6, 1.0, 0.8), Shape::circle_stroke(at(0.0, 0.1), s * 0.38, Stroke::new(1.3, col)), bar(-0.35, -0.85, 0.35, -0.6)],
        // Tracks.
        "lock" | "unlock" => vec![bar(-0.7, -0.1, 0.7, 0.85), line(&arc(0.45, 180.0, 360.0).iter().map(|&(x, y)| (x + if name == "unlock" { 0.45 } else { 0.0 }, y - 0.15)).collect::<Vec<_>>(), 1.4)],
        "eye" | "eyeoff" => {
            let half = |sign: f32| (0..=12).map(|i| i as f32 / 6.0 - 1.0).map(|x| (x, sign * 0.6 * (1.0 - x * x))).collect::<Vec<_>>();
            let mut v = vec![line(&half(1.0), 1.3), line(&half(-1.0), 1.3), Shape::circle_filled(c, s * 0.28, col)];
            if name == "eyeoff" {
                v.push(line(&[(-0.8, 0.8), (0.8, -0.8)], 1.5));
            }
            v
        }
        // Auto Select: arrows out of a bar, both ways.
        "auto" => vec![bar(-0.3, -0.45, 0.3, 0.45), line(&[(-0.6, -0.55), (-1.05, 0.0), (-0.6, 0.55)], 1.4), line(&[(0.6, -0.55), (1.05, 0.0), (0.6, 0.55)], 1.4)],
        "link" => vec![line(&arc(0.42, 90.0, 270.0).iter().map(|&(x, y)| (x - 0.4, y)).collect::<Vec<_>>(), 1.5), line(&arc(0.42, -90.0, 90.0).iter().map(|&(x, y)| (x + 0.4, y)).collect::<Vec<_>>(), 1.5), line(&[(-0.45, 0.0), (0.45, 0.0)], 1.5)],
        // Source edits: push apart, lay over, put at the end.
        "insert" => vec![bar(-1.0, 0.1, -0.35, 0.75), bar(0.35, 0.1, 1.0, 0.75), tri([(-0.4, -0.4), (0.4, -0.4), (0.0, 0.3)]), bar(-0.12, -1.0, 0.12, -0.4)],
        "overwrite" => vec![boxed(-1.0, 0.1, 1.0, 0.8), tri([(-0.4, -0.5), (0.4, -0.5), (0.0, 0.1)]), bar(-0.12, -1.0, 0.12, -0.5)],
        "append" => vec![bar(-1.0, 0.0, 0.1, 0.7), line(&[(0.35, 0.35), (1.0, 0.35)], 1.4), line(&[(0.7, 0.05), (1.0, 0.35), (0.7, 0.65)], 1.4)],
        "replace" => vec![boxed(-1.0, 0.1, 1.0, 0.8), line(&[(-0.75, -0.25), (-0.75, -0.65), (0.6, -0.65)], 1.4), line(&[(0.3, -0.95), (0.65, -0.65), (0.3, -0.35)], 1.4)],
        "on_top" => vec![bar(-1.0, 0.2, 1.0, 0.8), boxed(-0.55, -0.75, 0.55, -0.15)],
        "marker" => vec![Shape::convex_polygon(vec![at(-0.55, -0.85), at(0.55, -0.85), at(0.55, 0.3), at(0.0, 0.9), at(-0.55, 0.3)], col, Stroke::NONE)],
        "fit" => vec![line(&[(-1.0, -0.8), (-1.0, 0.8)], 1.4), line(&[(1.0, -0.8), (1.0, 0.8)], 1.4), line(&[(-0.7, 0.0), (0.7, 0.0)], 1.3), line(&[(-0.4, -0.3), (-0.7, 0.0), (-0.4, 0.3)], 1.3), line(&[(0.4, -0.3), (0.7, 0.0), (0.4, 0.3)], 1.3)],
        "cinema" => [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)].iter().map(|&(x, y)| line(&[(x * 0.3, y * 0.8), (x, y * 0.8), (x, y * 0.25)], 1.4)).collect(),
        // Spline panel: zoom both ways, a magnifier, keys in a frame, how a key goes on, picking and adding keys.
        "wide" | "tall" => {
            let turn = |(x, y): (f32, f32)| if name == "wide" { (x, y) } else { (y, x) };
            [-1.0, 1.0].map(|s: f32| line(&[(s * 0.45, -0.5), (s * 0.95, 0.0), (s * 0.45, 0.5)].map(turn), 1.4)).into_iter().chain([Shape::circle_filled(c, 1.0, col)]).collect()
        }
        "lens" => vec![Shape::circle_stroke(at(-0.15, -0.15), s * 0.7, Stroke::new(1.3, col)), line(&[(0.35, 0.35), (1.0, 1.0)], 1.6), line(&[(-0.5, -0.15), (0.2, -0.15)], 1.2), line(&[(-0.15, -0.5), (-0.15, 0.2)], 1.2)],
        "fit_keys" => vec![boxed(-0.95, -0.95, 0.95, 0.95), line(&[(-0.5, 0.45), (0.45, -0.4)], 1.2), bar(-0.7, 0.2, -0.25, 0.65), bar(0.25, -0.65, 0.7, -0.2)],
        "linear" => vec![line(&[(-0.9, 0.8), (0.9, -0.8)], 1.4), Shape::circle_filled(at(-0.9, 0.8), 1.8, col), Shape::circle_filled(at(0.9, -0.8), 1.8, col)],
        "hold" => vec![line(&[(-0.9, 0.7), (0.9, 0.7), (0.9, -0.8)], 1.4), Shape::circle_filled(at(-0.9, 0.7), 1.8, col), Shape::circle_filled(at(0.9, -0.8), 1.8, col)],
        "pick_keys" => [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)].iter().map(|&(x, y)| line(&[(x * 0.5, y), (x, y), (x, y * 0.5)], 1.2)).chain([bar(-0.55, 0.1, -0.1, 0.55), bar(0.1, -0.55, 0.55, -0.1)]).collect(),
        "add_key" => vec![line(&[(0.3, -0.45), (0.95, 0.25), (0.3, 0.95), (-0.35, 0.25), (0.3, -0.45)], 1.4), line(&[(-1.0, -0.6), (-0.3, -0.6)], 1.3), line(&[(-0.65, -0.95), (-0.65, -0.25)], 1.3)],
        "dual" => vec![boxed(-1.0, -0.7, -0.08, 0.7), boxed(0.08, -0.7, 1.0, 0.7)],
        "single" => vec![boxed(-0.8, -0.7, 0.8, 0.7)],
        // Compose tools.
        "Background" => vec![bar(-0.9, -0.7, 0.9, 0.7)],
        "Gradient" => (0..6).map(|i| Shape::rect_filled(Rect::from_min_max(at(-0.9 + i as f32 * 0.3, -0.7), at(-0.6 + i as f32 * 0.3, 0.7)), 0.0, col.gamma_multiply(0.15 + i as f32 * 0.17))).collect(),
        "Text" => vec![bar(-0.8, -0.85, 0.8, -0.5), bar(-0.17, -0.85, 0.17, 0.9)],
        "Merge" => vec![boxed(-1.0, -0.8, 0.35, 0.35), bar(-0.3, -0.2, 1.0, 0.85)],
        "Transform" => vec![boxed(-0.6, -0.6, 0.6, 0.6), bar(-0.9, -0.9, -0.5, -0.5), bar(0.5, -0.9, 0.9, -0.5), bar(-0.9, 0.5, -0.5, 0.9), bar(0.5, 0.5, 0.9, 0.9)],
        "Camera Shake" => vec![boxed(-0.5, -0.4, 0.5, 0.45), line(&[(-0.75, -0.6), (-0.95, 0.0), (-0.75, 0.65)], 1.3), line(&[(0.75, -0.6), (0.95, 0.0), (0.75, 0.65)], 1.3), Shape::circle_filled(c, s * 0.2, col)],
        "Time Stretcher" => vec![Shape::circle_stroke(c, s * 0.85, Stroke::new(1.3, col)), line(&[(0.0, -0.5), (0.0, 0.0), (0.4, 0.25)], 1.4)],
        "Blur" => vec![Shape::convex_polygon((0..=20).map(|i| (i as f32 * 18.0).to_radians()).map(|a| at(0.6 * a.sin() * if a.cos() > 0.0 { 1.0 - 0.75 * a.cos() } else { 1.0 }, 0.25 - a.cos() * if a.cos() > 0.0 { 1.2 } else { 0.6 })).collect(), col, Stroke::NONE)],
        "Color Correct" => vec![Shape::circle_stroke(c, s * 0.85, Stroke::new(1.3, col)), Shape::convex_polygon(arc(0.8, -90.0, 90.0).iter().map(|&(x, y)| at(x, y)).collect(), col, Stroke::NONE)],
        "Rectangle" => vec![boxed(-0.85, -0.7, 0.85, 0.7)],
        "Ellipse" => vec![Shape::circle_stroke(c, s * 0.85, Stroke::new(1.4, col))],
        "Polygon" => vec![line(&[(-0.85, -0.2), (-0.1, -0.85), (0.85, -0.35), (0.5, 0.8), (-0.6, 0.7), (-0.85, -0.2)], 1.4)],
        "Tracker" => vec![Shape::circle_stroke(c, s * 0.5, Stroke::new(1.3, col)), line(&[(-1.0, 0.0), (1.0, 0.0)], 1.2), line(&[(0.0, -1.0), (0.0, 1.0)], 1.2)],
        "Planar Tracker" => vec![line(&[(-0.9, -0.5), (0.7, -0.85), (0.95, 0.7), (-0.7, 0.8), (-0.9, -0.5)], 1.3), Shape::circle_filled(c, 1.8, col)],
        "Chroma Key" => vec![boxed(-0.9, -0.7, 0.9, 0.7), Shape::circle_filled(at(0.0, -0.1), s * 0.3, col), bar(-0.4, 0.3, 0.4, 0.7)],
        "+" => vec![bar(-0.8, -0.1, 0.8, 0.1), bar(-0.1, -0.8, 0.1, 0.8)],
        // A cog: eight teeth round a ring.
        "⚙" => {
            let mut v: Vec<Shape> = (0..8)
                .map(|i| {
                    let a = i as f32 * std::f32::consts::TAU / 8.0;
                    let (d, n) = (vec2(a.cos(), a.sin()), vec2(-a.sin(), a.cos()));
                    let q = |r: f32, w: f32| c + d * r * s + n * w * s;
                    Shape::convex_polygon(vec![q(0.55, -0.2), q(0.98, -0.15), q(0.98, 0.15), q(0.55, 0.2)], col, Stroke::NONE)
                })
                .collect();
            v.push(Shape::circle_stroke(c, s * 0.5, Stroke::new(s * 0.3, col)));
            v
        }
        "star" => {
            // In triangles from the middle: egui only fills shapes without dents.
            let tip = |i: usize| { let (r, a) = (if i % 2 == 0 { 1.0 } else { 0.42 }, (i as f32 * 36.0 - 90.0).to_radians()); (r * a.cos(), r * a.sin()) };
            (0..10).map(|i| tri([(0.0, 0.0), tip(i), tip(i + 1)])).collect()
        }
        _ => return false,
    };
    p.extend(shapes);
    true
}

/// Every rounded corner in the app is a squircle (|x|^4 + |y|^4 = r^4), drawn by these two helpers.
/// egui's own widgets are left square, since they can only round with circular arcs.
pub fn squircle(rect: Rect, r: f32, fill: Color32, stroke: Stroke) -> egui::Shape {
    let c = rect.center();
    let pts = crate::comp::rounded_outline(rect.width() / 2.0, rect.height() / 2.0, r, 4.0, 10).into_iter().map(|p| c + vec2(p[0], p[1])).collect();
    egui::Shape::convex_polygon(pts, fill, stroke)
}

/// A button with squircle corners, for windows that aren't a tool's panel. `main`: the one to press, in the accent colour.
pub fn round_button(ui: &mut egui::Ui, text: &str, main: bool) -> egui::Response {
    let (size, pad) = if main { (14.0, vec2(26.0, 9.0)) } else { (12.5, vec2(12.0, 5.0)) };
    let words = ui.painter().layout_no_wrap(text.into(), FontId::proportional(size), Color32::from_gray(240));
    let (rect, resp) = ui.allocate_exact_size(words.size() + pad * 2.0, Sense::click());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), text));
    let (rest, hot) = if main { (Color32::from_rgb(190, 60, 49), ACCENT) } else { (Color32::from_gray(58), Color32::from_gray(76)) };
    round_fill(ui.painter(), rect, 8.0, hover_fade(ui, &resp, rest, hot));
    if resp.has_focus() {
        round_stroke(ui.painter(), rect, 8.0, Stroke::new(1.0, Color32::from_gray(240)), StrokeKind::Inside);
    }
    ui.painter().galley(rect.min + pad, words, Color32::WHITE);
    resp
}

/// A picture fitted into `rect` (aspect kept) with squircle corners of radius `r`.
pub fn round_image(p: &egui::Painter, tex: &egui::TextureHandle, rect: Rect, r: f32) {
    let size = tex.size_vec2();
    let fit = Rect::from_center_size(rect.center(), size * (rect.width() / size.x).min(rect.height() / size.y));
    let c = fit.center();
    let mut mesh = egui::Mesh::with_texture(tex.id());
    let uv = |q: egui::Pos2| pos2((q.x - fit.left()) / fit.width(), (q.y - fit.top()) / fit.height());
    mesh.vertices.push(egui::epaint::Vertex { pos: c, uv: uv(c), color: Color32::WHITE });
    let pts = crate::comp::rounded_outline(fit.width() / 2.0, fit.height() / 2.0, r, 4.0, 10);
    for q in &pts {
        let at = c + vec2(q[0], q[1]);
        mesh.vertices.push(egui::epaint::Vertex { pos: at, uv: uv(at), color: Color32::WHITE });
    }
    let n = pts.len() as u32;
    for i in 0..n {
        mesh.add_triangle(0, 1 + i, 1 + (i + 1) % n); // a fan from the centre
    }
    p.add(mesh);
}

pub fn round_fill(p: &egui::Painter, rect: Rect, r: f32, fill: Color32) {
    p.add(squircle(rect, r, fill, Stroke::NONE));
}

pub fn round_stroke(p: &egui::Painter, rect: Rect, r: f32, stroke: Stroke, kind: StrokeKind) {
    let rect = match kind {
        StrokeKind::Inside => rect.shrink(stroke.width / 2.0),
        StrokeKind::Outside => rect.expand(stroke.width / 2.0),
        StrokeKind::Middle => rect,
    };
    p.add(squircle(rect, r, Color32::TRANSPARENT, stroke));
}

/// Node editors' grid spacing: dots are drawn on it and nodes snap their top-left corner to it.
pub const GRID: f32 = 24.0;

pub fn snap(v: f32) -> f32 {
    (v / GRID).round() * GRID
}

/// A node area's background: thin lines every third grid step (`pan` scrolls it, `zoom` scales it).
pub fn node_grid(p: &egui::Painter, rect: Rect, pan: egui::Vec2, zoom: f32) {
    p.rect_filled(rect, 0.0, PANEL);
    let (step, line) = (GRID * 3.0 * zoom, Stroke::new(1.0, STRIP));
    let from = |edge: f32, pan: f32, size: f32| (0..=(size / step) as i32).map(move |i| edge + pan.rem_euclid(step) + i as f32 * step);
    from(rect.left(), pan.x, rect.width()).for_each(|x| _ = p.vline(x, rect.y_range(), line));
    from(rect.top(), pan.y, rect.height()).for_each(|y| _ = p.hline(rect.x_range(), y, line));
}

/// Where a node being dragged by `resp` goes: its position when the drag began plus the pointer's travel,
/// snapped to the grid (hold Alt to place it freely). `zoom`: how big nodes are drawn. None when it isn't being dragged.
pub fn grid_drag(ui: &egui::Ui, resp: &egui::Response, pos: [f32; 2], zoom: f32) -> Option<[f32; 2]> {
    let id = resp.id.with("drag-start");
    if resp.drag_started_by(egui::PointerButton::Primary) {
        ui.data_mut(|d| d.insert_temp(id, pos));
    }
    if !resp.dragged_by(egui::PointerButton::Primary) {
        return None;
    }
    let start = ui.data(|d| d.get_temp::<[f32; 2]>(id)).unwrap_or(pos);
    let travel = ui.input(|i| i.pointer.interact_pos().zip(i.pointer.press_origin()).map(|(a, b)| (a - b) / zoom)).unwrap_or_default();
    let free = ui.input(|i| i.modifiers.alt);
    let to = |v: f32| if free { v } else { snap(v) };
    Some([to(start[0] + travel.x), to(start[1] + travel.y)])
}

/// On a press: whether it was inside `area`. A press on a menu lying over it says nothing.
pub fn pressed_in(ui: &egui::Ui, area: Rect) -> Option<bool> {
    let p = ui.input(|i| i.pointer.any_pressed().then(|| i.pointer.press_origin()).flatten())?;
    (ui.ctx().layer_id_at(p) == Some(ui.layer_id())).then(|| area.contains(p))
}

/// How far a middle-drag that began inside `rect` went this frame, also when it began on a node.
pub fn middle_drag(ui: &egui::Ui, rect: Rect) -> egui::Vec2 {
    ui.input(|i| match i.pointer.press_origin() {
        Some(p) if rect.contains(p) && i.pointer.middle_down() => i.pointer.delta(),
        _ => egui::Vec2::ZERO,
    })
}

/// A link between nodes: from an output (right side) to an input (left side).
pub fn wire(p: &egui::Painter, a: egui::Pos2, b: egui::Pos2, color: Color32) {
    p.line_segment([a, b], Stroke::new(1.6, color));
}

/// Large, faint text in the middle of an empty area.
/// What was let go over a widget, if it's a `T`. (egui's own call throws the payload away when it's another
/// type, so asking for a second type after it never worked.)
pub fn dropped<T: std::any::Any + Send + Sync>(r: &egui::Response) -> Option<std::sync::Arc<T>> {
    r.dnd_hover_payload::<T>().and_then(|_| r.dnd_release_payload::<T>())
}

/// The name and rules of a smart bin.
pub fn smart_bin_ui(ui: &mut egui::Ui, bin: &mut SmartBin) {
    use super::settings::{RATES, choice, row};
    row(ui, "Name", "", |ui| ui.text_edit_singleline(&mut bin.name));
    row(ui, "Show clips that fit", "", |ui| {
        ui.radio_value(&mut bin.any, false, "every rule");
        ui.radio_value(&mut bin.any, true, "any rule");
    });
    let mut delete = None;
    for (i, r) in bin.rules.iter_mut().enumerate() {
        ui.push_id(i, |ui| ui.horizontal(|ui| {
            ui.scope(|ui| { ui.set_max_width(80.0); choice(ui, "not", &mut r.not, &[(false, "is".into()), (true, "isn't".into())]) });
            let tests = [Test::Video, Test::Sound, Test::Photo, Test::Used, Test::Name(String::new()), Test::Keywords(String::new()), Test::Size(1920), Test::Rate((25, 1))];
            let names = ["a video", "sound only", "a photo", "on a timeline", "named", "with keyword", "at least", "at frame rate"];
            let now = tests.iter().position(|t| std::mem::discriminant(t) == std::mem::discriminant(&r.test)).unwrap_or(0);
            let mut to = now;
            ui.scope(|ui| { ui.set_max_width(140.0); choice(ui, "test", &mut to, &names.iter().enumerate().map(|(i, n)| (i, n.to_string())).collect::<Vec<_>>()) });
            if to != now {
                r.test = tests[to].clone();
            }
            match &mut r.test {
                Test::Name(s) | Test::Keywords(s) => _ = ui.add(egui::TextEdit::singleline(s).desired_width(150.0)),
                Test::Size(n) => _ = choice(ui, "size", n, &[(1280, "HD 720".into()), (1920, "HD 1080".into()), (2560, "2.5K".into()), (3840, "4K".into())]),
                Test::Rate(f) => _ = choice(ui, "rate", f, &RATES.map(|(a, b)| ((a, b), Fps(a as i64, b as i64).label()))),
                _ => {}
            }
            if tool_button(ui, "-", false, "Remove this rule").clicked() {
                delete = Some(i);
            }
        }));
    }
    delete.map(|i| bin.rules.remove(i));
    if ui.button("+ Add Rule").clicked() {
        bin.rules.push(Rule { not: false, test: Test::Video });
    }
}

pub fn empty_state(ui: &egui::Ui, rect: Rect, title: &str, hint: &str) {
    let p = ui.painter_at(rect);
    let size = (rect.width() / 14.0).clamp(14.0, 26.0);
    p.text(rect.center() - vec2(0.0, 14.0), Align2::CENTER_CENTER, title, FontId::proportional(size), Color32::from_gray(88));
    p.text(rect.center() + vec2(0.0, 16.0), Align2::CENTER_CENTER, hint, FontId::proportional(12.0), Color32::from_gray(84));
}

pub fn format_size(bytes: u64) -> String {
    match bytes {
        b if b >= 1 << 30 => format!("{:.2} GB", b as f64 / (1u64 << 30) as f64),
        b if b >= 1 << 20 => format!("{:.1} MB", b as f64 / (1u64 << 20) as f64),
        b => format!("{} KB", b / 1024),
    }
}

/// "3 minutes ago" style text for a unix time.
pub fn ago(t: u64) -> String {
    let s = crate::project::now().saturating_sub(t);
    match s {
        0..60 => "just now".into(),
        60..3600 => format!("{} min ago", s / 60),
        3600..86_400 => format!("{} h ago", s / 3600),
        _ => format!("{} days ago", s / 86_400),
    }
}

/// Peak meters with a dB scale: a thin outlined column each.
pub fn meters(ui: &mut egui::Ui, levels: &[f32], labels: &[&str]) {
    let rect = ui.available_rect_before_wrap();
    ui.allocate_rect(rect, Sense::hover());
    let p = ui.painter_at(rect);
    let (top, bottom) = (rect.top() + 24.0, rect.bottom() - 8.0);
    let col = Color32::from_gray(120);
    for db in [0, -5, -10, -15, -20, -30, -40, -50] {
        let y = top + (bottom - top) * meter_y(db as f32);
        p.text(pos2(rect.left() + 20.0, y), Align2::RIGHT_CENTER, db.to_string(), FontId::proportional(9.0), col);
        p.hline(rect.left() + 22.0..=rect.left() + 25.0, y, Stroke::new(1.0, col));
    }
    // Unused channels fill the rest of the panel, empty.
    let fill = ((rect.width() - 32.0) / 22.0) as usize;
    let all = levels.iter().copied().zip(labels.iter().copied()).chain(std::iter::repeat((0.0, "")));
    for (i, (level, label)) in all.take(fill.max(levels.len())).enumerate() {
        let x = rect.left() + 32.0 + i as f32 * 22.0;
        p.text(pos2(x + 5.0, rect.top() + 10.0), Align2::CENTER_CENTER, label, FontId::proportional(10.0), Color32::from_gray(170));
        meter_column(&p, Rect::from_x_y_ranges(x..=x + 10.0, top..=bottom), level);
    }
}

/// How far down a meter `db` sits, 0..1: the loud end gets the most room.
pub fn meter_y(db: f32) -> f32 {
    1.0 - 10f32.powf(db.clamp(-60.0, 0.0) / 45.0).mul_add(1.05, -0.05).clamp(0.0, 1.0)
}

pub fn meter_column(p: &egui::Painter, r: Rect, level: f32) {
    p.rect(r, 0.0, FIELD, Stroke::new(1.0, Color32::from_rgb(10, 10, 12)), StrokeKind::Inside);
    let db = 20.0 * level.max(1e-6).log10();
    let y = |db: f32| r.top() + r.height() * meter_y(db);
    for (lo, hi, color) in [(-60.0, -18.0, Color32::from_rgb(60, 180, 90)), (-18.0, -6.0, Color32::from_rgb(210, 200, 60)), (-6.0, 0.0, Color32::from_rgb(220, 70, 60))] {
        if db > lo {
            p.rect_filled(Rect::from_x_y_ranges(r.left() + 1.0..=r.right() - 1.0, y(db.min(hi))..=y(lo)), 0.0, color);
        }
    }
}

enum TlAct {
    Open,
    Duplicate,
    Rename,
    Settings,
    Move(usize),
    Delete,
}

enum Act {
    /// Pick it as well, or not any more.
    Toggle,
    /// Everything shown from the one picked last to it.
    Range,
    Select,
    Open,
    Source,
    Append,
    NewTimeline,
    Poster(bool),
    Relink,
    Replace,
    Move(usize),
    Remove,
}

/// The pool's list columns after the name, and their widths. Those that don't fit are left out, the last ones first.
const COLUMNS: [(Sort, &str, f32); 4] = [(Sort::Duration, "Duration", 84.0), (Sort::Resolution, "Resolution", 82.0), (Sort::Rate, "FPS", 56.0), (Sort::Used, "Used", 44.0)];

/// The columns that fit in `rect` with where each ends.
fn columns(rect: Rect) -> Vec<(Sort, &'static str, f32)> {
    let mut left = rect.width() - 120.0;
    let fit = COLUMNS.iter().take_while(|c| { left -= c.2; left >= 0.0 }).count();
    let mut x = rect.right() - 6.0;
    let mut out: Vec<_> = COLUMNS[..fit].iter().rev().map(|&(s, n, w)| { let at = x; x -= w; (s, n, at) }).collect();
    out.reverse();
    out
}

impl App {
    /// A viewer's top strip: how big the picture is shown, the title (a menu for the timeline) and the time.
    pub(super) fn viewer_strip(&mut self, ui: &mut egui::Ui, source: bool, name: &str, extra: impl FnOnce(&mut Self, &mut egui::Ui)) {
        let fps = if source { self.source_fps() } else { self.fps() };
        strip(ui, |ui| {
            let row = ui.max_rect();
            let width = if source { self.source_info().map(|i| i.width) } else { self.canvas().map(|c| c[0]) };
            let mon = if source { &mut self.source_mon } else { &mut self.timeline_mon };
            zoom_menu(ui, mon, width, &mut self.prefs);
            ui.scope_builder(egui::UiBuilder::new().max_rect(row).layout(Layout::right_to_left(Align::Center)), |ui| {
                self.time_ui(ui, source, fps);
                extra(self, ui);
            });
            let w = ui.painter().layout_no_wrap(format!("{name}  ▾"), FontId::proportional(12.5), Color32::WHITE).size().x.min(row.width() * 0.45) + 14.0;
            ui.scope_builder(egui::UiBuilder::new().max_rect(Rect::from_center_size(row.center(), vec2(w, row.height()))).layout(Layout::left_to_right(Align::Center)), |ui| {
                if source {
                    ui.add(egui::Label::new(RichText::new(name).strong()).truncate()).on_hover_text(name);
                } else {
                    drop_menu(ui, name, |ui| self.timelines_menu(ui)).on_hover_text("Timelines");
                }
            });
        });
    }

    /// The transport buttons, for a row of their own or a toolbar.
    pub(super) fn transport_buttons(&mut self, ui: &mut egui::Ui, source: bool) {
        let audio = self.audio.clone();
        let (program, fps) = if source { (self.source_program(), self.source_fps()) } else { (self.timeline_program(), self.fps()) };
        let mon: &mut Monitor = if source { &mut self.source_mon } else { &mut self.timeline_mon };
        if tool_button(ui, "⏮", false, "Go to start (Home)").clicked() {
            mon.seek(&audio, 0);
        }
        if tool_button(ui, "◀", mon.is_playing() && mon.rate() < 0, "Play backward (J); again for faster").clicked() {
            mon.shuttle(&audio, program.clone(), -1);
        }
        if tool_button(ui, "⏹", false, "Stop").clicked() {
            mon.pause(&audio);
        }
        let going = mon.is_playing() && mon.rate() > 0;
        if tool_button(ui, if going { "⏸" } else { "▶" }, going, "Play / Pause (Space)").clicked() {
            mon.toggle(&audio, program.clone(), fps);
        }
        if tool_button(ui, "⏭", false, "Go to end (End)").clicked() {
            mon.seek(&audio, program.duration());
        }
        if mode_button(ui, "🔁", mon.looping, "Loop playback (Ctrl+L)").clicked() {
            mon.looping = !mon.looping;
        }
    }

    pub(super) fn mute_button(&mut self, ui: &mut egui::Ui) {
        let off = self.muted || self.volume == 0.0;
        if tool_button(ui, if off { "🔇" } else { "🔊" }, !off, "Mute viewer audio").clicked() {
            self.muted = !self.muted;
        }
    }

    /// Mute and a green volume slider.
    pub(super) fn volume_ui(&mut self, ui: &mut egui::Ui) {
        self.mute_button(ui);
        let green = Color32::from_rgb(70, 160, 70);
        let r = thin_slider(ui, 140.0, &mut self.volume, 0.0..=1.0, 1.0, Color32::from_gray(200)).on_hover_text("Viewer volume").rect;
        ui.painter().hline(r.left() + 6.0..=r.left() + 6.0 + (r.width() - 12.0) * self.volume, r.center().y, Stroke::new(2.0, green));
    }

    /// Scrub bar and, under it, the transport buttons in the middle, mute at the left.
    pub(super) fn transport_ui(&mut self, ui: &mut egui::Ui, source: bool) {
        let audio = self.audio.clone();
        let (dur, fps, marks) = if source {
            (self.source_program().duration(), self.source_fps(), self.source_marks)
        } else {
            (self.timeline.duration(), self.fps(), (self.timeline.mark_in, self.timeline.mark_out))
        };
        let mon: &mut Monitor = if source { &mut self.source_mon } else { &mut self.timeline_mon };

        let (bar, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 16.0), Sense::click_and_drag());
        let bar = bar.shrink2(vec2(6.0, 0.0));
        let p = ui.painter();
        p.hline(bar.x_range(), bar.center().y, Stroke::new(1.0, Color32::from_gray(85)));
        if dur > 0 {
            let x_of = |t: i64| bar.left() + bar.width() * (t.clamp(0, dur) as f32 / dur as f32);
            // In and out: small posts at the ends, or at the marks.
            for t in [marks.0.unwrap_or(0), marks.1.unwrap_or(dur)] {
                p.rect_filled(Rect::from_center_size(pos2(x_of(t), bar.center().y + 3.0), vec2(5.0, 5.0)), 0.0, Color32::from_gray(120));
            }
            if marks.0.is_some() || marks.1.is_some() {
                p.hline(x_of(marks.0.unwrap_or(0))..=x_of(marks.1.unwrap_or(dur)), bar.center().y, Stroke::new(2.0, Color32::from_gray(170)));
            }
            let x = x_of(mon.playhead);
            let head = [(-4.0, -7.0), (4.0, -7.0), (4.0, 0.0), (0.0, 5.0), (-4.0, 0.0)];
            p.add(egui::Shape::convex_polygon(head.map(|(a, b)| pos2(x + a, bar.center().y + b)).to_vec(), super::edit::PLAYHEAD, Stroke::NONE));
            if let Some(pos) = resp.interact_pointer_pos().filter(|_| resp.is_pointer_button_down_on()) {
                let t = ((pos.x - bar.left()) / bar.width()).clamp(0.0, 1.0) as f64 * dur as f64;
                mon.seek(&audio, fps.snap(t as i64));
            }
        }
        let rate = mon.rate();
        let playing = mon.is_playing();

        let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::hover());
        let mut left = ui.new_child(egui::UiBuilder::new().max_rect(row).layout(Layout::left_to_right(Align::Center)));
        self.mute_button(&mut left);
        if playing && rate != 1 {
            left.weak(format!("{rate}×"));
        }
        let w = 6.0 * 26.0 + 5.0 * ui.spacing().item_spacing.x;
        let mid = Rect::from_center_size(pos2(row.center().x.max(row.left() + 32.0 + w / 2.0), row.center().y), vec2(w, row.height()));
        self.transport_buttons(&mut ui.new_child(egui::UiBuilder::new().max_rect(mid).layout(Layout::left_to_right(Align::Center))), source);
        let tip = if self.cinema { "Back to the workspace (Esc)".into() } else { format!("Fill the screen with this viewer ({})", self.keymap.label("cinema")) };
        let mut right = ui.new_child(egui::UiBuilder::new().max_rect(row).layout(Layout::right_to_left(Align::Center)));
        if tool_button(&mut right, "cinema", self.cinema, &tip).clicked() {
            self.source_focus = source;
            self.set_cinema(!self.cinema, ui.ctx());
        }
    }

    /// Fill the screen with the viewer that has the keyboard, or go back to the page.
    pub(super) fn set_cinema(&mut self, on: bool, ctx: &egui::Context) {
        self.cinema = on;
        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(on));
    }

    /// The whole window as a viewer, with the transport along the bottom while the pointer moves.
    pub(super) fn cinema_ui(&mut self, ui: &mut egui::Ui) {
        let (source, black) = (self.source_active(), Color32::BLACK);
        egui::CentralPanel::default().frame(egui::Frame::new().fill(black)).show(ui, |ui| {
            let rect = ui.max_rect();
            let mon = if source { &mut self.source_mon } else { &mut self.timeline_mon };
            // The page's own zoom waits for its return.
            let zoom = mon.zoom.take();
            mon.paint_on(ui, rect, "Nothing to show", black);
            mon.zoom = zoom;
            let bar = Rect::from_min_max(pos2(rect.center().x - 360.0, rect.bottom() - 62.0), rect.max - vec2(rect.width() / 2.0 - 360.0, 8.0)).intersect(rect);
            let (now, still, at) = ui.input(|i| (i.time, i.pointer.time_since_last_movement(), i.pointer.latest_pos()));
            // Also just after it opens, to show how to get back.
            if still < 2.0 || now - *self.cinema_from.get_or_insert(now) < 2.0 || at.is_some_and(|p| bar.contains(p)) {
                round_fill(ui.painter(), bar.expand(4.0), 8.0, Color32::from_black_alpha(190));
                self.transport_ui(&mut ui.new_child(egui::UiBuilder::new().max_rect(bar)), source);
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(500));
            } else {
                ui.ctx().set_cursor_icon(egui::CursorIcon::None);
            }
        });
        if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.set_cinema(false, ui.ctx());
        }
        if !self.cinema {
            self.cinema_from = None;
        }
    }

    /// The bin tree: Master and the folders inside it, nested. Clips and timelines dropped on a bin move there.
    pub(super) fn bins_ui(&mut self, ui: &mut egui::Ui) {
        let mut new_in = None;
        title(ui, "Bins", |ui| {
            if tool_button(ui, "+", false, "New bin inside the selected one").clicked() {
                new_in = Some(self.bin.min(self.bins.len() - 1));
            }
        });
        ui.visuals_mut().selection.bg_fill = Color32::from_rgb(29, 29, 33);
        let mut delete = None;
        let mut relink = None;
        for (i, depth) in crate::project::bin_tree(&self.bin_parent) {
            let count = self.media.iter().filter(|m| m.bin == i && !is_made(&m.path)).count() + self.timelines.iter().filter(|t| t.bin == i).count();
            let label = format!("{}{}", "    ".repeat(depth), self.bins[i]);
            let resp = ui.add_sized([ui.available_width(), 22.0], egui::Button::selectable(self.bin == i && self.smart_bin.is_none(), label).right_text(RichText::new(count.to_string()).weak()));
            if resp.clicked() {
                (self.bin, self.smart_bin) = (i, None);
            }
            if let Some(m) = dropped::<DragMedia>(&resp) {
                m.0.iter().for_each(|&m| self.media[m].bin = i);
            }
            if let Some(t) = dropped::<DragTimeline>(&resp) {
                self.timelines[t.0].bin = i;
            }
            if resp.dnd_hover_payload::<DragMedia>().is_some() || resp.dnd_hover_payload::<DragTimeline>().is_some() {
                round_stroke(&ui.painter(), resp.rect, 3.2, Stroke::new(1.5, ACCENT), StrokeKind::Inside);
            }
            if i > 0 && resp.double_clicked() {
                self.dialog = Some(Dialog::RenameBin { index: i, name: self.bins[i].clone() });
            }
            resp.context_menu(|ui| {
                if ui.button("New Bin Inside").clicked() {
                    new_in = Some(i);
                }
                let gone: Vec<usize> = (0..self.media.len()).filter(|&m| self.media[m].bin == i && self.media[m].offline).collect();
                if ui.add_enabled(!gone.is_empty(), egui::Button::new("Relink Offline Clips…")).on_hover_text("Find their files, by name, in a folder you pick").clicked() {
                    relink = Some(gone);
                }
                if i > 0 {
                    if ui.button("Rename Bin…").clicked() {
                        self.dialog = Some(Dialog::RenameBin { index: i, name: self.bins[i].clone() });
                    }
                    if ui.button("Delete Bin").on_hover_text("What it holds moves up into the bin around it").clicked() {
                        delete = Some(i);
                    }
                }
            });
        }
        if let Some(gone) = relink {
            self.pick_relink(gone);
        }
        if let Some(parent) = new_in {
            let n = (1..).map(|n| format!("Bin {n}")).find(|n| !self.bins.contains(n)).unwrap();
            self.bins.push(n);
            self.bin_parent.push(parent);
            (self.bin, self.smart_bin) = (self.bins.len() - 1, None);
        }
        if let Some(i) = delete {
            let map = crate::project::remove_bin(&mut self.bins, &mut self.bin_parent, i);
            for m in &mut self.media {
                m.bin = map[m.bin];
            }
            for t in &mut self.timelines {
                t.bin = map[t.bin];
            }
            for (_, b, _) in &mut self.imports {
                *b = map[*b]; // files still being read land in the right bin too
            }
            self.bin = map[self.bin.min(map.len() - 1)];
        }
        ui.add_space(6.0);
        title(ui, "Smart Bins", |ui| {
            if tool_button(ui, "+", false, "New smart bin: it fills itself with the clips that fit its rules").clicked() {
                let name = (1..).map(|n| format!("Smart Bin {n}")).find(|n| !self.smart_bins.iter().any(|b| b.name == *n)).unwrap();
                self.dialog = Some(Dialog::SmartBin { index: None, bin: SmartBin { name, rules: vec![Rule { not: false, test: Test::Video }], ..Default::default() } });
            }
        });
        if self.smart_bins.is_empty() {
            return;
        }
        let (used, mut delete) = (self.used_media(), None);
        for (i, b) in self.smart_bins.iter().enumerate() {
            let count = self.media.iter().zip(&used).filter(|(m, used)| !is_made(&m.path) && b.holds(&m.info, &m.name, &m.meta.keywords, **used)).count();
            let resp = ui.add_sized([ui.available_width(), 22.0], egui::Button::selectable(self.smart_bin == Some(i), &b.name).truncate().right_text(RichText::new(count.to_string()).weak()));
            if resp.clicked() {
                self.smart_bin = Some(i);
            }
            let mut edit = resp.double_clicked();
            resp.context_menu(|ui| {
                edit |= ui.button("Edit Smart Bin…").clicked();
                if ui.button("Delete Smart Bin").on_hover_text("The clips stay in their bins").clicked() {
                    delete = Some(i);
                }
            });
            if edit {
                self.dialog = Some(Dialog::SmartBin { index: Some(i), bin: b.clone() });
            }
        }
        if let Some(i) = delete {
            self.smart_bins.remove(i);
            self.smart_bin = None;
        }
    }

    /// Bins as a nested menu list; the one picked (never `except`).
    fn bin_menu(&self, ui: &mut egui::Ui, except: usize) -> Option<usize> {
        let mut pick = None;
        for (b, depth) in crate::project::bin_tree(&self.bin_parent) {
            if ui.add_enabled(b != except, egui::Button::new(format!("{}{}", "    ".repeat(depth), self.bins[b]))).clicked() {
                pick = Some(b);
            }
        }
        pick
    }

    /// The clips the pool shows, in order: the open bin's that match the search, sorted.
    pub(super) fn pool_items(&self) -> Vec<usize> {
        let shown = self.pool_test();
        let mut items: Vec<usize> = (0..self.media.len()).filter(|&i| shown(i)).collect();
        let m = |i: usize| &self.media[i].info;
        match self.pool_sort {
            Sort::Name => items.sort_by_key(|&i| self.media[i].name.to_lowercase()),
            Sort::Duration => items.sort_by_key(|&i| m(i).duration),
            Sort::Resolution => items.sort_by_key(|&i| m(i).width as u64 * m(i).height as u64),
            Sort::Rate => items.sort_by(|&a, &b| { let r = |i| m(i).fps.0 as f64 / m(i).fps.1.max(1) as f64; r(a).total_cmp(&r(b)) }),
            Sort::Used => items.sort_by_cached_key(|&i| self.uses(i)),
            Sort::Added => {}
        }
        if self.pool_desc {
            items.reverse();
        }
        items
    }

    /// Whether the pool shows an item: it's in the open bin (or fits the open smart bin) and matches the search.
    pub(super) fn pool_test(&self) -> impl Fn(usize) -> bool + '_ {
        let (needle, bin) = (self.pool_search.to_lowercase(), self.bin.min(self.bins.len() - 1));
        let smart = self.smart_bin.and_then(|i| self.smart_bins.get(i)).map(|b| (b, self.used_media()));
        move |i| {
            let Some(m) = self.media.get(i) else { return false };
            let here = smart.as_ref().map_or(m.bin == bin, |(b, used)| b.holds(&m.info, &m.name, &m.meta.keywords, used[i]));
            here && !is_made(&m.path) && (needle.is_empty() || m.name.to_lowercase().contains(&needle) || m.meta.keywords.to_lowercase().contains(&needle))
        }
    }

    /// Which pool items are on a timeline.
    fn used_media(&self) -> Vec<bool> {
        let mut used = vec![false; self.media.len()];
        for t in std::iter::once(&self.timeline).chain(self.timelines.iter().map(|t| &t.timeline)) {
            t.video.iter().chain(&t.audio).flat_map(|t| &t.clips).for_each(|c| used[c.media] = true);
        }
        used
    }

    /// How many clips on the project's timelines use a pool item.
    pub(super) fn uses(&self, media: usize) -> usize {
        self.timeline.uses_media(media) + self.timelines.iter().map(|t| t.timeline.uses_media(media)).sum::<usize>()
    }

    /// The parts of each pool item the open timeline shows or plays, as fractions of its length, in order and merged.
    pub(super) fn used_parts(&self) -> std::collections::HashMap<usize, Vec<[f32; 2]>> {
        let mut all = std::collections::HashMap::<usize, Vec<[f32; 2]>>::new();
        for c in self.timeline.video.iter().chain(&self.timeline.audio).flat_map(|t| &t.clips) {
            let Some(info) = self.media.get(c.media).map(|m| &m.info) else { continue };
            let ((a, b), len) = (c.file_range(), info.duration.max(1) as f32);
            all.entry(c.media).or_default().push(if info.still { [0.0, 1.0] } else { [a as f32 / len, b as f32 / len].map(|v| v.clamp(0.0, 1.0)) });
        }
        for l in all.values_mut() {
            l.sort_by(|a, b| a[0].total_cmp(&b[0]));
            l.dedup_by(|b, a| b[0] <= a[1] && { a[1] = a[1].max(b[1]); true });
        }
        all
    }

    /// Media in the current bin. On the Media page a click loads the source viewer;
    /// on the Edit page a double-click does.
    pub(super) fn pool_ui(&mut self, ui: &mut egui::Ui, page: Page) {
        let smart = self.smart_bin.and_then(|i| self.smart_bins.get(i)).map(|b| b.name.clone());
        let name = smart.clone().unwrap_or_else(|| self.bins[self.bin.min(self.bins.len() - 1)].clone());
        title(ui, &name, |ui| {
            {
                if tool_button(ui, "⬇", false, "Import media (Ctrl+I)").clicked() {
                    self.pick_import();
                }
                drop_menu(ui, "Sort", |ui| {
                    ui.radio_value(&mut self.pool_sort, Sort::Added, "Date added");
                    ui.radio_value(&mut self.pool_sort, Sort::Name, "Name");
                    for (s, name, _) in COLUMNS {
                        ui.radio_value(&mut self.pool_sort, s, name);
                    }
                    ui.separator();
                    ui.checkbox(&mut self.pool_desc, "Descending");
                })
                .on_hover_text("Sort the clips");
                if tool_button(ui, "📋", self.pool_list_view, "List view").clicked() {
                    self.pool_list_view = true;
                }
                if tool_button(ui, "▦", !self.pool_list_view, "Thumbnail view").clicked() {
                    self.pool_list_view = false;
                }
                ui.add(egui::TextEdit::singleline(&mut self.pool_search).hint_text("Search").desired_width(130.0));
            }
        });
        ui.add_space(4.0);

        let bin = self.bin.min(self.bins.len() - 1);
        let needle = self.pool_search.to_lowercase();
        let tls: Vec<usize> = (0..self.timelines.len()).filter(|&i| smart.is_none() && self.timelines[i].bin == bin && (needle.is_empty() || self.timelines[i].name.to_lowercase().contains(&needle))).collect();
        let items = self.pool_items();

        let area = ui.available_rect_before_wrap();
        if let Some(inside) = pressed_in(ui, area) {
            self.pool_focus = inside.then_some(self.page);
        }
        // Files dragged from the storage browser land in this bin; a drag from an empty spot picks clips in a box.
        let drop = ui.interact(area, ui.make_persistent_id("pool-drop"), Sense::click_and_drag());
        drop.context_menu(|ui| {
            if ui.button("New Timeline…").clicked() {
                self.ask_new_timeline(Vec::new());
            }
        });
        let (add, range) = ui.input(|i| (i.modifiers.command, i.modifiers.shift));
        if (drop.clicked() || drop.drag_started_by(egui::PointerButton::Primary)) && !add {
            self.selected_media = None;
            self.pool_sel.clear();
        }
        if drop.drag_started_by(egui::PointerButton::Primary) {
            self.selection.clear();
            self.pool_box = ui.input(|i| i.pointer.press_origin()).map(|p| (p, self.pool_selected()));
        }
        let picking = self.pool_box.as_ref().zip(ui.input(|i| i.pointer.latest_pos())).map(|((a, _), b)| Rect::from_two_pos(*a, b));
        let chosen = self.pool_selected();
        // Dragging one of the clips picked takes them all along, in the order shown.
        let with = |i: usize| if chosen.contains(&i) { items.iter().copied().filter(|i| chosen.contains(i)).collect() } else { vec![i] };
        let mut boxed = Vec::new();
        if let Some(files) = dropped::<DragFiles>(&drop) {
            self.import(files.0.clone(), super::Then::Pool);
        }
        if drop.dnd_hover_payload::<DragFiles>().is_some() {
            round_stroke(&ui.painter(), area, 4.8, Stroke::new(2.0, ACCENT), StrokeKind::Inside);
        }
        if items.is_empty() && tls.is_empty() {
            let (title, hint) = if self.media.is_empty() {
                ("No clips in media pool", "Add clips from Media Storage, or drop files here")
            } else if smart.is_some() {
                ("No clips here", "Nothing fits this smart bin's rules")
            } else {
                ("No clips here", "Drag clips onto a bin to move them")
            };
            empty_state(ui, area, title, hint);
            return;
        }

        let fps = self.fps();
        // A timeline shows its first clip's picture.
        let tl_thumb = |i: usize| {
            let t = if i == self.current_tl { &self.timeline } else { &self.timelines[i].timeline };
            t.video.iter().flat_map(|t| &t.clips).min_by_key(|c| c.start).and_then(|c| self.media.get(c.media)?.thumb.clone())
        };
        if self.pool_list_view {
            let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 20.0), Sense::hover());
            let cols = columns(row);
            let name_end = cols.first().map_or(row.right(), |c| c.2 - COLUMNS[0].2);
            let cells = std::iter::once((Sort::Name, "Name", Rect::from_x_y_ranges(row.left()..=name_end, row.y_range())));
            let cells = cells.chain(cols.iter().zip(COLUMNS).map(|(&(s, n, x), c)| (s, n, Rect::from_x_y_ranges(x - c.2..=x, row.y_range()))));
            for (sort, name, r) in cells {
                let resp = ui.interact(r, ui.scope_id().with(("pool-column", name)), Sense::click()).on_hover_text("Click to sort, again to turn it round");
                let on = self.pool_sort == sort;
                let c = if on { Color32::from_gray(235) } else { hover_fade(ui, &resp, Color32::from_gray(140), Color32::from_gray(210)) };
                let (at, side) = if sort == Sort::Name { (r.left_center() + vec2(6.0, 0.0), Align2::LEFT_CENTER) } else { (r.right_center(), Align2::RIGHT_CENTER) };
                let t = ui.painter().text(at, side, name, FontId::proportional(11.0), c);
                if on {
                    // A small arrow: up for smallest first.
                    let (x, up) = (if sort == Sort::Name { t.right() + 7.0 } else { t.left() - 7.0 }, if self.pool_desc { -1.0 } else { 1.0 });
                    let y = r.center().y;
                    ui.painter().add(egui::Shape::convex_polygon(vec![pos2(x - 3.0, y + 2.0 * up), pos2(x + 3.0, y + 2.0 * up), pos2(x, y - 2.5 * up)], c, Stroke::NONE));
                }
                if resp.clicked() {
                    self.pool_desc = on && !self.pool_desc;
                    self.pool_sort = sort;
                }
            }
            ui.painter().hline(row.x_range(), row.bottom(), Stroke::new(1.0, LINE));
        }
        let mut action: Option<(usize, Act)> = None;
        let mut tl_action: Option<(usize, TlAct)> = None;
        let mut skim: Option<(usize, f32)> = None;
        // Bars along a clip's bottom: which parts of it the open timeline uses.
        let used = self.used_parts();
        let bars = |p: &egui::Painter, i: usize, r: Rect| {
            let Some(parts) = used.get(&i) else { return };
            p.rect_filled(r, 0.0, Color32::from_black_alpha(170));
            for [a, b] in parts {
                let (a, b) = (r.left() + a * r.width(), r.left() + b * r.width());
                // The shortest one still shows.
                let a = a.min(r.right() - 2.0);
                p.rect_filled(Rect::from_x_y_ranges(a..=b.max(a + 2.0), r.y_range()), 0.0, ACCENT);
            }
        };
        let held = ui.input(|i| i.pointer.any_down());
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            // Clips, then timelines: double-click opens one; drag one onto a bin to move it.
            let list = self.pool_list_view;
            let tile = |ui: &mut egui::Ui| if list { ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::click_and_drag()) } else { ui.allocate_exact_size(TILE, Sense::click_and_drag()) };
            let mut draw_tl = |ui: &mut egui::Ui, i: usize| {
                let (rect, resp) = tile(ui);
                let t = &self.timelines[i];
                let open = i == self.current_tl;
                let p = ui.painter_at(rect);
                let icon = |c: egui::Pos2, s: f32| {
                    // Three staggered clip bars: a timeline.
                    for (k, (x0, x1)) in [(-1.0, 0.2), (-0.5, 0.9), (-0.9, 0.5)].into_iter().enumerate() {
                        let y = c.y + (k as f32 - 1.0) * s * 0.6;
                        round_fill(&p, Rect::from_min_max(pos2(c.x + x0 * s, y - s * 0.2), pos2(c.x + x1 * s, y + s * 0.2)), s * 0.12, Color32::from_gray(if open { 220 } else { 160 }));
                    }
                };
                let label = if open { format!("{} (open)", t.name) } else { t.name.clone() };
                if list {
                    if resp.hovered() {
                        round_fill(&p, rect, 3.2, Color32::from_gray(45));
                    }
                    icon(rect.left_center() + vec2(14.0, 0.0), 8.0);
                    p.text(rect.left_center() + vec2(30.0, 0.0), Align2::LEFT_CENTER, &label, FontId::proportional(12.0), Color32::from_gray(220));
                    p.text(rect.right_center() - vec2(6.0, 0.0), Align2::RIGHT_CENTER, "Timeline", FontId::monospace(11.0), Color32::from_gray(140));
                } else {
                    let thumb = tile_picture(rect);
                    p.rect_filled(thumb, 0.0, Color32::BLACK);
                    if let Some(pic) = tl_thumb(i) {
                        paint_fit(&p, &pic, thumb);
                    }
                    let badge = Rect::from_min_size(thumb.left_bottom() - vec2(-3.0, 19.0), vec2(22.0, 16.0));
                    p.rect_filled(badge, 0.0, Color32::from_black_alpha(190));
                    icon(badge.center(), 7.0);
                    round_stroke(&p, thumb, 3.0, if open { Stroke::new(1.5, ACCENT) } else { Stroke::new(1.0, Color32::from_gray(if resp.hovered() { 90 } else { 24 })) }, StrokeKind::Outside);
                    tile_name(&p, rect, &t.name, open);
                }
                if open && list {
                    round_stroke(&p, rect.shrink(1.0), 3.2, Stroke::new(1.0, Color32::from_gray(90)), StrokeKind::Inside);
                }
                let resp = resp.on_hover_text(&label);
                resp.dnd_set_drag_payload(DragTimeline(i));
                if resp.double_clicked() {
                    tl_action = Some((i, TlAct::Open));
                }
                resp.context_menu(|ui| {
                    if ui.button("Open Timeline").clicked() {
                        tl_action = Some((i, TlAct::Open));
                    }
                    if ui.button("Duplicate Timeline").clicked() {
                        tl_action = Some((i, TlAct::Duplicate));
                    }
                    if ui.button("Rename Timeline…").clicked() {
                        tl_action = Some((i, TlAct::Rename));
                    }
                    if ui.button("Timeline Settings…").on_hover_text("Its resolution and frame rate").clicked() {
                        tl_action = Some((i, TlAct::Settings));
                    }
                    ui.menu_button("Move to Bin", |ui| {
                        if let Some(b) = self.bin_menu(ui, self.timelines[i].bin) {
                            tl_action = Some((i, TlAct::Move(b)));
                        }
                    });
                    ui.separator();
                    if ui.add_enabled(self.timelines.len() > 1, egui::Button::new("Delete Timeline")).clicked() {
                        tl_action = Some((i, TlAct::Delete));
                    }
                });
            };
            let mut show = |ui: &mut egui::Ui, i: usize, resp: egui::Response, rect: Rect| {
                resp.dnd_set_drag_payload(DragMedia(with(i)));
                if picking.is_some_and(|b| b.intersects(rect)) {
                    boxed.push(i);
                }
                if resp.clicked() {
                    action = Some((i, if range { Act::Range } else if add { Act::Toggle } else { Act::Select }));
                }
                if resp.double_clicked() {
                    action = Some((i, Act::Open));
                }
                let m = &self.media[i];
                if chosen.contains(&i) {
                    let r = if list { rect.shrink(1.0) } else { tile_picture(rect) };
                    round_stroke(ui.painter(), r, 3.0, Stroke::new(1.5, ACCENT), StrokeKind::Outside);
                }
                resp.context_menu(|ui| {
                    if ui.button("Append to Timeline").clicked() {
                        action = Some((i, Act::Append));
                    }
                    if ui.button("Open in Source Viewer").clicked() {
                        action = Some((i, Act::Source));
                    }
                    if ui.button("New Timeline from Selected Clips…").on_hover_text("The clips picked, one after the other in the order shown").clicked() {
                        action = Some((i, Act::NewTimeline));
                    }
                    ui.menu_button("Move to Bin", |ui| {
                        if let Some(b) = self.bin_menu(ui, m.bin) {
                            action = Some((i, Act::Move(b)));
                        }
                    });
                    if ui.button("Reveal in File Explorer").clicked() {
                        App::reveal(&m.path);
                    }
                    let skimmed = self.skim.as_ref().is_some_and(|s| s.path == m.path);
                    if skimmed && ui.add(egui::Button::new("Set Poster Frame").shortcut_text(self.keymap.label("poster"))).on_hover_text("The frame you moved to becomes the clip's picture").clicked() {
                        action = Some((i, Act::Poster(true)));
                    }
                    if m.meta.poster.is_some() && ui.add(egui::Button::new("Clear Poster Frame").shortcut_text(self.keymap.label("clear_poster"))).clicked() {
                        action = Some((i, Act::Poster(false)));
                    }
                    ui.separator();
                    if ui.button("Relink Selected Clips…").on_hover_text("Find the clips' files, by name, in a folder you pick. Edits stay as they are").clicked() {
                        action = Some((i, Act::Relink));
                    }
                    if ui.button("Replace Clip's File…").on_hover_text("Use another file for this clip, everywhere it's used. Edits stay as they are").clicked() {
                        action = Some((i, Act::Replace));
                    }
                    ui.separator();
                    if ui.button("Remove from Media Pool…").clicked() {
                        action = Some((i, Act::Remove));
                    }
                });
            };
            if self.pool_list_view {
                for &i in &items {
                    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::click_and_drag());
                    let m = &self.media[i];
                    let p = ui.painter_at(rect);
                    if resp.hovered() {
                        round_fill(&p, rect, 3.2, Color32::from_gray(45));
                    }
                    let color = if m.offline { Color32::from_rgb(220, 90, 80) } else { Color32::from_gray(220) };
                    let cols = columns(rect);
                    let end = cols.first().map_or(rect.right(), |c| c.2 - COLUMNS[0].2);
                    p.with_clip_rect(Rect::from_x_y_ranges(rect.left()..=end, rect.y_range())).text(rect.left_center() + vec2(6.0, 0.0), Align2::LEFT_CENTER, &m.name, FontId::proportional(12.0), color);
                    for (col, _, x) in cols {
                        let text = match (&m.info, col) {
                            (i, Sort::Duration) => if i.still { "Still".into() } else { fps.timecode(i.duration) },
                            (_, Sort::Used) => self.uses(i).to_string(),
                            (i, _) if !i.has_video() => if col == Sort::Resolution { "Audio".into() } else { String::new() },
                            (i, Sort::Resolution) => format!("{}×{}", i.width, i.height),
                            (i, _) => if i.still { String::new() } else { format!("{:.3}", i.fps.0 as f64 / i.fps.1.max(1) as f64).trim_end_matches('0').trim_end_matches('.').into() },
                        };
                        p.text(pos2(x, rect.center().y), Align2::RIGHT_CENTER, text, FontId::monospace(11.0), Color32::from_gray(140));
                    }
                    bars(&p, i, Rect::from_min_max(rect.left_bottom() - vec2(0.0, 2.0), rect.max));
                    show(ui, i, resp, rect);
                }
                for &i in &tls {
                    draw_tl(ui, i);
                }
            } else {
                ui.horizontal_wrapped(|ui| {
                    for &i in &items {
                        let (rect, resp) = ui.allocate_exact_size(TILE, Sense::click_and_drag());
                        let m = &self.media[i];
                        let p = ui.painter_at(rect);
                        let thumb = tile_picture(rect);
                        p.rect_filled(thumb, 0.0, if resp.hovered() { Color32::from_gray(24) } else { Color32::BLACK });
                        // Moving over a clip goes through it.
                        let over = resp.hover_pos().filter(|_| !held && m.info.has_video() && !m.info.still && !m.offline && m.info.duration > 0);
                        if let Some(at) = over {
                            skim = Some((i, (at.x - thumb.left()) / thumb.width()));
                        }
                        let live = self.skim.as_ref().filter(|s| over.is_some() && s.path == m.path).and_then(|s| s.picture.as_ref());
                        if let Some(t) = live.or(m.thumb.as_ref()) {
                            paint_fit(&p, t, thumb);
                            if let Some(at) = over {
                                p.vline(at.x.clamp(thumb.left(), thumb.right()), thumb.y_range(), Stroke::new(1.0, ACCENT));
                            }
                        } else if !m.info.has_video() {
                            p.text(thumb.center(), Align2::CENTER_CENTER, "🔊", FontId::proportional(28.0), Color32::from_gray(150));
                        }
                        if m.offline {
                            round_fill(&p, thumb, 3.2, Color32::from_rgba_unmultiplied(150, 30, 30, 170));
                            p.text(thumb.center(), Align2::CENTER_CENTER, "Media Offline", FontId::proportional(12.0), Color32::WHITE);
                        }
                        if m.info.has_audio && m.info.has_video() {
                            paint_icon(&p, "sound", thumb.left_bottom() + vec2(11.0, -11.0), 5.0, Color32::from_gray(225));
                        }
                        bars(&p, i, Rect::from_min_max(thumb.left_bottom() - vec2(0.0, 4.0), thumb.max));
                        let length = if m.info.still { "Still".into() } else { fps.timecode(m.info.duration) };
                        let resp = resp.on_hover_text(format!("{}\n{length}", m.name));
                        tile_name(&p, rect, &m.name, chosen.contains(&i));
                        show(ui, i, resp, rect);
                    }
                    for &i in &tls {
                        draw_tl(ui, i);
                    }
                });
            }
        });

        self.skim_to(skim, ui.ctx());
        if let Some(b) = picking {
            let p = ui.painter_at(area);
            p.rect(b, 0.0, Color32::from_white_alpha(14), Stroke::new(1.0, Color32::from_gray(170)), StrokeKind::Inside);
            let before = &self.pool_box.as_ref().unwrap().1;
            self.pool_sel = before.iter().copied().filter(|i| !boxed.contains(i)).chain(boxed.iter().copied()).collect();
            self.selected_media = self.pool_sel.last().copied();
            if !ui.input(|i| i.pointer.primary_down()) {
                self.pool_box = None;
            }
        }

        if let Some((i, what)) = tl_action {
            match what {
                TlAct::Open => {
                    self.switch_timeline(i);
                    if page == Page::Media {
                        self.page = Page::Edit;
                    }
                }
                TlAct::Duplicate => self.duplicate_timeline(i),
                TlAct::Rename => self.ask_timeline(i, false),
                TlAct::Settings => self.ask_timeline(i, true),
                TlAct::Move(b) => self.timelines[i].bin = b,
                TlAct::Delete => self.ask_delete_timeline(i),
            }
        }
        let Some((i, what)) = action else { return };
        match what {
            Act::Toggle => {
                self.pool_sel = chosen;
                match self.pool_sel.iter().position(|&s| s == i) {
                    Some(at) => {
                        self.pool_sel.remove(at);
                    }
                    None => self.pool_sel.push(i),
                }
                self.selected_media = self.pool_sel.last().copied();
                self.selection.clear();
            }
            Act::Range => {
                let from = self.selected_media.and_then(|s| items.iter().position(|&i| i == s));
                let to = items.iter().position(|&s| s == i).unwrap_or(0);
                let from = from.unwrap_or(to);
                self.pool_sel = items[from.min(to)..=from.max(to)].to_vec();
                self.selected_media = Some(items[from]); // the next Shift+click starts from here too
                self.selection.clear();
            }
            Act::NewTimeline => self.ask_new_timeline(with(i)),
            Act::Select => {
                self.selected_media = Some(i);
                self.pool_sel.clear();
                self.selection.clear();
                if page == Page::Media {
                    self.load_source(self.media[i].path.clone());
                }
            }
            Act::Open | Act::Source => {
                self.selected_media = Some(i);
                self.source_focus = true;
                self.load_source(self.media[i].path.clone());
                if page == Page::Compose {
                    self.page = Page::Edit; // the source viewer is there
                }
            }
            Act::Append => with(i).into_iter().for_each(|i| self.append_clip(i)),
            Act::Move(b) => with(i).into_iter().for_each(|i| self.media[i].bin = b),
            Act::Poster(on) => self.set_poster(i, on),
            Act::Relink => self.pick_relink(with(i)),
            Act::Replace => {
                let dir = self.media[i].path.parent().filter(|d| d.is_dir()).map(|d| d.to_path_buf());
                let pick = rfd::FileDialog::new().add_filter("All media", &super::all_exts());
                if let Some(p) = dir.into_iter().fold(pick, |d, at| d.set_directory(at)).pick_file() {
                    self.replace_file(i, p);
                }
            }
            Act::Remove => self.dialog = Some(Dialog::RemoveMedia(with(i))),
        }
    }
}

/// Where `v` sits in `lo..=hi` as 0..1 (a log scale spreads small values out).
fn dial_pos(v: f32, lo: f32, hi: f32, log: bool) -> f32 {
    if log { (v.max(lo).ln() - lo.ln()) / (hi.ln() - lo.ln()) } else { (v - lo) / (hi - lo) }.clamp(0.0, 1.0)
}

fn dial_value(n: f32, lo: f32, hi: f32, log: bool) -> f32 {
    let n = n.clamp(0.0, 1.0);
    if log { (lo.ln() + n * (hi.ln() - lo.ln())).exp() } else { lo + n * (hi - lo) }
}

/// A parameter row: grey label, a thin track with a round knob (drag it or click the track; Shift
/// for fine, double-click sets `default`) and a value box to drag finely
/// or type into.
pub fn dial(ui: &mut egui::Ui, label: &str, v: &mut f32, range: std::ops::RangeInclusive<f32>, log: bool, default: f32) -> egui::Response {
    let (lo, hi) = (*range.start(), *range.end());
    ui.horizontal(|ui| {
        // Labels line up in a 96 px column; in narrow spots they take only their own width.
        let font = FontId::proportional(11.5);
        let text_w = ui.painter().layout_no_wrap(label.to_string(), font.clone(), Color32::WHITE).size().x + 8.0;
        let label_w = text_w.max(match ui.available_width() {
            w if w < 180.0 => 0.0,
            w if w < 300.0 => 76.0,
            _ => 96.0,
        });
        let (lr, _) = ui.allocate_exact_size(vec2(label_w, 18.0), Sense::hover());
        ui.painter().text(lr.right_center() - vec2(4.0, 0.0), Align2::RIGHT_CENTER, label, font, Color32::from_gray(160));
        let w = (ui.available_width() - 64.0).clamp(40.0, 120.0);
        let (rect, mut track) = ui.allocate_exact_size(vec2(w, 18.0), Sense::click_and_drag());
        let (x0, x1) = (rect.left() + 6.0, rect.right() - 6.0);
        let fine = ui.input(|i| i.modifiers.shift);
        if track.dragged() && fine {
            let n = dial_pos(*v, lo, hi, log) + track.drag_delta().x / (x1 - x0) * 0.1;
            *v = dial_value(n, lo, hi, log);
            track.mark_changed();
        } else if (track.dragged() || track.clicked())
            && let Some(p) = track.interact_pointer_pos()
        {
            *v = dial_value((p.x - x0) / (x1 - x0), lo, hi, log);
            track.mark_changed();
        }
        if track.double_clicked() {
            *v = default;
            track.mark_changed();
        }
        let p = ui.painter();
        let y = rect.center().y;
        p.line_segment([pos2(x0, y), pos2(x1, y)], Stroke::new(1.0, Color32::from_gray(12)));
        let kx = x0 + dial_pos(*v, lo, hi, log) * (x1 - x0);
        let hot = track.hovered() || track.dragged();
        p.circle_filled(pos2(kx, y), 4.5, Color32::from_gray(if hot { 215 } else { 150 }));
        let speed = if log { (*v).abs().max(lo) * 0.005 } else { (hi - lo) / 1000.0 } as f64;
        let num = ui.add_sized([56.0, 18.0], egui::DragValue::new(v).speed(speed).range(lo..=hi).max_decimals(3));
        track.on_hover_text("Drag or click (Shift: fine) · double-click resets") | num
    })
    .inner
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dial_maps_values_both_ways() {
        assert_eq!(dial_pos(0.0, -1.0, 1.0, false), 0.5);
        assert_eq!(dial_value(0.75, 0.0, 2.0, false), 1.5);
        assert!((dial_pos(0.1, 0.01, 1.0, true) - 0.5).abs() < 1e-5, "log: 0.1 is halfway between 0.01 and 1");
        assert!((dial_value(dial_pos(0.37, 0.01, 1.0, true), 0.01, 1.0, true) - 0.37).abs() < 1e-5);
        assert_eq!(dial_value(1.4, 0.0, 2.0, false), 2.0, "turning past the end stops at the end");
    }

    #[test]
    fn nodes_snap_to_the_nearest_grid_point() {
        assert_eq!((snap(35.0), snap(37.0), snap(-13.0)), (24.0, 48.0, -24.0));
    }
}
