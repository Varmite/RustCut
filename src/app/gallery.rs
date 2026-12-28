//! Color page, left of the nodes: stills (a picture with its grade, to use on other clips), LUTs, or the media pool.

use eframe::egui::{self, Align2, Color32, FontId, Rect, Sense, Stroke, StrokeKind, TextureOptions, pos2, vec2};

use super::widgets::{empty_state, pane, bare, pressed_in, round_stroke, title, tool_button};
use super::{ACCENT, App, Page};
use crate::grade::Grade;
use crate::monitor::paint_fit;
use crate::player::Frame;
use crate::project::{Still, Thumb};

#[derive(Clone, Copy, PartialEq)]
pub enum Style {
    Vertical,
    Horizontal,
    Mix,
}

const STYLES: [(Style, &str); 3] = [(Style::Vertical, "Vertical"), (Style::Horizontal, "Horizontal"), (Style::Mix, "Mix")];

/// The selected still shown over part of the viewer's picture.
// shortcut: no Difference or Alpha styles, which need the two pictures worked on together; add them if missed.
pub struct Wipe {
    pub on: bool,
    /// Where the split is, 0..1 (Mix: how much of the still shows).
    pub at: f32,
    style: Style,
    /// The still on the other side.
    pub swap: bool,
    /// The split is being dragged.
    held: bool,
    /// The still's big picture, by its small one.
    tex: Option<(String, egui::TextureHandle)>,
}

impl Default for Wipe {
    fn default() -> Self {
        Self { on: false, at: 0.5, style: Style::Vertical, swap: false, held: false, tex: None }
    }
}

/// A frame made small, as RGB hex.
fn shrink(f: &Frame) -> ([usize; 2], String) {
    let k = (144.0 / f.width.max(f.height).max(1) as f32).min(1.0);
    let [w, h] = [f.width, f.height].map(|s| ((s as f32 * k) as usize).max(1));
    let px = (0..h).flat_map(|y| (0..w).map(move |x| (y * f.height / h) * f.width + x * f.width / w));
    ([w, h], px.flat_map(|i| [f.rgba[i * 4], f.rgba[i * 4 + 1], f.rgba[i * 4 + 2]]).map(|b| format!("{b:02x}")).collect())
}

fn picture(s: &Still) -> egui::ColorImage {
    let byte = |i: usize| s.picture.get(i * 2..i * 2 + 2).and_then(|h| u8::from_str_radix(h, 16).ok()).unwrap_or(0);
    // A damaged project mustn't ask for a huge picture.
    let [w, h] = s.size.map(|v| v.clamp(1, 144));
    egui::ColorImage::new([w, h], (0..w * h).map(|i| Color32::from_rgb(byte(i * 3), byte(i * 3 + 1), byte(i * 3 + 2))).collect())
}

impl App {
    /// A still's picture, as large as there is one, and how wide it is.
    pub(super) fn still_rgba(&self, s: &Still) -> (Vec<u8>, usize) {
        let big = self.open.as_ref().filter(|_| s.file != 0).and_then(|id| self.library.still(id, s.file));
        match big {
            Some(t) => (t.rgba, t.width),
            None => { let p = picture(s); (p.pixels.iter().flat_map(|c| c.to_array()).collect(), p.size[0]) }
        }
    }

    pub(super) fn gallery_ui(&mut self, ui: &mut egui::Ui, which: usize, g: &mut Grade, on: bool) {
        if let Some(inside) = pressed_in(ui, ui.max_rect()) {
            self.desk.in_stills = which == 0 && inside;
        }
        match which {
            1 => {
                egui::CentralPanel::default().frame(pane()).show(ui, |ui| self.luts_ui(ui, g, on));
            }
            2 => {
                egui::Panel::left("color-bins").resizable(true).default_size(150.0).frame(pane()).show(ui, |ui| self.bins_ui(ui));
                egui::CentralPanel::default().frame(bare().inner_margin(egui::Margin::symmetric(8, 0))).show(ui, |ui| self.pool_ui(ui, Page::Color));
            }
            _ => {
                egui::CentralPanel::default().frame(pane()).show(ui, |ui| self.stills_ui(ui, g, on));
            }
        }
    }

