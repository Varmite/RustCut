//! The project manager shown at launch: create, open, rename, delete, import and export projects.

use eframe::egui::{self, Align, Align2, Color32, FontId, Layout, Rect, RichText, Sense, Stroke, StrokeKind, pos2, vec2};

use super::widgets::{ago, empty_state, round_fill, round_stroke, tool_button};
use super::{ACCENT, App, Dialog};
use crate::project::{EXT, OLD_EXT};

/// The app's mark, `2 * r` high: a play button dissolving on its left, as in the icon (tools/icon.py).
pub fn logo(p: &egui::Painter, center: egui::Pos2, r: f32) {
    let at = |u: f32, side: f32| center + vec2((u - 0.5) * 1.87 * r, side * (1.0 - u) * r);
    for (a, b) in [(0.0, 0.10), (0.21, 0.40), (0.51, 1.0)] {
        let mut strip = vec![at(a, -1.0), at(b, -1.0), at(b, 1.0), at(a, 1.0)];
        strip.dedup(); // the tip is one point; twice, it would be drawn as a spike
        p.add(egui::Shape::convex_polygon(strip, ACCENT, Stroke::NONE));
    }
}

enum Act {
    Open(String),
    Rename(String),
    Delete(String),
    Export(String),
    Backups(String),
    New,
}

