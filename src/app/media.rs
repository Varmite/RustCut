//! Media page: storage browser, source viewer, audio meters, metadata, bins and media pool.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use eframe::egui::{self, Align, Align2, Color32, FontId, Layout, Rect, RichText, Sense, Stroke, StrokeKind, pos2, vec2};

use super::widgets::{ago, bare, empty_state, format_size, meters, pane, round_fill, round_stroke, strip, title, tool_button};
use super::{ACCENT, App, DirItem, DragFiles, Page, Probe};
use crate::comp::{Node, Op};
use crate::decode::is_media;
use crate::monitor::{Fps, paint_fit};

/// Shortcut folders plus every drive, with its usage.
pub fn storage_roots() -> Vec<(PathBuf, String)> {
    let mut roots = Vec::new();
    if let Some(home) = std::env::var_os("USERPROFILE").map(PathBuf::from) {
        for sub in ["Videos", "Desktop", "Downloads"] {
            let p = home.join(sub);
            if p.is_dir() {
                roots.push((p.clone(), p.display().to_string()));
            }
        }
    }
    let mask = unsafe { windows::Win32::Storage::FileSystem::GetLogicalDrives() };
    for i in 0..26u8 {
        if mask & (1 << i) == 0 {
            continue;
        }
        let root = format!("{}:\\", (b'A' + i) as char);
        let (mut total, mut free) = (0u64, 0u64);
        let wide = windows::core::HSTRING::from(root.as_str());
        let ok = unsafe { windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(&wide, None, Some(&mut total), Some(&mut free)) }.is_ok();
        let label = if ok && total > 0 { format!("{root} (Usage: {}%)", 100 - free * 100 / total) } else { root.clone() };
        roots.push((PathBuf::from(root), label));
    }
    roots
}

pub fn hidden(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    meta.file_attributes() & 0x6 != 0 // FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM
}

fn name_of(p: &Path) -> String {
    p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned())
}

/// Files in `dir` (and with `deep` in every folder inside it) named like the `wanted` ones: pairs of wanted and
/// found. Of several with the same name, the one whose folders are named most like the old ones'. No file is found for
/// two of them: cameras give every card a C0001.
/// shortcut: stops after 200 000 files; raise it if someone's archive is bigger.
pub fn find_files(dir: &Path, wanted: &[PathBuf], deep: bool) -> Vec<(PathBuf, PathBuf)> {
    let alike = |a: &Path, b: &Path| a.components().rev().zip(b.components().rev()).take_while(|(a, b)| a.as_os_str().eq_ignore_ascii_case(b.as_os_str())).count();
    let mut best: std::collections::HashMap<&PathBuf, (usize, PathBuf)> = Default::default();
    let (mut dirs, mut left) = (vec![dir.to_path_buf()], 200_000);
    while let Some(d) = dirs.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let Ok(meta) = e.metadata() else { continue };
            let path = e.path();
            if meta.is_dir() {
                if deep && !hidden(&meta) {
                    dirs.push(path);
                }
                continue;
            }
            for w in wanted.iter().filter(|w| w.file_name().is_some_and(|n| n.eq_ignore_ascii_case(e.file_name()))) {
                let k = alike(w, &path);
                if best.get(w).is_none_or(|b| k > b.0) {
                    best.insert(w, (k, path.clone()));
                }
            }
            left -= 1;
            if left == 0 {
                dirs.clear();
                break;
            }
        }
    }
    let all: Vec<(&PathBuf, usize, PathBuf)> = best.into_iter().map(|(w, (k, p))| (w, k, p)).collect();
    let only = |(w, k, p): &&(&PathBuf, usize, PathBuf)| p.to_str().is_some() && !all.iter().any(|(w2, k2, p2)| p2 == p && w2 != w && k2 >= k);
    all.iter().filter(only).map(|(w, _, p)| ((*w).clone(), p.clone())).collect()
}

impl App {
    /// Ask for the folder where these pool items' files are now.
    pub(super) fn pick_relink(&mut self, which: Vec<usize>) {
        if let Some(dir) = rfd::FileDialog::new().set_title("Folder with the clips' files").pick_folder() {
            self.relink(&which, dir);
        }
    }