    /// Keep the picture at the playhead and its clip's grade.
    pub(super) fn grab_still(&mut self, g: &Grade) {
        let Some(f) = &self.timeline_mon.frame else { return };
        let made;
        let f = if self.color_highlight || self.grade_bypass || !self.timeline.burn.is_off() {
            // The viewer shows something else: make the picture as it renders.
            let (p, t, size, fps) = (self.clean_program(), self.timeline_mon.playhead, self.canvas().unwrap_or([1920, 1080]), self.fps());
            match std::thread::spawn(move || crate::player::still(&p, t, size.into(), fps)).join() {
                Ok(Ok(f)) => made = f,
                e => return self.status = format!("Couldn't grab a still{}", e.ok().and_then(Result::err).map_or(String::new(), |e| format!(": {e}"))),
            }
            &made
        } else {
            f
        };
        let (size, picture) = shrink(f);
        let n = 1 + self.stills.iter().filter_map(|s| s.label.strip_prefix("Still ")?.parse::<usize>().ok()).max().unwrap_or(0);
        // Without the bigger picture the still only wipes less sharply.
        let big = crate::player::shrink(f, f.width.max(f.height).div_ceil(1280).max(1));
        let big = Thumb { width: big.width, height: big.height, rgba: big.rgba };
        let file = self.open.as_ref().and_then(|id| self.library.keep_still(id, &big).ok()).unwrap_or(0);
        self.stills.push(Still { label: format!("Still {n}"), grade: g.clone().portable(), size, picture, file });
        self.still_sel.get_or_insert(self.stills.len() - 1);
    }

    pub(super) fn toggle_wipe(&mut self) {
        self.still_sel = self.still_sel.or(self.stills.len().checked_sub(1));
        self.desk.wipe.on = !self.desk.wipe.on && self.still_sel.is_some();
        if self.still_sel.is_none() {
            self.status = "Grab a still first, to compare the picture with".into();
        }
    }

    /// The wipe's button in the viewer's strip, and its settings while it's on.
    pub(super) fn wipe_buttons(&mut self, ui: &mut egui::Ui) {
        let tip = format!("Wipe ({}): compare the picture with the selected still. Drag the split in the viewer", self.keymap.label("wipe"));
        if tool_button(ui, "wipe", self.desk.wipe.on, &tip).clicked() {
            self.toggle_wipe();
        }
        let w = &mut self.desk.wipe;
        if w.on {
            let name = STYLES.iter().find(|s| s.0 == w.style).map_or("", |s| s.1);
            ui.menu_button(name, |ui| {
                for (style, name) in STYLES {
                    ui.selectable_value(&mut w.style, style, name);
                }
                ui.checkbox(&mut w.swap, "Swap Sides");
            });
        }
    }

    /// The split is being dragged, by the split itself: it goes before a window or picker under it.
    pub(super) fn wipe_grab(&mut self, ui: &egui::Ui, resp: &egui::Response, img: Rect) -> bool {
        let w = &mut self.desk.wipe;
        let line = match w.style {
            _ if !w.on => return false,
            Style::Vertical => img.left() + w.at * img.width(),
            Style::Horizontal => img.top() + w.at * img.height(),
            Style::Mix => f32::INFINITY,
        };
        let off = |p: egui::Pos2| if w.style == Style::Horizontal { p.y - line } else { p.x - line }.abs();
        let (pressed, down) = ui.input(|i| (i.pointer.primary_pressed(), i.pointer.primary_down()));
        let near = resp.hover_pos().is_some_and(|p| off(p) < 7.0);
        w.held = down && (w.held || pressed && near);
        if near || w.held {
            ui.ctx().set_cursor_icon(if w.style == Style::Horizontal { egui::CursorIcon::ResizeVertical } else { egui::CursorIcon::ResizeHorizontal });
        }
        w.held
    }

