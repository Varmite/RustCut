//! Color page: picking clips in the strip, copying grades between them, and what the page's shortcuts do.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use eframe::egui::{self, TextureHandle, TextureOptions};

use super::{App, Msg, Page};
use crate::grade::{Grade, Join, Qualifier, Window, colours};
use crate::monitor::{Fps, image};
use crate::player::{Frame, Player, Program, Seg, shrink, still_img};
use crate::timeline::{Clip, ClipRef, Kind, SEC};

/// The menu of what `color_action` does, with lines between groups (""). The names can be shorter here than in
/// the list of shortcuts.
const MENU: [(&str, &str); 36] = [
    ("add_node", "Add Serial Node"),
    ("node_before", "Add Serial Node Before"),
    ("node_append", "Append Node"),
    ("node_parallel", "Add Parallel Node"),
    ("node_layer", "Add Layer Node"),
    ("node_circle", "Add Node with Circle Window"),
    ("node_rect", "Add Node with Rectangle Window"),
    ("", ""),
    ("auto_color", "Auto Color"),
    ("node_toggle", "Enable / Disable Node"),
    ("nodes_toggle", "Enable / Disable All Nodes"),
    ("node_prev", "Previous Node"),
    ("node_next", "Next Node"),
    ("alpha_output", "Add / Remove Alpha Output"),
    ("", ""),
    ("copy", "Copy Node"),
    ("paste", "Paste Node"),
    ("grade_prior1", "Apply Grade from One Clip Prior"),
    ("grade_prior2", "Apply Grade from Two Clips Prior"),
    ("", ""),
    ("version_add", "Add Version"),
    ("version_prev", "Previous Version"),
    ("version_next", "Next Version"),
    ("", ""),
    ("grab_still", "Grab Still"),
    ("wipe", "Wipe with Still"),
    ("wipe_invert", "Swap Wipe's Sides"),
    ("still_prev", "Previous Still"),
    ("still_next", "Next Still"),
    ("", ""),
    ("node_reset", "Reset Node"),
    ("grades_reset_keep", "Reset Grades, Keep Nodes"),
    ("grades_reset", "Reset All Grades and Nodes"),
    ("highlight", "Highlight"),
    ("highlight_bw", "Highlight in Black and White"),
    ("bypass", "Bypass Grades"),
];

/// Printer lights: how many points each moves the selected node's offset, in red, green and blue.
const LIGHTS: [(&str, &str, [f32; 3]); 8] = [
    ("light_red_up", "Red +1", [1.0, 0.0, 0.0]),
    ("light_red_down", "Red -1", [-1.0, 0.0, 0.0]),
    ("light_green_up", "Green +1", [0.0, 1.0, 0.0]),
    ("light_green_down", "Green -1", [0.0, -1.0, 0.0]),
    ("light_blue_up", "Blue +1", [0.0, 0.0, 1.0]),
    ("light_blue_down", "Blue -1", [0.0, 0.0, -1.0]),
    ("light_up", "Brighter", [1.0; 3]),
    ("light_down", "Darker", [-1.0; 3]),
];

/// What the colours picked in the viewer are for.
#[derive(Clone, Copy, PartialEq)]
pub enum Pick {
    /// The qualifier selects them.
    Set,
    Add,
    Subtract,
    /// Its soft edges reach them, or stop short of them.
    Softer,
    Harder,
    /// Temperature and tint make them grey.
    Balance,
    /// Lift makes them black, gain makes them white.
    Black,
    White,
}

/// What Shot Match takes as its example.
#[derive(Clone, Copy)]
pub enum Like {
    Clip(ClipRef),
    Still(usize),
}

impl Desk {
    /// The HDR wheels begin with Dark, Shadow and Light. RUSTCUT_WHEELS=hdr shows them at once, for screenshots.
    pub fn new() -> Self {
        Self { hdr: std::env::var("RUSTCUT_WHEELS").is_ok_and(|w| w == "hdr"), zone: 1, ..Default::default() }
    }
}

/// Clips as they were, the grade worked out for each, and the node of it to select.
pub type Found = Vec<(ClipRef, Clip, Grade, usize)>;

impl Pick {
    pub fn qualifies(self) -> bool {
        !matches!(self, Pick::Balance | Pick::Black | Pick::White)
    }
}