    /// Point pool items at the files of the same name in `dir`. If some aren't there, ask whether to look deeper.
    pub(super) fn relink(&mut self, which: &[usize], dir: PathBuf) {
        let wanted: Vec<PathBuf> = which.iter().map(|&i| self.media[i].path.clone()).collect();
        let found = find_files(&dir, &wanted, false);
        let missing: Vec<PathBuf> = wanted.into_iter().filter(|w| !found.iter().any(|(old, _)| old == w)).collect();
        self.apply_relink(found);
        if !missing.is_empty() {
            self.dialog = Some(super::Dialog::RelinkDeeper { dir, missing });
        }
    }

    pub(super) fn apply_relink(&mut self, mut found: Vec<(PathBuf, PathBuf)>) {
        // Another card's file of the same name, which its own clip has already.
        let all = found.len();
        found.retain(|(old, new)| !self.media.iter().any(|m| !m.offline && m.path == *new && m.path != *old));
        let taken = all - found.len();
        self.status = if taken > 0 { format!("Relinked {} file(s); {taken} more are other clips' files already: use Replace File for those", found.len()) } else if found.is_empty() { "No matching files found".into() } else { format!("Relinked {} file(s)", found.len()) };
        for (old, new) in found {
            for i in (0..self.media.len()).filter(|&i| self.media[i].path == old).collect::<Vec<_>>() {
                self.set_file(i, new.clone());
            }
        }
    }

    /// Use another file for a pool item, whatever it's called.
    pub(super) fn replace_file(&mut self, i: usize, new: PathBuf) {
        if new.to_str().is_none() {
            return self.status = format!("Can't use {}: rename it first, its name has a character that isn't valid", new.display());
        }
        let m = &mut self.media[i];
        if m.name.eq_ignore_ascii_case(&name_of(&m.path)) {
            m.name = name_of(&new);
        }
        self.status = format!("Replaced with {}", new.display());
        self.set_file(i, new);
    }

    /// Clips point at the pool item, so their edits, compositions and grades stay. Only a composition that shows
    /// another clip names its file: that's changed wherever there's one, copies and undo steps too.
    fn set_file(&mut self, i: usize, new: PathBuf) {
        let old = std::mem::replace(&mut self.media[i].path, new.clone());
        let steps = [&mut self.undo, &mut self.redo].into_iter().chain(self.tl_undo.iter_mut().flat_map(|u| [&mut u.0, &mut u.1])).flatten();
        let timelines = std::iter::once(&mut self.timeline).chain(self.timelines.iter_mut().map(|t| &mut t.timeline)).chain(steps).chain(&mut self.look_before);
        let clips = timelines.flat_map(|t| &mut t.video).flat_map(|t| &mut t.clips).chain(self.clip_board.iter_mut().map(|c| &mut c.2));
        let shows = |n: &Node| matches!(&n.op, Op::Clip { path, .. } if *path == old);
        let comps = clips.filter_map(|c| c.comp.as_mut()).filter(|c| c.nodes.iter().any(shows)).flat_map(|c| &mut Arc::make_mut(c).nodes);
        for n in comps.chain(&mut self.node_board.0) {
            if let Op::Clip { path, .. } = &mut n.op
                && *path == old
            {
                *path = new.clone();
            }
        }
        self.media[i].offline = false;
        self.waves.remove(&new);
        self.probes.remove(&new);
        self.relinking.insert(new.clone());
        self.request_probe(&new);
        if self.source.as_ref() == Some(&old) {
            self.source = Some(new);
        }
        self.refresh_nests();
    }

    /// A pool item's new file has been read.
    pub(super) fn relinked(&mut self, path: &Path, info: &crate::mf::Info) {
        let mut short = 0;
        for i in 0..self.media.len() {
            if self.media[i].path != path {
                continue;
            }
            self.media[i].info = info.clone();
            let all = std::iter::once(&self.timeline).chain(self.timelines.iter().map(|t| &t.timeline));
            let clips = all.flat_map(|t| t.video.iter().map(|t| (true, t)).chain(t.audio.iter().map(|t| (false, t)))).flat_map(|(v, t)| t.clips.iter().map(move |c| (v, c)));
            let fits = |(video, c): &(bool, &crate::timeline::Clip)| c.file_range().1 <= info.duration + crate::timeline::SEC / 10 && if *video { info.has_video() } else { info.has_audio };
            short += clips.filter(|c| c.1.media == i && !fits(c)).count();
        }
        if short > 0 {
            self.status = format!("{} is shorter than {short} clip(s) on the timelines need, or lacks their picture or sound", name_of(path));
        }
        self.refresh_nests();
    }