    /// Draw the wipe over the picture (in `img`) and move its split. On screen only: scopes, stills and renders never
    /// see it. `free`: a drag here isn't for a window, picker or mask, so it's for the split.
    pub(super) fn wipe_overlay(&mut self, ui: &egui::Ui, resp: &egui::Response, img: Rect, free: bool) {
        if !self.desk.wipe.on {
            return;
        }
        let Some(s) = self.still_sel.and_then(|i| self.stills.get(i)) else {
            self.desk.wipe.on = false;
            return;
        };
        let w = &mut self.desk.wipe;
        if w.tex.as_ref().is_none_or(|t| t.0 != s.picture) {
            let big = self.open.as_ref().filter(|_| s.file != 0).and_then(|id| self.library.still(id, s.file));
            let image = big.map_or_else(|| picture(s), |t| egui::ColorImage::from_rgba_unmultiplied([t.width, t.height], &t.rgba));
            w.tex = Some((s.picture.clone(), ui.ctx().load_texture("wipe", image, TextureOptions::LINEAR)));
        }
        let Some((_, tex)) = &w.tex else { return };
        w.held |= free && resp.drag_started_by(egui::PointerButton::Primary);
        if w.held && let Some(p) = resp.interact_pointer_pos() {
            let at = if w.style == Style::Horizontal { (p.y - img.top()) / img.height() } else { (p.x - img.left()) / img.width() };
            w.at = at.clamp(0.0, 1.0);
        }
        let split = img.min + vec2(w.at * img.width(), w.at * img.height());
        let mut part = img;
        match (w.style, w.swap) {
            (Style::Vertical, false) => part.max.x = split.x,
            (Style::Vertical, true) => part.min.x = split.x,
            (Style::Horizontal, false) => part.max.y = split.y,
            (Style::Horizontal, true) => part.min.y = split.y,
            (Style::Mix, _) => {}
        }
        let p = ui.painter().with_clip_rect(part);
        let line = Stroke::new(1.0, Color32::from_white_alpha(160));
        match w.style {
            Style::Mix => {
                let much = if w.swap { 1.0 - w.at } else { w.at };
                let size = tex.size_vec2();
                let size = size * (img.width() / size.x).min(img.height() / size.y);
                p.image(tex.id(), Rect::from_center_size(img.center(), size), Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE.gamma_multiply(much));
            }
            style => {
                p.rect_filled(img, 0.0, Color32::BLACK);
                paint_fit(&p, tex, img);
                let p = ui.painter();
                if style == Style::Vertical { p.vline(split.x, img.y_range(), line) } else { p.hline(img.x_range(), split.y, line) };
            }
        }
    }

    /// Save the active viewer's picture to a file, at its full size and as it's rendered.
    pub(super) fn export_still(&mut self, ctx: &egui::Context) {
        let source = self.source_active();
        let name = match &self.source {
            Some(p) if source => p.file_stem().map_or_else(String::new, |n| n.to_string_lossy().into_owned()),
            _ => self.timelines[self.current_tl].name.clone(),
        };
        let (mon, _, fps) = self.active_monitor();
        let name = format!("{} {}.png", super::deliver::clean_name(&name), fps.timecode(mon.playhead).replace(':', "-"));
        let pick = rfd::FileDialog::new().set_file_name(name).add_filter("PNG", &["png"]).add_filter("JPEG", &["jpg", "jpeg"]).add_filter("TIFF", &["tif", "tiff"]);
        if let Some(path) = pick.save_file() {
            self.save_still(path, ctx);
        }
    }