impl App {
    pub(super) fn manager_ui(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        egui::Panel::top("pm-title").exact_size(44.0).show(ui, |ui| {
            let r = ui.max_rect();
            let p = ui.painter();
            let title = "RustCut";
            let w = p.layout_no_wrap(title.into(), FontId::proportional(16.0), Color32::WHITE).size().x;
            logo(p, pos2(r.center().x - w / 2.0 - 16.0, r.center().y), 7.0);
            p.text(r.center(), Align2::CENTER_CENTER, title, FontId::proportional(16.0), Color32::WHITE);
            ui.horizontal_centered(|ui| {
                ui.label(RichText::new("Local Projects").strong()).on_hover_text(format!("Library folder: {}", self.library.root.display()));
            });
        });
        egui::Panel::top("pm-tools").exact_size(36.0).show(ui, |ui| {
            ui.horizontal_centered(|ui| {
                ui.strong("Projects");
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.add(egui::TextEdit::singleline(&mut self.manager.search).hint_text("🔍 Search").desired_width(160.0));
                    if tool_button(ui, "📋", self.manager.list_view, "List view").clicked() {
                        self.manager.list_view = true;
                    }
                    if tool_button(ui, "▦", !self.manager.list_view, "Thumbnail view").clicked() {
                        self.manager.list_view = false;
                    }
                    if tool_button(ui, "ℹ", self.manager.details, "Show project details").clicked() {
                        self.manager.details = !self.manager.details;
                    }
                    let sort = if self.manager.by_name { "Sort: Name" } else { "Sort: Last modified" };
                    if ui.add(egui::Button::new(sort).frame_when_inactive(false)).clicked() {
                        self.manager.by_name = !self.manager.by_name;
                    }
                    if !self.manager.list_view {
                        ui.add(egui::Slider::new(&mut self.manager.tile, 150.0..=360.0).show_value(false)).on_hover_text("Thumbnail size");
                    }
                    if tool_button(ui, "🔄", false, "Refresh").clicked() {
                        self.refresh_projects(&ctx);
                    }
                });
            });
        });

        let selected = self.manager.selected.clone();
        let mut act: Option<Act> = None;
        egui::Panel::bottom("pm-buttons").exact_size(52.0).show(ui, |ui| {
            ui.horizontal_centered(|ui| {
                let wide = |t: &str| egui::Button::new(t).min_size(vec2(110.0, 28.0));
                if ui.add_enabled(selected.is_some(), wide("Export")).on_hover_text("Save the selected project to a file").clicked() {
                    act = selected.clone().map(Act::Export);
                }
                if ui.add(wide("Import")).on_hover_text("Add a project from an exported file").clicked()
                    && let Some(path) = rfd::FileDialog::new().add_filter("Project", &[EXT, OLD_EXT]).pick_file()
                {
                    match self.library.import(&path) {
                        Ok(id) => {
                            self.refresh_projects(&ctx);
                            self.manager.selected = Some(id);
                        }
                        Err(e) => self.status = format!("Couldn't import the project: {e}"),
                    }
                }
                ui.label(RichText::new(&self.status).weak());
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.add_enabled(selected.is_some(), wide("Open")).clicked() {
                        act = selected.clone().map(Act::Open);
                    }
                    if ui.add(wide("New Project")).clicked() {
                        act = Some(Act::New);
                    }
                });
            });
        });

        egui::CentralPanel::default().show(ui, |ui| {
            let needle = self.manager.search.to_lowercase();
            let mut shown: Vec<usize> = (0..self.manager.entries.len()).filter(|&i| self.manager.entries[i].project.name.to_lowercase().contains(&needle)).collect();
            if self.manager.by_name {
                shown.sort_by_key(|&i| self.manager.entries[i].project.name.to_lowercase());
            }
            if ui.input(|i| i.key_pressed(egui::Key::Enter)) && self.dialog.is_none() {
                act = selected.clone().filter(|id| shown.iter().any(|&i| self.manager.entries[i].id == *id)).map(Act::Open);
            }
            egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                ui.add_space(14.0);
                if self.manager.list_view {
                    self.project_rows(ui, &shown, &mut act);
                } else {
                    self.project_tiles(ui, &shown, &mut act);
                }
                if shown.is_empty() && !needle.is_empty() {
                    let r = ui.max_rect();
                    empty_state(ui, r, "No matching projects", "Clear the search to see all projects");
                }
            });
        });

        match act {
            Some(Act::New) => self.dialog = Some(Dialog::NewProject(self.library.unique_name("Untitled Project"))),
            Some(Act::Open(id)) => self.open_project(&id, &ctx),
            Some(Act::Rename(id)) => {
                let name = self.manager.entries.iter().find(|e| e.id == id).map(|e| e.project.name.clone()).unwrap_or_default();
                self.dialog = Some(Dialog::RenameProject { id, name });
            }
            Some(Act::Delete(id)) => {
                let name = self.manager.entries.iter().find(|e| e.id == id).map(|e| e.project.name.clone()).unwrap_or_default();
                self.dialog = Some(Dialog::DeleteProject { id, name });
            }
            Some(Act::Export(id)) => {
                let name = self.manager.entries.iter().find(|e| e.id == id).map(|e| e.project.name.clone()).unwrap_or_default();
                if let Some(dest) = rfd::FileDialog::new().add_filter("Project", &[EXT]).set_file_name(format!("{name}.{EXT}")).save_file() {
                    self.status = match self.library.export(&id, &dest) {
                        Ok(()) => format!("Exported to {}", dest.display()),
                        Err(e) => format!("Couldn't export: {e}"),
                    };
                }
            }
            Some(Act::Backups(id)) => self.show_backups(&id),
            None => {}
        }
    }

    pub(super) fn show_backups(&mut self, id: &str) {
        let of = |(t, path): (u64, std::path::PathBuf)| {
            let p: crate::project::Project = serde_json::from_slice(&std::fs::read(&path).ok()?).ok()?;
            let clips = p.timeline.clip_count() + p.timelines.iter().map(|t| t.timeline.clip_count()).sum::<usize>();
            Some((format!("{} · {clips} clips on {} timeline(s)", ago(t), p.timelines.len().max(1)), path))
        };
        self.dialog = Some(Dialog::Backups { id: id.into(), list: self.library.backups(id).into_iter().filter_map(of).collect() });
    }

    fn project_menu(ui: &mut egui::Ui, id: &str, act: &mut Option<Act>) {
        if ui.button("Open").clicked() {
            *act = Some(Act::Open(id.into()));
        }
        if ui.button("Rename…").clicked() {
            *act = Some(Act::Rename(id.into()));
        }
        if ui.button("Export…").clicked() {
            *act = Some(Act::Export(id.into()));
        }
        if ui.button("Project Backups…").clicked() {
            *act = Some(Act::Backups(id.into()));
        }
        ui.separator();
        if ui.button("Delete…").clicked() {
            *act = Some(Act::Delete(id.into()));
        }
    }

    fn project_tiles(&mut self, ui: &mut egui::Ui, shown: &[usize], act: &mut Option<Act>) {
        let w = self.manager.tile;
        let thumb_size = vec2(w, w * 9.0 / 16.0);
        let tile_size = thumb_size + vec2(0.0, if self.manager.details { 48.0 } else { 30.0 });
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(28.0, 22.0);
            ui.add_space(16.0);
            // "New project" tile.
            let (rect, resp) = ui.allocate_exact_size(tile_size, Sense::click());
            let thumb = Rect::from_min_size(rect.min, thumb_size);
            let p = ui.painter_at(rect);
            round_fill(&p, thumb, 6.4, Color32::from_gray(if resp.hovered() { 58 } else { 50 }));
            logo(&p, thumb.center(), thumb.height() * 0.13);
            p.circle_filled(thumb.center() + vec2(thumb.height() * 0.2, thumb.height() * 0.12), thumb.height() * 0.09, Color32::from_gray(80));
            p.text(thumb.center() + vec2(thumb.height() * 0.2, thumb.height() * 0.12), Align2::CENTER_CENTER, "+", FontId::proportional(thumb.height() * 0.15), Color32::WHITE);
            p.text(pos2(thumb.center().x, thumb.bottom() + 14.0), Align2::CENTER_CENTER, "New Project", FontId::proportional(13.0), Color32::WHITE);
            if resp.clicked() {
                *act = Some(Act::New);
            }

            for &i in shown {
                let e = &self.manager.entries[i];
                let (rect, resp) = ui.allocate_exact_size(tile_size, Sense::click());
                let thumb = Rect::from_min_size(rect.min, thumb_size);
                let p = ui.painter_at(rect.expand(2.0));
                round_fill(&p, thumb, 6.4, Color32::from_gray(24));
                match self.manager.thumbs.get(&e.id) {
                    Some(t) => crate::monitor::paint_fit(&p, t, thumb),
                    None => logo(&p, thumb.center(), thumb.height() * 0.1),
                }
                let selected = self.manager.selected.as_deref() == Some(&e.id);
                if selected || resp.hovered() {
                    let color = if selected { ACCENT } else { Color32::from_gray(90) };
                    round_stroke(&p, thumb, 6.4, Stroke::new(2.0, color), StrokeKind::Outside);
                }
                let name_color = if selected { Color32::WHITE } else { Color32::from_gray(170) };
                p.text(pos2(thumb.center().x, thumb.bottom() + 14.0), Align2::CENTER_CENTER, &e.project.name, FontId::proportional(13.0), name_color);
                if self.manager.details {
                    let info = format!("{} · {} clips · {}", ago(e.project.modified), e.project.media.iter().filter(|m| !crate::decode::is_made(&m.path)).count(), e.project.timeline.clip_count());
                    p.text(pos2(thumb.center().x, thumb.bottom() + 34.0), Align2::CENTER_CENTER, info, FontId::proportional(11.0), Color32::from_gray(120));
                }
                if resp.clicked() {
                    self.manager.selected = Some(e.id.clone());
                }
                if resp.double_clicked() {
                    *act = Some(Act::Open(e.id.clone()));
                }
                let id = e.id.clone();
                resp.context_menu(|ui| Self::project_menu(ui, &id, act));
            }
        });
    }

    fn project_rows(&mut self, ui: &mut egui::Ui, shown: &[usize], act: &mut Option<Act>) {
        for &i in shown {
            let e = &self.manager.entries[i];
            let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 46.0), Sense::click());
            let p = ui.painter_at(rect);
            let selected = self.manager.selected.as_deref() == Some(&e.id);
            if selected || resp.hovered() {
                round_fill(&p, rect, 4.8, if selected { Color32::from_rgb(70, 48, 32) } else { Color32::from_gray(40) });
            }
            let thumb = Rect::from_min_size(rect.min + vec2(16.0, 4.0), vec2(68.0, 38.0));
            round_fill(&p, thumb, 3.2, Color32::from_gray(24));
            if let Some(t) = self.manager.thumbs.get(&e.id) {
                crate::monitor::paint_fit(&p, t, thumb);
            }
            p.text(pos2(thumb.right() + 14.0, rect.center().y), Align2::LEFT_CENTER, &e.project.name, FontId::proportional(14.0), Color32::WHITE);
            let info = format!("{} clips · {} on timeline · modified {}", e.project.media.iter().filter(|m| !crate::decode::is_made(&m.path)).count(), e.project.timeline.clip_count(), ago(e.project.modified));
            p.text(pos2(rect.right() - 16.0, rect.center().y), Align2::RIGHT_CENTER, info, FontId::proportional(12.0), Color32::from_gray(130));
            if resp.clicked() {
                self.manager.selected = Some(e.id.clone());
            }
            if resp.double_clicked() {
                *act = Some(Act::Open(e.id.clone()));
            }
            let id = e.id.clone();
            resp.context_menu(|ui| Self::project_menu(ui, &id, act));
        }
        if shown.is_empty() {
            ui.weak("    No projects yet. Click New Project to start.");
        }
    }
}