    /// The clip whose picture is at the playhead has no file.
    pub(super) fn offline_shown(&self) -> bool {
        let (t, tl) = (self.timeline_mon.playhead.min(self.timeline.duration() - 1), &self.timeline);
        let clips = (0..tl.video.len()).rev().filter(|&i| !tl.video[i].off).filter_map(|i| tl.get(tl.at(crate::timeline::Kind::Video, i, t)?));
        let mut real = clips.filter(|c| !c.disabled && !c.adjust && !crate::decode::is_generator(&self.media[c.media].path));
        // Its composition may show other files.
        let gone = |p: &PathBuf| self.media.iter().any(|m| m.offline && m.path == *p);
        real.next().is_some_and(|c| self.media[c.media].offline || c.comp.iter().flat_map(|k| k.clips()).any(|k| gone(k.1)))
    }

    pub(super) fn media_page(&mut self, ui: &mut egui::Ui) {
        let (w, h) = (ui.available_width(), ui.available_height());
        if self.show_meters || self.show_metadata {
            egui::Panel::right("media-side").resizable(true).default_size((w * 0.164).max(290.0)).frame(bare()).show(ui, |ui| {
                if self.show_meters && self.show_metadata {
                    egui::Panel::top("media-meters").resizable(true).default_size(h * 0.5).frame(pane()).show(ui, |ui| self.meters_ui(ui));
                }
                egui::CentralPanel::default().frame(pane()).show(ui, |ui| if self.show_metadata { self.metadata_ui(ui) } else { self.meters_ui(ui) });
            });
        }
        egui::Panel::bottom("media-pool").resizable(true).default_size((h * 0.5).max(200.0)).frame(bare()).show(ui, |ui| {
            egui::Panel::left("media-bins").resizable(true).default_size((w * 0.098).max(170.0)).frame(pane()).show(ui, |ui| self.bins_ui(ui));
            egui::CentralPanel::default().frame(pane()).show(ui, |ui| self.pool_ui(ui, Page::Media));
        });
        if self.show_storage {
            egui::Panel::left("storage-tree").resizable(true).default_size((w * 0.098).max(170.0)).frame(pane()).show(ui, |ui| self.storage_tree_ui(ui));
            egui::Panel::left("storage-browser").resizable(true).default_size(w * 0.32).frame(pane()).show(ui, |ui| self.browser_ui(ui));
        }
        egui::CentralPanel::default().frame(pane()).show(ui, |ui| {
            let name = self.source.as_deref().map_or_else(|| "Source".to_owned(), name_of);
            self.viewer_strip(ui, true, &name, |_, _| {});
            let (rect, resp) = ui.allocate_exact_size((ui.available_size() - vec2(0.0, 52.0)).max(vec2(10.0, 10.0)), Sense::click_and_drag());
            self.source_mon.navigate(ui, &resp);
            self.source_mon.paint(ui, rect, "Select a clip to view it");
            self.transport_ui(ui, true);
        });
    }

    fn meters_ui(&mut self, ui: &mut egui::Ui) {
        title(ui, "Audio", |ui| ui.weak("Viewer output"));
        ui.add_space(6.0);
        meters(ui, &self.meters, &["L", "R"]);
    }