    pub(super) fn save_still(&mut self, path: std::path::PathBuf, ctx: &egui::Context) {
        if self.media.iter().any(|m| crate::export::same_file(&m.path, &path)) {
            return self.status = "That file is a clip in the media pool; pick another name".into();
        }
        let source = self.source_active();
        let size = if source { self.source_info().map(|i| [i.width, i.height]) } else { self.canvas() };
        let output = self.output_program();
        let (mon, program, fps) = self.active_monitor();
        let program = if source { program } else { output };
        let (t, [w, h]) = (mon.playhead, size.filter(|s| s[0] > 0 && s[1] > 0).unwrap_or([1920, 1080]));
        self.status = "Saving the picture…".into();
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            let done = crate::enhance::finished(|| crate::player::still(&program, t, (w, h), fps)).and_then(|f| crate::decode::save_picture(&path, f.width, f.height, &f.rgba).map_err(|e| e.message()));
            let _ = tx.send(super::Msg::Note(done.map_or_else(|e| format!("Couldn't save the picture: {e}"), |_| format!("Saved {}", path.display()))));
            ctx.request_repaint();
        });
    }

    fn stills_ui(&mut self, ui: &mut egui::Ui, g: &mut Grade, on: bool) {
        self.still_sel = self.still_sel.filter(|&i| i < self.stills.len());
        let (mut apply, mut delete) = (None, None);
        title(ui, "Gallery", |ui| {
            if ui.add_enabled_ui(on, |ui| tool_button(ui, "still", false, "Grab a still: keep this picture and its grade")).inner.clicked() {
                self.grab_still(g);
            }
            ui.add_enabled_ui(on && self.still_sel.is_some(), |ui| {
                if ui.button("Apply Grade").on_hover_text("Give the selected still's grade to the clip, or to every clip picked in the strip (or middle-click the still)").clicked() {
                    apply = self.still_sel;
                }
            });
        });
        ui.add_space(6.0);
        if self.stills.is_empty() {
            let r = ui.available_rect_before_wrap();
            return empty_state(ui, r, "No stills created", "Right-click the viewer ▸ Grab Still");
        }
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                for i in 0..self.stills.len() {
                    let (rect, resp) = ui.allocate_exact_size(vec2(124.0, 90.0), Sense::click());
                    let s = &mut self.stills[i];
                    let tex = self.still_tex.entry(s.picture.clone()).or_insert_with(|| ui.ctx().load_texture("still", picture(s), TextureOptions::LINEAR));
                    let pic = Rect::from_min_size(rect.min, vec2(124.0, 70.0));
                    let p = ui.painter();
                    p.rect_filled(pic, 0.0, Color32::BLACK);
                    paint_fit(p, tex, pic);
                    let sel = self.still_sel == Some(i);
                    round_stroke(p, pic, 3.0, if sel { Stroke::new(1.5, ACCENT) } else { Stroke::new(1.0, Color32::from_gray(20)) }, StrokeKind::Outside);
                    p.with_clip_rect(rect).text(pos2(rect.center().x, rect.bottom() - 8.0), Align2::CENTER_CENTER, &s.label, FontId::proportional(11.0), Color32::from_gray(170));
                    if resp.clicked() {
                        self.still_sel = Some(i);
                    }
                    if resp.double_clicked() {
                        self.still_sel = Some(i);
                        self.desk.wipe.on = true;
                    }
                    if resp.middle_clicked() && on {
                        apply = Some(i);
                    }
                    let resp = resp.on_hover_text("Double-click: compare it with the picture in the viewer · middle-click: apply its grade");
                    resp.context_menu(|ui| {
                        ui.add(egui::TextEdit::singleline(&mut s.label).desired_width(140.0));
                        if ui.add_enabled(on, egui::Button::new("Apply Grade")).clicked() {
                            apply = Some(i);
                        }
                        if ui.add_enabled(on, egui::Button::new("Shot Match to This Still")).on_hover_text("Make the picked clips, or the one at the playhead, look like it: they get a node called Match that you can change").clicked() {
                            self.desk.like = Some(super::grading::Like::Still(i));
                        }
                        if ui.button("Delete Still").clicked() {
                            delete = Some(i);
                        }
                    });
                }
            });
        });
        if let Some(i) = apply {
            self.desk.give = Some((Default::default(), self.stills[i].grade.clone()));
        }
        if let Some(i) = delete {
            let s = self.stills.remove(i);
            if let Some(id) = self.open.as_ref().filter(|_| s.file != 0) {
                self.library.drop_still(id, s.file);
            }
            self.still_sel = None;
        }
    }

    /// The imported 3D LUTs: one click puts a LUT on the selected node.
    fn luts_ui(&mut self, ui: &mut egui::Ui, g: &mut Grade, on: bool) {
        let mut import = false;
        title(ui, "LUTs", |ui| import = ui.button("Import .cube…").clicked());
        let node = g.node_mut(self.color_node);
        if import && let Some(p) = rfd::FileDialog::new().add_filter("3D LUT", &["cube"]).pick_file() {
            match crate::lut::import(&p, &crate::lut::dir()) {
                Ok(n) => {
                    if on {
                        node.lut = Some(n);
                    }
                    // Pictures made while it was missing go by the same name.
                    crate::cache::CACHE.clear();
                    self.renderer.kick();
                    self.timeline_mon.again();
                    self.desk.forget();
                }
                Err(e) => self.status = format!("Can't use {}: {e}", p.display()),
            }
        }
        ui.add_space(4.0);
        ui.weak("Click one to put it on the selected node, after the node's other settings.");
        ui.add_enabled_ui(on, |ui| {
            egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                ui.selectable_value(&mut node.lut, None, "No LUT");
                if let Some(n) = node.lut.clone().filter(|n| crate::lut::get(n).is_none()) {
                    let _ = ui.selectable_label(true, format!("{n} (missing)"));
                }
                for n in crate::lut::list() {
                    ui.selectable_value(&mut node.lut, Some(n.clone()), n);
                }
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stills_keep_their_picture() {
        let rgba: Vec<u8> = (0..300 * 200).flat_map(|i| if i % 300 < 150 { [255, 0, 0, 255] } else { [0, 16, 255, 255] }).collect();
        let (size, picture_hex) = shrink(&Frame { width: 300, height: 200, rgba, on_gpu: false });
        let mut s = Still { label: String::new(), grade: Grade::default(), size, picture: picture_hex, file: 0 };
        let img = picture(&s);
        assert_eq!((img.size, img.pixels[0], img.pixels[143]), ([144, 96], Color32::from_rgb(255, 0, 0), Color32::from_rgb(0, 16, 255)));
        s.picture = "zz".into();
        s.size = [usize::MAX, 0];
        assert_eq!(picture(&s).size, [144, 1], "damaged files don't crash");
    }
}