/// The Color page's own state.
#[derive(Default)]
pub struct Desk {
    /// Shot Match was picked: done once this frame's edits are stored.
    pub like: Option<Like>,
    /// Clips picked in the strip. It counts while the one at the playhead is among them.
    pub picked: Vec<ClipRef>,
    /// A grade (and the file it was made on) for the picked clips, once this frame's edits are stored.
    pub give: Option<(PathBuf, Grade)>,
    /// A menu item was picked: do it once this frame's edits are stored.
    pub act: Option<&'static str>,
    /// The window's handle being dragged, the shape before that, and where the pointer went down.
    pub window: Option<(super::window::Grab, crate::comp::Shape, egui::Pos2)>,
    /// The selected still beside the picture in the viewer.
    pub wipe: super::gallery::Wipe,
    /// The clip whose version is being named, and the name.
    version_name: Option<(ClipRef, String)>,
    /// Highlighting shows the key as white on black.
    pub matte: bool,
    /// The wheels panel shows the log wheels.
    pub log: bool,
    /// It shows the HDR wheels instead of those two, from this zone on.
    pub hdr: bool,
    pub zone: usize,
    /// What the selected node receives, for picking colours: its player, what was asked of it, and the picture.
    input: Option<(Player, (Vec<Seg>, i64), Option<Frame>)>,
    /// Where the pointer went over the picture since it was pressed, 0..1, while picking colours.
    stroke: Vec<[f32; 2]>,
    /// The strip's pictures with their grades on: the pool item and grade each was made from.
    looks: HashMap<ClipRef, (usize, Arc<Grade>, TextureHandle)>,
    /// The current clip's picture as it leaves each of its nodes, and what it was made from.
    tiles: Option<(ClipRef, usize, Grade, Vec<TextureHandle>)>,
    /// The last press was among the gallery's stills.
    pub in_stills: bool,
    /// The node whose name is being typed on its tile.
    pub naming: Option<usize>,
    /// One node's settings (Ctrl+C), and the file they were made on.
    pub(super) node: Option<(PathBuf, Grade)>,
}

impl Desk {
    /// Forget pictures made from the media pool: its items were renumbered.
    pub fn forget(&mut self) {
        self.looks.clear();
        self.tiles = None;
    }

    /// The selected node's input is at hand.
    #[cfg(test)]
    pub fn has_input(&self) -> bool {
        self.input.as_ref().is_some_and(|i| i.2.is_some())
    }
}

/// Picture work too small to be worth sharing out.
fn on_one_thread<T>(f: impl FnOnce() -> T) -> T {
    crate::comp::set_threads(1);
    let out = f();
    crate::comp::set_threads(0);
    out
}

/// The average colour of the 5×5 pixels around `at` (0..1 of the picture).
fn sample(f: &Frame, at: [f32; 2]) -> [f32; 3] {
    let (w, h) = (f.width, f.height);
    let (x, y) = ((at[0] * w as f32) as usize, (at[1] * h as f32) as usize);
    let (mut sum, mut n) = ([0.0; 3], 0.0f32);
    for y in y.saturating_sub(2)..(y + 3).min(h) {
        for x in x.saturating_sub(2)..(x + 3).min(w) {
            (0..3).for_each(|c| sum[c] += f.rgba[(y * w + x) * 4 + c] as f32 / 255.0);
            n += 1.0;
        }
    }
    sum.map(|v| v / n.max(1.0))
}

impl App {
    /// A press or drag in the viewer picks colours now, rather than moving a window.
    fn picking(&self) -> bool {
        self.color_pick.is_some() || self.color_tab == 0 && self.curve_kind > 0
    }

    /// Keep the selected node's input at hand while colours can be picked, so the viewer can go on showing the
    /// graded picture.
    pub(super) fn look_at_input(&mut self, ctx: &egui::Context) {
        if self.page != Page::Color || !self.picking() || self.timeline_mon.is_playing() {
            return;
        }
        let ask = (self.input_program().video, self.timeline_mon.playhead);
        let (player, asked, frame) = self.desk.input.get_or_insert_with(|| (Player::new(ctx.clone()), Default::default(), None));
        if *asked != ask {
            *asked = ask.clone();
            *frame = None;
        }
        player.request(ask.0, ask.1, Default::default());
        *frame = player.take_frame().or(frame.take());
    }

