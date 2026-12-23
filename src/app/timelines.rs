//! Several timelines per project: they live in bins next to the media, and one is open at a time.
//! `App::timeline` is the open one; switching swaps it (and its undo history) with its pool slot.

use eframe::egui;

use super::{App, Dialog, Then};
use crate::project::{NamedTimeline, View};
use crate::timeline::Timeline;

impl App {
    /// Open timeline `i`, putting the current one (and its undo history) back in its slot.
    pub(super) fn switch_timeline(&mut self, i: usize) {
        if i == self.current_tl || i >= self.timelines.len() {
            return;
        }
        // A tracker or a look edit in progress belongs to the timeline being left.
        self.end_track();
        if let Some(before) = self.look_before.take() {
            self.commit(before);
        }
        let audio = self.audio.clone();
        self.timeline_mon.pause(&audio);
        let cur = self.current_tl;
        self.timelines[cur].view = self.view();
        self.timelines[cur].timeline = std::mem::take(&mut self.timeline);
        self.tl_undo[cur] = (std::mem::take(&mut self.undo), std::mem::take(&mut self.redo));
        self.timeline = std::mem::take(&mut self.timelines[i].timeline);
        (self.undo, self.redo) = std::mem::take(&mut self.tl_undo[i]);
        self.current_tl = i;
        self.selection.clear();
        self.dest = [Some(0); 2];
        self.desk.picked.clear();
        self.drag = None;
        // Files dropped on the one being left only join the pool.
        self.imports.iter_mut().for_each(|i| i.2 = Then::Pool);
        self.restore_view();
        self.status = format!("Opened {}", self.timelines[i].name);
    }

    /// Where the open timeline is being looked at.
    pub(super) fn view(&self) -> View {
        View { playhead: self.timeline_mon.playhead, pps: self.pps, scroll: self.scroll }
    }

    /// Go back to where the open timeline was left.
    pub(super) fn restore_view(&mut self) {
        let v = self.timelines[self.current_tl].view;
        self.timeline_mon.reset(&self.audio);
        self.timeline_mon.jump(v.playhead);
        self.tl_glide = None;
        // What was picked or being named by its place could be something else here.
        self.key_sel.clear();
        (self.comp_right, self.renaming, self.node_rename, self.time_entry) = (None, None, None, None);
        if v.pps > 0.0 {
            (self.pps, self.scroll) = (v.pps, v.scroll.max(0.0));
        }
    }

    /// A name no timeline has yet.
    pub(super) fn unique_timeline_name(&self, base: &str) -> String {
        let taken = |n: &str| self.timelines.iter().any(|t| t.name.eq_ignore_ascii_case(n));
        if !taken(base) {
            return base.into();
        }
        (2..).map(|n| format!("{base} {n}")).find(|n| !taken(n)).unwrap()
    }

    /// Add an empty timeline (in the current bin) and open it. Its format follows the open one's.
    pub(super) fn new_timeline(&mut self, name: &str) {
        let name = self.unique_timeline_name(name.trim());
        let mut t = NamedTimeline::new(&name, self.bin.min(self.bins.len() - 1));
        t.timeline = Timeline { format: self.timeline.format, ..Timeline::default() };
        self.timelines.push(t);
        self.tl_undo.push(Default::default());
        self.switch_timeline(self.timelines.len() - 1);
    }

    pub(super) fn duplicate_timeline(&mut self, i: usize) {
        let content = if i == self.current_tl { self.timeline.clone() } else { self.timelines[i].timeline.clone() };
        let name = self.unique_timeline_name(&format!("{} Copy", self.timelines[i].name));
        self.timelines.push(NamedTimeline { name, bin: self.timelines[i].bin, timeline: content, view: View::default() });
        self.tl_undo.push(Default::default());
        self.switch_timeline(self.timelines.len() - 1);
    }

    /// Delete timeline `i`; the last one stays. Deleting the open one opens its neighbour.
    pub(super) fn delete_timeline(&mut self, i: usize) {
        if self.timelines.len() < 2 || i >= self.timelines.len() {
            return;
        }
        if i == self.current_tl {
            self.switch_timeline(if i == 0 { 1 } else { i - 1 });
        }
        let name = self.timelines.remove(i).name;
        self.tl_undo.remove(i);
        if self.current_tl > i {
            self.current_tl -= 1;
        }
        self.status = format!("Deleted {name}");
    }

    /// The timeline list with New/Duplicate/Rename/Delete, for the Timeline menu and the timeline header.
    pub(super) fn timelines_menu(&mut self, ui: &mut egui::Ui) {
        for i in 0..self.timelines.len() {
            if ui.add(egui::Button::new(&self.timelines[i].name).selected(i == self.current_tl)).clicked() {
                self.switch_timeline(i);
                ui.close();
            }
        }
        ui.separator();
        if ui.button("New Timeline…").clicked() {
            self.dialog = Some(Dialog::NameTimeline { index: None, name: self.unique_timeline_name("Timeline"), media: Vec::new() });
            ui.close();
        }
        let cur = self.current_tl;
        if ui.button("Duplicate Timeline").clicked() {
            self.duplicate_timeline(cur);
            ui.close();
        }
        if ui.button("Rename Timeline…").clicked() {
            self.dialog = Some(Dialog::NameTimeline { index: Some(cur), name: self.timelines[cur].name.clone(), media: Vec::new() });
            ui.close();
        }
        if ui.add_enabled(self.timelines.len() > 1, egui::Button::new("Delete Timeline")).clicked() {
            self.delete_timeline(cur);
            ui.close();
        }
    }
}