    pub(super) fn metadata_ui(&mut self, ui: &mut egui::Ui) {
        title(ui, "Metadata", |_| {});
        ui.add_space(6.0);
        let index = self.selected_media.filter(|&i| i < self.media.len());
        let Some(path) = index.map(|i| self.media[i].path.clone()).or(self.source.clone()) else {
            let r = ui.available_rect_before_wrap();
            empty_state(ui, r, "Nothing to inspect", "Select a clip in the media pool or storage");
            return;
        };
        let info = match (index, self.probes.get(&path)) {
            (Some(i), _) => Some(self.media[i].info.clone()),
            (None, Some(Probe::Ok { info, .. })) => Some(info.clone()),
            _ => None,
        };
        let file = std::fs::metadata(&path).ok();
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            egui::Grid::new("metadata").num_columns(2).spacing([12.0, 6.0]).striped(true).show(ui, |ui| {
                let row = |ui: &mut egui::Ui, k: &str, v: String| {
                    ui.weak(k);
                    ui.label(v);
                    ui.end_row();
                };
                if let Some(i) = index {
                    ui.weak("Clip name");
                    ui.text_edit_singleline(&mut self.media[i].name);
                    ui.end_row();
                }
                row(ui, "File name", name_of(&path));
                row(ui, "Folder", path.parent().map_or(String::new(), |p| p.display().to_string()));
                if let Some(info) = &info {
                    let fps = Fps::of(info);
                    row(ui, "Duration", fps.timecode(info.duration));
                    row(ui, "Resolution", format!("{} × {}", info.width, info.height));
                    row(ui, "Frame rate", fps.label());
                    row(ui, "Audio", if info.has_audio { "Embedded".into() } else { "None".into() });
                }
                if let Some(f) = &file {
                    row(ui, "File size", format_size(f.len()));
                    if let Some(t) = f.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()) {
                        row(ui, "Modified", ago(t.as_secs()));
                    }
                } else {
                    row(ui, "Status", "Media offline (file not found)".into());
                }
            });
            if let Some(i) = index {
                ui.add_space(10.0);
                let meta = &mut self.media[i].meta;
                ui.weak("Description");
                ui.add(egui::TextEdit::multiline(&mut meta.description).desired_rows(2).desired_width(f32::INFINITY));
                ui.weak("Keywords (searchable in the pool)");
                ui.add(egui::TextEdit::singleline(&mut meta.keywords).desired_width(f32::INFINITY));
                ui.weak("Comments");
                ui.add(egui::TextEdit::multiline(&mut meta.comments).desired_rows(3).desired_width(f32::INFINITY));
            } else {
                ui.add_space(8.0);
                ui.weak("Add this file to the media pool to edit its metadata.");
            }
        });
    }

    fn navigate(&mut self, dir: PathBuf) {
        if self.browser.dir.as_ref() == Some(&dir) {
            return;
        }
        if let Some(cur) = self.browser.dir.take() {
            self.browser.back.push(cur);
        }
        self.browser.forward.clear();
        self.browser.dir = Some(dir);
        self.browser.selected.clear();
    }

    fn subdirs(&mut self, dir: &Path) -> Vec<PathBuf> {
        if let Some(s) = self.browser.subdirs.get(dir) {
            return s.clone();
        }
        let mut dirs: Vec<PathBuf> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.metadata().is_ok_and(|m| m.is_dir() && !hidden(&m)))
            .map(|e| e.path())
            .collect();
        dirs.sort_by_key(|p| name_of(p).to_lowercase());
        self.browser.subdirs.insert(dir.to_path_buf(), dirs.clone());
        dirs
    }

    fn tree_node(&mut self, ui: &mut egui::Ui, path: &Path, label: &str) {
        let id = ui.make_persistent_id(path);
        let selected = self.browser.dir.as_deref() == Some(path);
        let state = egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, false);
        state
            .show_header(ui, |ui| {
                let resp = ui.selectable_label(selected, label);
                if resp.clicked() {
                    self.navigate(path.to_path_buf());
                }
                resp.context_menu(|ui| {
                    if ui.button("Add Folder into Media Pool").on_hover_text("The folders in it become bins").clicked() {
                        self.import(vec![path.to_path_buf()], super::Then::Pool);
                    }
                    if ui.button("Reveal in File Explorer").clicked() {
                        let _ = std::process::Command::new("explorer").arg(path).spawn();
                    }
                });
            })
            .body(|ui| {
                for sub in self.subdirs(path) {
                    self.tree_node(ui, &sub, &name_of(&sub));
                }
            });
    }

    fn storage_tree_ui(&mut self, ui: &mut egui::Ui) {
        title(ui, "Media Storage", |ui| {
            if tool_button(ui, "🔄", false, "Refresh drives and folders").clicked() {
                self.browser.subdirs.clear();
                self.browser.listed = None;
                self.browser.roots = storage_roots();
            }
        });
        ui.add_space(4.0);
        if self.browser.roots.is_empty() {
            self.browser.roots = storage_roots();
        }
        egui::ScrollArea::both().auto_shrink(false).show(ui, |ui| {
            for (path, label) in self.browser.roots.clone() {
                self.tree_node(ui, &path, &label);
            }
        });
    }

    fn refresh_listing(&mut self) {
        let Some(dir) = self.browser.dir.clone() else { return };
        if self.browser.listed.as_ref() == Some(&dir) {
            return;
        }
        let mut items: Vec<DirItem> = std::fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let meta = e.metadata().ok()?;
                let path = e.path();
                (!hidden(&meta) && (meta.is_dir() || is_media(&path))).then(|| DirItem { name: name_of(&path), is_dir: meta.is_dir(), size: meta.len(), path })
            })
            .collect();
        items.sort_by_key(|i| (!i.is_dir, i.name.to_lowercase()));
        // shortcut: thumbnails for the first 300 videos only; page them in on scroll if folders get huge.
        for item in items.iter().filter(|i| !i.is_dir).take(300) {
            self.request_probe(&item.path.clone());
        }
        self.browser.listing = items;
        self.browser.listed = Some(dir);
    }

    fn browser_ui(&mut self, ui: &mut egui::Ui) {
        self.refresh_listing();
        strip(ui, |ui| {
            if ui.add_enabled(!self.browser.back.is_empty(), egui::Button::new("‹").frame_when_inactive(false)).on_hover_text("Back").clicked()
                && let Some(prev) = self.browser.back.pop()
            {
                self.browser.selected.clear();
                if let Some(cur) = self.browser.dir.replace(prev) {
                    self.browser.forward.push(cur);
                }
            }
            if ui.add_enabled(!self.browser.forward.is_empty(), egui::Button::new("›").frame_when_inactive(false)).on_hover_text("Forward").clicked()
                && let Some(next) = self.browser.forward.pop()
            {
                self.browser.selected.clear();
                if let Some(cur) = self.browser.dir.replace(next) {
                    self.browser.back.push(cur);
                }
            }
            let up = self.browser.dir.as_ref().and_then(|d| d.parent().map(Path::to_path_buf));
            if ui.add_enabled(up.is_some(), egui::Button::new("↑").frame_when_inactive(false)).on_hover_text("Up one folder").clicked() {
                self.navigate(up.unwrap());
            }
            ui.label(RichText::new(self.browser.dir.as_ref().map_or("Pick a folder".into(), |d| d.display().to_string())).strong());
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if tool_button(ui, "📋", self.browser.list_view, "List view").clicked() {
                    self.browser.list_view = true;
                }
                if tool_button(ui, "▦", !self.browser.list_view, "Thumbnail view").clicked() {
                    self.browser.list_view = false;
                }
                ui.add(egui::TextEdit::singleline(&mut self.browser.search).hint_text("Filter").desired_width(110.0));
            });
        });
        ui.add_space(4.0);

        if self.browser.dir.is_none() {
            let r = ui.available_rect_before_wrap();
            empty_state(ui, r, "Media Storage", "Pick a folder on the left to browse your footage");
            return;
        }
        let needle = self.browser.search.to_lowercase();
        let shown: Vec<usize> = (0..self.browser.listing.len()).filter(|&i| self.browser.listing[i].name.to_lowercase().contains(&needle)).collect();
        if shown.is_empty() {
            let r = ui.available_rect_before_wrap();
            empty_state(ui, r, "No video files here", "Folders and supported video files appear here");
            return;
        }

        let mut open: Option<PathBuf> = None;
        let mut add: Option<Vec<PathBuf>> = None;
        let mut click: Option<(PathBuf, egui::Modifiers)> = None;
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            let mut item_ui = |ui: &mut egui::Ui, i: usize, resp: egui::Response, rect: Rect| {
                let item = &self.browser.listing[i];
                let selected = self.browser.selected.contains(&item.path);
                if selected {
                    round_stroke(&ui.painter(), rect.shrink(1.0), 4.8, Stroke::new(1.5, ACCENT), StrokeKind::Inside);
                }
                if !item.is_dir {
                    let paths = if selected { self.browser.selected.clone() } else { vec![item.path.clone()] };
                    resp.dnd_set_drag_payload(DragFiles(paths));
                }
                if resp.clicked() {
                    click = Some((item.path.clone(), ui.input(|i| i.modifiers)));
                }
                if resp.double_clicked() {
                    if item.is_dir { open = Some(item.path.clone()) } else { add = Some(vec![item.path.clone()]) }
                }
                let path = item.path.clone();
                let is_dir = item.is_dir;
                let sel = self.browser.selected.clone();
                resp.context_menu(|ui| {
                    if is_dir {
                        if ui.button("Open").clicked() {
                            open = Some(path.clone());
                        }
                        if ui.button("Add Folder into Media Pool").on_hover_text("The folders in it become bins").clicked() {
                            add = Some(vec![path.clone()]);
                        }
                    } else if ui.button("Add into Media Pool").clicked() {
                        add = Some(if sel.contains(&path) { sel.clone() } else { vec![path.clone()] });
                    }
                    if ui.button("Reveal in File Explorer").clicked() {
                        App::reveal(&path);
                    }
                });
            };
            if self.browser.list_view {
                for &i in &shown {
                    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::click_and_drag());
                    let item = &self.browser.listing[i];
                    let p = ui.painter_at(rect);
                    if resp.hovered() {
                        round_fill(&p, rect, 3.2, Color32::from_gray(45));
                    }
                    let icon = if item.is_dir { "📁" } else { "🎞" };
                    p.text(rect.left_center() + vec2(6.0, 0.0), Align2::LEFT_CENTER, format!("{icon}  {}", item.name), FontId::proportional(12.0), Color32::from_gray(220));
                    if !item.is_dir {
                        let detail = match self.probes.get(&item.path) {
                            Some(Probe::Ok { info, .. }) => format!("{}   {}", Fps::of(info).timecode(info.duration), format_size(item.size)),
                            _ => format_size(item.size),
                        };
                        p.text(rect.right_center() - vec2(6.0, 0.0), Align2::RIGHT_CENTER, detail, FontId::monospace(11.0), Color32::from_gray(140));
                    }
                    item_ui(ui, i, resp, rect);
                }
            } else {
                ui.horizontal_wrapped(|ui| {
                    for &i in &shown {
                        let (rect, resp) = ui.allocate_exact_size(vec2(150.0, 112.0), Sense::click_and_drag());
                        let item = &self.browser.listing[i];
                        let p = ui.painter_at(rect);
                        round_fill(&p, rect, 4.8, Color32::from_gray(if resp.hovered() { 48 } else { 36 }));
                        let thumb = Rect::from_min_size(rect.min + vec2(4.0, 4.0), vec2(142.0, 80.0));
                        if item.is_dir {
                            p.text(thumb.center(), Align2::CENTER_CENTER, "📁", FontId::proportional(40.0), Color32::WHITE);
                        } else {
                            round_fill(&p, thumb, 3.2, Color32::BLACK);
                            match self.probes.get(&item.path) {
                                Some(Probe::Ok { thumb: Some(t), .. }) => paint_fit(&p, t, thumb),
                                Some(Probe::Failed(_)) => {
                                    p.text(thumb.center(), Align2::CENTER_CENTER, "Unsupported", FontId::proportional(11.0), Color32::from_rgb(220, 90, 80));
                                }
                                _ => {
                                    p.text(thumb.center(), Align2::CENTER_CENTER, "…", FontId::proportional(18.0), Color32::from_gray(100));
                                }
                            }
                        }
                        p.text(pos2(rect.left() + 6.0, thumb.bottom() + 6.0), Align2::LEFT_TOP, &item.name, FontId::proportional(11.0), Color32::from_gray(220));
                        item_ui(ui, i, resp, rect);
                    }
                });
            }
        });

        if let Some((path, multi)) = click {
            let paths = || shown.iter().map(|&i| &self.browser.listing[i].path);
            let place = |p: Option<&PathBuf>| paths().position(|q| Some(q) == p);
            if multi.shift && let (Some(a), Some(b)) = (place(self.browser.selected.first()), place(Some(&path))) {
                // Where it started stays first, for the next Shift+click.
                let mut all: Vec<PathBuf> = paths().skip(a.min(b)).take(a.abs_diff(b) + 1).cloned().collect();
                if b < a {
                    all.reverse();
                }
                self.browser.selected = all;
            } else if multi.command {
                if let Some(pos) = self.browser.selected.iter().position(|p| p == &path) {
                    self.browser.selected.remove(pos);
                } else {
                    self.browser.selected.push(path.clone());
                }
            } else {
                self.browser.selected = vec![path.clone()];
            }
            if is_media(&path) {
                self.selected_media = self.media.iter().position(|m| m.path == path);
                self.load_source(path);
            }
        }
        if let Some(dir) = open {
            self.navigate(dir);
        }
        if let Some(paths) = add {
            self.import(paths, super::Then::Pool);
        }
    }
}