    /// The colours under a click or a drag over the picture (drawn in `img`), once it's let go.
    pub(super) fn pick_colours(&mut self, ui: &egui::Ui, resp: &egui::Response, img: egui::Rect) -> Option<Vec<[f32; 3]>> {
        if resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
        }
        let stroke = &mut self.desk.stroke;
        if resp.is_pointer_button_down_on() && ui.input(|i| i.pointer.primary_down())
            && let Some(p) = resp.interact_pointer_pos()
        {
            let at = [(p.x - img.left()) / img.width(), (p.y - img.top()) / img.height()].map(|v| v.clamp(0.0, 0.9999));
            if stroke.last() != Some(&at) {
                stroke.push(at);
            }
            let line = stroke.iter().map(|q| img.min + egui::Vec2::from(*q) * img.size()).collect();
            ui.painter().with_clip_rect(resp.rect).add(egui::Shape::line(line, egui::Stroke::new(1.5, egui::Color32::WHITE)));
            return None;
        }
        let stroke = std::mem::take(stroke);
        let f = self.desk.input.as_ref().and_then(|i| i.2.as_ref()).filter(|_| !stroke.is_empty())?;
        // Along the lines between the places the pointer was seen at.
        let steps = (200 / stroke.len()).clamp(1, 40);
        let between = stroke.windows(2).flat_map(|p| (1..=steps).map(|i| i as f32 / steps as f32).map(|k| [0, 1].map(|c| p[0][c] + (p[1][c] - p[0][c]) * k)));
        Some(std::iter::once(stroke[0]).chain(between).map(|at| sample(f, at)).collect())
    }

    /// Use the colours just picked. `one`: a click rather than a drag.
    pub(super) fn qualify(&mut self, pick: Pick, colours: &[[f32; 3]], one: bool, node: &mut Grade, space: crate::hdr::Space) {
        if !pick.qualifies() {
            let mean = [0, 1, 2].map(|c| colours.iter().map(|p| p[c]).sum::<f32>() / colours.len() as f32);
            // The HDR wheels come before what these set.
            let hdr = (!node.hdr.rests()).then(|| node.hdr.ready(node.hdr.space.unwrap_or(space)));
            let mean = hdr.map_or(mean, |h| h.apply(mean.map(|v| (v * 255.0).round() as u8)).map(|v| v as f32 / 255.0));
            match pick {
                Pick::Balance => node.neutral_at(mean),
                _ => node.end_at(mean, pick == Pick::White),
            }
            self.color_pick = (self.color_tab == 1).then_some(Pick::Set);
            return;
        }
        let fresh = || if one { Qualifier::around(colours[0]) } else { Qualifier::over(colours) };
        let Some(q) = &mut node.qualifier else {
            node.qualifier = matches!(pick, Pick::Set | Pick::Add).then(fresh);
            return;
        };
        match pick {
            // The finishing touches stay.
            Pick::Set => {
                let Qualifier { hue, width, sat, lum, .. } = fresh();
                *q = Qualifier { hue, width, sat, lum, ..q.clone() };
            }
            Pick::Add => q.include(colours),
            Pick::Subtract if !q.exclude(colours) => self.status = "That would leave nothing selected".into(),
            Pick::Subtract => {}
            Pick::Softer => q.soften(colours, true),
            _ => q.soften(colours, false),
        }
    }

    /// Every picture clip in the order of the clip strip. Subtitles have no look to work on.
    pub(super) fn strip_clips(&self) -> Vec<ClipRef> {
        let mut clips: Vec<ClipRef> = (self.timeline.video.iter().enumerate())
            .flat_map(|(track, t)| t.clips.iter().filter(|c| !c.caption).map(move |c| ClipRef { kind: Kind::Video, track, start: c.start }))
            .collect();
        clips.sort_by_key(|c| (c.start, c.track));
        clips
    }

    pub(super) fn clip_file(&self, r: ClipRef) -> PathBuf {
        self.timeline.get(r).map(|c| self.media[c.media].path.clone()).unwrap_or_default()
    }

    /// A click on a clip in the strip while the one at the playhead is `current`.
    pub(super) fn pick_strip(&mut self, r: ClipRef, current: Option<ClipRef>, m: egui::Modifiers) {
        let picked = &mut self.desk.picked;
        if m.command || m.shift {
            if picked.is_empty() {
                picked.extend(current);
            }
            if m.command {
                match picked.iter().position(|p| *p == r) {
                    Some(i) if Some(r) != current => _ = picked.remove(i),
                    Some(_) => {}
                    None => picked.push(r),
                }
            } else {
                let clips = self.strip_clips();
                let at = |r: ClipRef| clips.iter().position(|c| *c == r);
                if let (Some(a), Some(b)) = (current.and_then(at), at(r)) {
                    self.desk.picked = clips[a.min(b)..=a.max(b)].to_vec();
                }
            }
            if current.is_some() {
                return;
            }
        }
        self.desk.picked.clear();
        self.timeline_mon.jump(r.start);
    }

    /// A pool item's small picture and the source time it was taken at.
    // shortcut: always the import picture, without the clip's composition; use the clip's own frames if people miss them.
    fn small_picture(&self, media: usize) -> Option<(Frame, i64)> {
        let m = self.media.get(media)?;
        let t = m.thumb_px.as_ref()?;
        let f = Frame { width: t.width, height: t.height, rgba: t.rgba.clone(), on_gpu: false };
        Some((shrink(&f, f.width.max(f.height).div_ceil(160).max(1)), m.meta.poster.unwrap_or(if m.info.duration > 2 * SEC { SEC } else { 0 })))
    }

    /// The clip's picture for the strip, graded. `budget`: how many may still be made this frame.
    pub(super) fn strip_picture(&mut self, ctx: &egui::Context, r: ClipRef, budget: &mut u32) -> Option<TextureHandle> {
        let c = self.timeline.get(r)?;
        let media = c.media;
        let plain = self.media.get(media)?.thumb.clone();
        let Some(g) = c.grade.clone().filter(|g| !g.is_identity()) else { return plain };
        let old = self.desk.looks.get(&r).filter(|l| l.0 == media);
        if let Some(l) = old.filter(|l| Arc::ptr_eq(&l.1, &g)) {
            return Some(l.2.clone());
        }
        let old = old.map(|l| l.2.clone());
        if *budget == 0 {
            ctx.request_repaint();
            return old.or(plain);
        }
        *budget -= 1;
        let Some((mut f, t)) = self.small_picture(media) else { return plain };
        on_one_thread(|| g.apply_rgba(&mut f.rgba, f.width, t));
        let tex = ctx.load_texture("strip-look", image(&f), TextureOptions::LINEAR);
        if self.desk.looks.len() > 1000 {
            self.desk.looks.clear(); // of clips long moved or gone
        }
        self.desk.looks.insert(r, (media, g, tex.clone()));
        Some(tex)
    }

    /// The clip's picture as it leaves each node of `g`. Empty: it has none.
    pub(super) fn node_pictures(&mut self, ctx: &egui::Context, r: Option<ClipRef>, g: &Grade) -> Vec<TextureHandle> {
        let Some((r, media)) = r.and_then(|r| Some((r, self.timeline.get(r)?.media))) else { return Vec::new() };
        if let Some(t) = self.desk.tiles.as_ref().filter(|t| (t.0, t.1) == (r, media) && t.2 == *g) {
            return t.3.clone();
        }
        let Some((mut f, t)) = self.small_picture(media) else { return Vec::new() };
        let made: Vec<TextureHandle> = on_one_thread(|| {
            let nodes: Vec<Grade> = g.spaced().nodes().map(|n| Grade { off: n.off, join: n.join, ..n.settings() }).collect();
            let mut made = Vec::new();
            for group in nodes.chunk_by(|_, n| n.join != Join::Serial) {
                for n in group {
                    let mut f = f.clone();
                    n.apply_rgba(&mut f.rgba, f.width, t);
                    made.push(ctx.load_texture("node-look", image(&f), TextureOptions::LINEAR));
                }
                Grade { more: group[1..].to_vec(), ..group[0].clone() }.apply_rgba(&mut f.rgba, f.width, t);
            }
            made
        });
        self.desk.tiles = Some((r, media, g.clone(), made.clone()));
        made
    }

    /// Give the picked clips (or the one at the playhead) a grade made on `file`.
    pub(super) fn apply_grade(&mut self, file: &Path, g: &Grade) {
        let mut to = self.desk.picked.clone();
        if to.is_empty() {
            to.extend(self.look_clip());
        }
        let all = to.len();
        to.retain(|r| self.timeline.video.get(r.track).is_some_and(|t| !t.locked));
        for &r in &to {
            let g = if self.clip_file(r) == file { g.clone() } else { g.clone().portable() };
            self.end_grade_track(r);
            self.set_grade(r, g);
        }
        self.color_node = 0; // the new grade may have fewer nodes
        self.status = if to.len() < all { "Clips on locked tracks keep their grade".into() } else { format!("Grade applied to {all} clip(s)") };
    }

    /// Change the colour versions of a clip: one undo step.
    fn versions(&mut self, r: Option<ClipRef>, f: impl FnOnce(&mut Clip)) {
        let Some(r) = r else { return };
        if self.timeline.video.get(r.track).is_none_or(|t| t.locked) {
            self.status = "This clip's track is locked".into();
            return;
        }
        self.end_track(); // it follows the grade in use
        let before = self.timeline.clone();
        if let Some(c) = self.timeline.get_mut(r) {
            f(c);
            self.status = c.versions.get(c.version).map_or(String::new(), |v| v.name.clone());
        }
        self.color_node = 0;
        self.commit(before);
    }

    /// The clip strip's Local Versions menu for clip `r`.
    pub(super) fn versions_menu(&mut self, ui: &mut egui::Ui, r: ClipRef) {
        let Some((names, now)) = self.timeline.get(r).map(|c| (c.versions.iter().map(|v| v.name.clone()).collect::<Vec<_>>(), c.version)) else { return };
        if ui.button("Create New Version").on_hover_text("Another grade for this clip, starting as a copy of the one in use").clicked() {
            self.versions(Some(r), |c| c.add_version());
        }
        if names.is_empty() {
            return;
        }
        ui.separator();
        for (i, name) in names.iter().enumerate() {
            ui.horizontal(|ui| {
                if ui.radio(i == now, name).clicked() {
                    self.versions(Some(r), |c| c.load_version(i));
                }
                if i != now && ui.small_button("Delete").clicked() {
                    self.versions(Some(r), |c| c.remove_version(i));
                }
            });
        }
        ui.separator();
        ui.horizontal(|ui| {
            let (of, text) = self.desk.version_name.get_or_insert_with(|| (r, names[now].clone()));
            if *of != r {
                (*of, *text) = (r, names[now].clone());
            }
            ui.add(egui::TextEdit::singleline(text).desired_width(120.0));
            let text = text.trim().to_string();
            if ui.add_enabled(!text.is_empty() && !names.contains(&text), egui::Button::new("Rename")).clicked() {
                self.versions(Some(r), |c| c.versions[c.version].name = text);
            }
        });
    }

    /// Do what a shortcut or menu item of the Color page does. False: it isn't one.
    pub(super) fn color_action(&mut self, id: &str, ctx: &egui::Context) -> bool {
        let delete = matches!(id, "delete" | "ripple_delete");
        if self.page != Page::Color || !delete && MENU.iter().all(|m| m.0 != id) && LIGHTS.iter().all(|l| l.0 != id) {
            return false;
        }
        match id {
            "version_add" => self.versions(self.look_clip(), |c| c.add_version()),
            "version_prev" => self.versions(self.look_clip(), |c| c.load_version(c.version.saturating_sub(1))),
            "version_next" => self.versions(self.look_clip(), |c| c.load_version(c.version + 1)),
            "wipe" => self.toggle_wipe(),
            "wipe_invert" => self.desk.wipe.swap = !self.desk.wipe.swap,
            "still_prev" | "still_next" if self.stills.is_empty() => self.status = "There are no stills yet".into(),
            "still_prev" | "still_next" => {
                let last = self.stills.len() - 1;
                self.still_sel = Some(match self.still_sel {
                    Some(i) if id == "still_prev" => i.saturating_sub(1),
                    Some(i) => (i + 1).min(last),
                    None => 0,
                });
            }
            "highlight" | "highlight_bw" => {
                let matte = id == "highlight_bw";
                self.color_highlight = !self.color_highlight || self.desk.matte != matte;
                self.desk.matte = matte;
            }
            "bypass" => self.grade_bypass = !self.grade_bypass,
            _ => self.node_action(id, delete, ctx),
        }
        true
    }

    /// Clip `r` by itself with this grade (an adjustment clip: over the tracks below), and when to look at it.
    pub(super) fn by_itself(&mut self, r: ClipRef, grade: Grade) -> Option<(Program, i64)> {
        let now = self.timeline_mon.playhead;
        let mut tl = self.timeline.clone();
        tl.video.truncate(r.track + 1);
        tl.audio.clear();
        let track = tl.video.last_mut()?;
        track.off = false;
        track.clips.retain(|c| c.start == r.start);
        let c = track.clips.first_mut()?;
        (c.disabled, c.fade_in, c.fade_out, c.trans_in, c.trans_out, c.blend) = (false, 0, 0, None, None, Default::default());
        c.grade = Some(Arc::new(grade));
        let t = if (c.start..c.end()).contains(&now) { now } else { c.start + c.len() / 2 };
        if !c.adjust {
            tl.video[..r.track].iter_mut().for_each(|t| t.clips.clear());
        }
        let all = std::mem::replace(&mut self.timeline, tl);
        let p = self.clean_program();
        self.timeline = all;
        Some((p, t))
    }

    /// How big a picture to measure, and the timeline's frame rate.
    fn measure_size(&self) -> ((u32, u32), Fps) {
        let [w, h] = self.canvas().unwrap_or([1920, 1080]);
        let k = (320.0 / w.max(h).max(1) as f32).min(1.0);
        let s = |v: u32| ((v as f32 * k) as u32).max(2);
        ((s(w), s(h)), self.fps())
    }

    /// Balance node `sel` of a clip's grade from what it receives.
    fn auto_color(&mut self, r: ClipRef, mut g: Grade, sel: usize, ctx: &egui::Context) {
        if self.timeline.video[r.track].locked {
            return self.status = "This clip's track is locked".into();
        }
        if g.node_mut(sel).cst.is_some() {
            return self.status = "This node converts a colour space; pick another one to balance".into();
        }
        let (size, fps) = self.measure_size();
        let (Some(c), Some((p, t))) = (self.timeline.get(r).cloned(), self.by_itself(r, g.before(sel).unwrap_or_default())) else { return };
        self.status = "Looking at the picture…".into();
        self.on_thread(ctx, move |tl| match still_img(&p, t, size, fps) {
            Ok(f) if g.node_mut(sel).auto(&colours(&f.bare_rgba(), f.w)) => Msg::Graded(tl, vec![(r, c, g, sel)], 0),
            Ok(_) => Msg::Note("There's too little in this picture to balance".into()),
            Err(e) => Msg::Note(e),
        });
    }

    /// Give the picked clips, or the one at the playhead, a node that makes them look like `like`.
    pub(super) fn shot_match(&mut self, like: Like, ctx: &egui::Context) {
        let mut to = self.desk.picked.clone();
        if to.is_empty() {
            to.extend(self.look_clip());
        }
        to.retain(|r| !self.timeline.video[r.track].locked && !matches!(like, Like::Clip(l) if l == *r));
        if to.is_empty() {
            return self.status = "Move the playhead to the clip to change, or Ctrl+click several (not on a locked track)".into();
        }
        let (size, fps) = self.measure_size();
        let (mut seen, mut shot) = (Vec::new(), None);
        match like {
            Like::Still(i) => match self.stills.get(i) {
                Some(s) => {
                    let (px, w) = self.still_rgba(s);
                    seen = colours(&px, w);
                }
                None => return,
            },
            Like::Clip(l) => {
                let grade = self.grade_of(l);
                shot = self.by_itself(l, grade);
            }
        }
        let mut jobs = Vec::new();
        for r in to {
            let Some(c) = self.timeline.get(r).cloned() else { continue };
            let mut g = self.grade_of(r);
            let last = g.more.len();
            let n = g.node_mut(last);
            // The node of an earlier match, or one nobody has touched, is used again.
            let again = n.join == Join::Serial && (n.label == "Match" || n.label.is_empty() && !n.off && n.settings() == Grade::default());
            let at = if again { last } else {
                g.insert_node(last + 1, Grade::default());
                super::color::seat(&mut g, last + 1);
                last + 1
            };
            if let Some((p, t)) = self.by_itself(r, g.before(at).unwrap_or_default()) {
                jobs.push((r, c, g, at, p, t));
            }
        }
        self.status = "Looking at the pictures…".into();
        self.on_thread(ctx, move |tl| {
            let work = || -> Result<(Found, usize), String> {
                if let Some((p, t)) = shot {
                    let f = still_img(&p, t, size, fps)?;
                    seen = colours(&f.bare_rgba(), f.w);
                }
                let (mut found, all) = (Vec::new(), jobs.len());
                for (r, c, mut g, at, p, t) in jobs {
                    // A clip that can't be measured doesn't spoil it for the others.
                    let Some(new) = still_img(&p, t, size, fps).ok().and_then(|f| Grade::matched(&colours(&f.bare_rgba(), f.w), &seen)) else { continue };
                    let n = g.node_mut(at);
                    // What was added to the node of an earlier match (a window, effects) stays.
                    *n = Grade { label: "Match".into(), off: false, lift: new.lift, gamma: new.gamma, gain: new.gain, saturation: new.saturation, ..n.level() };
                    found.push((r, c, g, at));
                }
                let failed = all - found.len();
                if found.is_empty() { Err("There's too little in these pictures to match".into()) } else { Ok((found, failed)) }
            };
            work().map_or_else(Msg::Note, |(found, failed)| Msg::Graded(tl, found, failed))
        });
    }

    /// Grades worked out from the picture have arrived. One undo step.
    pub(super) fn on_graded(&mut self, tl: usize, found: Found, failed: usize) {
        let (before, all, mut n) = (self.timeline.clone(), found.len(), 0);
        for (r, c, g, node) in found {
            if tl != self.current_tl || self.timeline.get(r) != Some(&c) || self.timeline.video[r.track].locked {
                continue;
            }
            if self.look_clip() == Some(r) {
                self.color_node = node;
            }
            self.set_grade(r, g);
            n += 1;
        }
        // At once: another result in this frame would make its undo step first.
        self.look_before = None;
        self.commit(before);
        self.status = match (n, all) {
            (1, 1) => "Graded from the picture".into(),
            (n, all) if n == all => format!("{n} clips graded from the picture"),
            _ => format!("{n} of {all} clips graded; the others were changed meanwhile"),
        };
        if failed > 0 {
            self.status += &format!("; {failed} had no picture to measure");
        }
    }

    fn node_action(&mut self, id: &str, delete: bool, ctx: &egui::Context) {
        let Some(r) = self.look_clip() else {
            return self.status = "Move the playhead over a clip first".into();
        };
        let mut g = self.grade_of(r);
        let sel = self.color_node.min(g.more.len());
        match id {
            "grade_prior1" | "grade_prior2" => {
                let clips = self.strip_clips();
                let back = if id == "grade_prior1" { 1 } else { 2 };
                match clips.iter().position(|c| *c == r).and_then(|i| i.checked_sub(back)) {
                    Some(i) => self.apply_grade(&self.clip_file(clips[i]), &self.grade_of(clips[i])),
                    None => self.status = "No clip that far before this one".into(),
                }
                return;
            }
            "copy" => {
                self.desk.node = Some((self.clip_file(r), g.node_mut(sel).settings()));
                self.status = format!("Copied node {:02}", sel + 1);
                ctx.copy_text(self.status.clone()); // Ctrl+V only arrives while the Windows clipboard holds something
                return;
            }
            "paste" => {
                let Some((file, node)) = self.desk.node.clone() else {
                    return self.status = "Copy a node first".into();
                };
                let node = if file == self.clip_file(r) { node } else { node.portable() };
                let n = g.node_mut(sel);
                *n = Grade { off: n.off, join: n.join, label: std::mem::take(&mut n.label), pos: n.pos, more: std::mem::take(&mut n.more), alpha: n.alpha, ..node };
            }
            "node_prev" | "node_next" => {
                let n = g.more.len() + 1;
                self.color_node = (sel + if id == "node_next" { 1 } else { n - 1 }) % n;
                return;
            }
            "grab_still" => return self.grab_still(&g),
            "auto_color" => return self.auto_color(r, g, sel, ctx),
            "add_node" => self.add_color_node(&mut g, Grade::default()),
            "node_before" => {
                let at = g.group(sel).start;
                let pos = Some(super::color::node_pos(g.node_mut(at), at));
                g.insert_node(at, Grade { pos, ..Grade::default() });
                super::color::make_room(&mut g, at);
                self.color_node = at;
                self.panels.color_nodes = true;
            }
            "node_append" => {
                self.color_node = g.more.len();
                self.add_color_node(&mut g, Grade::default());
            }
            "node_parallel" | "node_layer" => {
                self.color_node = super::color::add_branch(&mut g, sel, if id == "node_layer" { Join::Layer(Default::default()) } else { Join::Parallel });
                self.panels.color_nodes = true;
            }
            "node_circle" | "node_rect" => {
                let window = Some(Window::new(id == "node_circle"));
                self.add_color_node(&mut g, Grade { window, ..Grade::default() });
                self.color_tab = 2;
            }
            "node_toggle" => g.node_mut(sel).off ^= true,
            "nodes_toggle" => {
                let off = g.nodes().any(|n| !n.off);
                (0..=g.more.len()).for_each(|i| g.node_mut(i).off = off);
            }
            "alpha_output" => self.alpha_output(&mut g, sel),
            _ if let Some((_, _, by)) = LIGHTS.iter().find(|l| l.0 == id) => {
                let n = g.node_mut(sel);
                if n.cst.is_some() {
                    return self.status = "This node converts a colour space; pick another one".into();
                }
                // One on the wheel's own scale, within its range. All three together are its master.
                match by {
                    [r, g, b] if r == g && g == b => n.offset[3] = (n.offset[3] + r / 100.0).clamp(-0.5, 0.5),
                    _ => for c in (0..3).filter(|&c| by[c] != 0.0) {
                        // Typed in, a colour can be past the wheel's rim already.
                        let rim = n.offset[c].abs().max(0.25);
                        n.offset[c] = (n.offset[c] + by[c] / 100.0).clamp(-rim, rim);
                    },
                }
                let [r, g, b] = [0, 1, 2].map(|c| 25.0 + (n.offset[3] + n.offset[c]) * 100.0);
                self.status = format!("Printer lights: {r:.0} {g:.0} {b:.0}");
            }
            "node_reset" => g.reset_node(sel),
            "grades_reset_keep" => (0..=g.more.len()).for_each(|i| g.reset_node(i)),
            "grades_reset" => {
                g = Grade::default();
                self.color_node = 0;
            }
            _ if delete && self.desk.in_stills => return self.status = "Right-click a still to delete it".into(),
            _ if delete && g.more.is_empty() => return self.status = format!("The only node stays ({} resets it)", self.keymap.label("node_reset")),
            _ => {
                g.remove_node(sel);
                self.color_node = sel.min(g.more.len());
            }
        }
        if g.more.len() != self.grade_of(r).more.len() || matches!(id, "paste" | "grades_reset") {
            self.end_grade_track(r);
        }
        self.set_grade(r, g);
    }

    /// The page's commands with their shortcuts.
    /// Cut the clip out by node `i`'s key, or leave it whole again if that node does so already.
    pub(super) fn alpha_output(&mut self, g: &mut Grade, i: usize) {
        let on = !g.node_mut(i).alpha;
        g.cut_by(on.then_some(i));
        if on && !g.node_mut(i).limited() {
            // Nothing is picked out yet: the smart mask is the way for a background.
            (self.color_node, self.color_tab) = (i, 3);
            self.status = "Now pick out what should stay: with the Smart Mask, a window or the qualifier".into();
        }
    }

    /// Right-click on the empty part of the Nodes panel.
    pub(super) fn nodes_menu(&mut self, ui: &mut egui::Ui, g: &mut Grade) {
        let there = g.nodes().any(|n| n.alpha);
        let hint = "The tracks below show wherever the selected node's qualifier, window and smart mask don't reach";
        if ui.button(if there { "Remove Alpha Output" } else { "Add Alpha Output" }).on_hover_text(hint).clicked() {
            if there { g.cut_by(None) } else { self.alpha_output(g, self.color_node) }
        }
        ui.separator();
        self.menu_rows(ui, &MENU[..7]);
    }

    pub(super) fn color_menu(&mut self, ui: &mut egui::Ui) {
        ui.menu_button("Printer Lights", |ui| self.menu_rows(ui, &LIGHTS.map(|l| (l.0, l.1))));
        self.menu_rows(ui, &MENU);
    }

    fn menu_rows(&mut self, ui: &mut egui::Ui, rows: &[(&'static str, &str)]) {
        let on = self.look_clip().is_some();
        for &(id, name) in rows {
            if id.is_empty() {
                ui.separator();
            } else if ui.add_enabled(on || matches!(id, "highlight" | "highlight_bw" | "bypass"), egui::Button::new(name).shortcut_text(self.keymap.label(id))).clicked() {
                self.desk.act = Some(id);
            }
        }
    }

    /// Up and Down: to the start of the clip before or after this one.
    pub(super) fn jump_clip(&mut self, forward: bool) {
        let clips = self.strip_clips();
        let now = self.timeline_mon.playhead;
        let from = self.look_clip().map_or(now, |r| r.start);
        let to = if forward { clips.iter().find(|c| c.start > now) } else { clips.iter().rev().find(|c| c.start < from) };
        if let Some(r) = to {
            let audio = self.audio.clone();
            self.timeline_mon.seek(&audio, r.start);
        }
    }
}
