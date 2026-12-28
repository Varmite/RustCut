//! Settings: every setting in one window (File ▸ Settings…, Ctrl+, or the gear at the bottom right),
//! a sidebar of pages and the same rows on each: grey label on the left, control on the right, a hint
//! on hover. Changes apply at once and are kept (app-wide ones in `<library>/settings.json`, the
//! project's in the project). The Deliver page's render settings use the same rows.

use std::path::{Path, PathBuf};

use eframe::egui::{self, Align2, Color32, FontId, RichText, Sense, vec2};
use serde::{Deserialize, Serialize};

use super::{App, keymap};
use crate::cache::{self, CACHE};
use crate::timeline::Format;

/// App-wide preferences.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    #[serde(flatten)]
    pub cache: cache::Settings,
    /// Layout: None follows the timeline's picture (taller than wide = vertical).
    pub layout: Option<bool>,
    /// Interface size (1 = 100 %).
    pub ui_scale: f32,
    /// Fades and glides in the interface.
    pub animations: bool,
    /// Save the open project within seconds of every change.
    pub live_save: bool,
    /// Keep copies of a project's earlier states beside it.
    pub backups: bool,
    /// Without `live_save`: save the open project this often when it has changes; 0 = never.
    pub autosave_min: u32,
    pub snapping: bool,
    /// Clicking a clip also picks the picture or sound linked to it (Alt does the opposite).
    pub linked: bool,
    /// Moving the playhead selects the clip under it.
    pub follow_selection: bool,
    /// How tall video and audio tracks are drawn, in points. None: standard, and a little less to fit more of them.
    pub track_h: Option<[f32; 2]>,
    /// Pictures on video clips, and waveforms on audio clips.
    pub clip_pictures: bool,
    pub waveforms: bool,
    /// Mark frames that are on the timeline more than once.
    pub repeats: bool,
    /// Frames for action and titles over the viewers' pictures.
    pub safe_areas: bool,
    /// Viewers play this many times smaller than usual (1 to 4).
    pub playback: usize,
    /// Effects too heavy to play smoothly are shown smaller while playing.
    pub keep_up: bool,
    /// Changing a clip's speed moves the clips after it along.
    pub ripple_speed: bool,
    /// Where the Deliver page puts files (None: the Videos folder).
    pub render_dir: Option<PathBuf>,
    /// The last choices in Normalize Audio Levels.
    pub normalize: super::sound::Normalize,
    /// Length of a photo dropped on the timeline, in seconds.
    pub still_secs: f32,
    /// Length of a newly added transition, in seconds.
    pub trans_secs: f32,
    /// The transitions Ctrl+T adds.
    pub std_video: String,
    pub std_audio: String,
    /// Starred in the Effects tab, as "Section/Name".
    pub favorites: std::collections::BTreeSet<String>,
    /// The Deliver page's settings, and the presets saved there.
    pub render: super::deliver::Options,
    pub render_presets: std::collections::BTreeMap<String, super::deliver::Options>,
    /// Which panels are open (`open`: the ones of `App::open_panels`).
    pub panels: super::Panels,
    pub open: std::collections::BTreeMap<String, bool>,
    /// The welcome was shown, and how many of the things that need a download since then were.
    pub welcomed: bool,
    pub offered: u32,
    /// Get FFmpeg at the start while it's missing (off once that was cancelled).
    pub fetch_ffmpeg: bool,
    /// Ask GitHub for a new version at the start.
    pub check_updates: bool,
    /// The last choices in Remove Silence.
    pub silence: super::cutting::Silence,
    /// What Paste Attributes took last, and whether Change Clip Duration moves what follows.
    pub paste: crate::timeline::Attributes,
    pub ripple_duration: bool,
    /// The last choices in Duck Under Other Sound.
    pub duck: super::listen::Duck,
    /// The last choices in the Transcribe window, and the caption styles someone saved.
    pub captions: super::transcribe::Choices,
    pub caption_styles: std::collections::BTreeMap<String, crate::text::Text>,
    /// Smart Mask works with its Best model.
    pub smart_best: bool,
    /// AI apps can reach this window (off until someone turns it on).
    pub ai: bool,
}

/// Standard heights of video and audio tracks.
pub const TRACK_H: [f32; 2] = [110.0, 70.0];

/// What the timeline shows, for the Editing page and the button on the timeline's toolbar.
pub fn timeline_view(ui: &mut egui::Ui, p: &mut Prefs) {
    let mut h = p.track_h.unwrap_or(TRACK_H);
    for (i, name) in ["Video track height", "Audio track height"].into_iter().enumerate() {
        row(ui, name, "Also Shift+wheel over the tracks. Drag a track's border in its header to size just that one. Double-click: back to standard", |ui| {
            super::widgets::thin_slider(ui, 160.0, &mut h[i], TRACK_RANGE, TRACK_H[i], egui::Color32::from_gray(190))
        });
    }
    p.track_h = Some(h).filter(|&h| h != TRACK_H);
    row(ui, "Pictures on video clips", "", |ui| ui.checkbox(&mut p.clip_pictures, ""));
    row(ui, "Waveforms on audio clips", "", |ui| ui.checkbox(&mut p.waveforms, ""));
    row(ui, "Duplicate frames", "A coloured bar on video clips where the same frames of a file are on the timeline more than once", |ui| ui.checkbox(&mut p.repeats, ""));
}

pub const TRACK_RANGE: std::ops::RangeInclusive<f32> = 28.0..=260.0;

impl Default for Prefs {
    fn default() -> Self {
        Self { cache: cache::Settings::default(), layout: None, ui_scale: 1.0, animations: true, live_save: true, backups: true, autosave_min: 5, snapping: true, linked: true, follow_selection: false, track_h: None, clip_pictures: true, waveforms: true, repeats: false, safe_areas: false, playback: 1, keep_up: true, ripple_speed: true, render_dir: None, still_secs: 5.0, trans_secs: 1.0, std_video: "Cross Dissolve".into(), std_audio: "Equal Power Fade".into(), favorites: Default::default(), render: Default::default(), render_presets: Default::default(), normalize: Default::default(), panels: Default::default(), open: Default::default(), welcomed: false, offered: 0, fetch_ffmpeg: true, check_updates: true, silence: Default::default(), paste: Default::default(), ripple_duration: true, duck: Default::default(), captions: Default::default(), caption_styles: Default::default(), smart_best: false, ai: false }
    }
}

impl Prefs {
    fn path(library: &Path) -> PathBuf {
        library.join("settings.json")
    }

    pub fn load(library: &Path) -> Self {
        let mut p = std::fs::read(Self::path(library)).ok().and_then(|b| Self::read(&b)).unwrap_or_default();
        p.cache.update();
        p.playback = p.playback.clamp(1, 4);
        p.apply();
        p
    }

    /// A value this version can't read (another version's, or a damaged one) is left out; the rest counts.
    fn read(file: &[u8]) -> Option<Self> {
        let mut good = serde_json::Map::new();
        for (name, v) in serde_json::from_slice::<serde_json::Map<String, serde_json::Value>>(file).ok()? {
            good.insert(name.clone(), v);
            if serde_json::from_value::<Prefs>(good.clone().into()).is_err() {
                good.remove(&name);
            }
        }
        serde_json::from_value(good.into()).ok()
    }

    pub fn save(&self, library: &Path) {
        self.apply();
        let _ = std::fs::create_dir_all(library);
        let _ = crate::project::write_atomic(&Self::path(library), &serde_json::to_vec_pretty(self).unwrap_or_default());
    }

    /// Every animation takes its length from egui's style, so zero turns them all off (egui's own menus and tooltips too).
    pub fn set_motion(&self, ctx: &egui::Context) {
        ctx.all_styles_mut(|s| {
            s.animation_time = if self.animations { 0.12 } else { 0.0 };
            s.scroll_animation = if self.animations { Default::default() } else { egui::style::ScrollAnimation::none() };
        });
    }

    /// Push the values other modules read on their own.
    fn apply(&self) {
        CACHE.set_limit(self.cache.limit_bytes());
        crate::mf::STILL_MS.store((self.still_secs.clamp(0.1, 3600.0) * 1000.0) as i64, std::sync::atomic::Ordering::Relaxed);
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Page {
    Project,
    General,
    Playback,
    Editing,
    Keyboard,
    Downloads,
    Ai,
}

impl Page {
    pub const ALL: [(Page, &str, &str); 7] = [
        (Page::Project, "Project", "This project's timeline. Saved with the project; Undo covers it."),
        (Page::General, "General", "Saving and the look of the window."),
        (Page::Playback, "Playback", "The render cache: finished frames kept in memory so heavy parts play smoothly."),
        (Page::Editing, "Editing", "How the timeline behaves."),
        (Page::Keyboard, "Keyboard", "Shortcuts and presets. Click + then press a key to add one; click a shortcut to remove it."),
        (Page::Downloads, "Downloads", "Parts that don't come with the program. Once they're here, everything works offline."),
        (Page::Ai, "AI", "Let Claude, ChatGPT, Gemini and other AI apps edit for you, in this window."),
    ];
}

const LABEL_W: f32 = 170.0;

/// Where a window of `size` (points) goes to sit in the middle of the screen the app is on: the work area
/// (screen minus taskbar) of the monitor under the main window's centre.
/// shortcut: assumes that monitor has the main window's display scale; on mixed-DPI setups it may sit a
/// little off centre, fine until someone asks.
fn centred(ctx: &egui::Context, size: egui::Vec2) -> egui::Pos2 {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint};
    use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXPADDEDBORDER, SM_CXSIZEFRAME, SM_CYCAPTION, SM_CYSIZEFRAME};
    let ppp = ctx.pixels_per_point();
    let (outer, monitor) = ctx.input(|i| (i.viewport().outer_rect, i.viewport().monitor_size));
    let fallback = || {
        let m = monitor.unwrap_or(vec2(1920.0, 1080.0));
        ((m - size) / 2.0).max(egui::Vec2::ZERO).to_pos2()
    };
    let Some(outer) = outer else { return fallback() };
    let c = outer.center();
    let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    let ok = unsafe { GetMonitorInfoW(MonitorFromPoint(POINT { x: (c.x * ppp) as i32, y: (c.y * ppp) as i32 }, MONITOR_DEFAULTTONEAREST), &mut info) }.as_bool();
    if !ok {
        return fallback();
    }
    let w = info.rcWork;
    // The frame Windows puts round the inner size: an invisible resize border at the sides (part of the
    // position) and the title bar on top.
    let (border, title) = unsafe {
        let pad = GetSystemMetrics(SM_CXPADDEDBORDER);
        (GetSystemMetrics(SM_CXSIZEFRAME) + pad, GetSystemMetrics(SM_CYCAPTION) + GetSystemMetrics(SM_CYSIZEFRAME) + pad)
    };
    centre_in([w.left, w.top, w.right, w.bottom], ppp, size, [border as f32, title as f32])
}

/// The outer top-left (points) that centres the visible window, inner `size` (points) plus a title bar of
/// `frame[1]` px, in the work area `[left, top, right, bottom]` (pixels) at `ppp` pixels per point. The
/// position includes an invisible side border of `frame[0]` px, so it starts that far left of what's seen.
fn centre_in(work: [i32; 4], ppp: f32, size: egui::Vec2, frame: [f32; 2]) -> egui::Pos2 {
    let middle = vec2((work[0] + work[2]) as f32, (work[1] + work[3]) as f32) / 2.0;
    let seen = vec2(size.x * ppp, size.y * ppp + frame[1]);
    ((middle - seen / 2.0 - vec2(frame[0], 0.0)) / ppp).to_pos2()
}

/// A titled group of rows.
pub fn section(ui: &mut egui::Ui, title: &str) {
    ui.add_space(12.0);
    ui.label(RichText::new(title).size(12.5).strong().color(Color32::from_gray(215)));
    let y = ui.cursor().top() + 2.0;
    let r = ui.max_rect();
    ui.painter().hline(r.left()..=r.right(), y, egui::Stroke::new(1.0, Color32::from_gray(50)));
    ui.add_space(8.0);
}

/// One setting: a grey label in a fixed column (hover for `hint`), then its control.
pub fn row<R>(ui: &mut egui::Ui, label: &str, hint: &str, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    // In a narrow panel the labels take less, and end at the controls.
    let narrow = ui.available_width() < 460.0;
    let w = if narrow { (ui.available_width() * 0.32).min(LABEL_W) } else { LABEL_W };
    ui.horizontal(|ui| {
        ui.set_min_height(24.0);
        let (rect, resp) = ui.allocate_exact_size(vec2(w, 20.0), Sense::hover());
        let (at, side) = if narrow { (rect.right_center(), Align2::RIGHT_CENTER) } else { (rect.left_center(), Align2::LEFT_CENTER) };
        ui.painter().text(at, side, label, FontId::proportional(12.0), Color32::from_gray(150));
        if !hint.is_empty() {
            resp.on_hover_text(hint);
        }
        add(ui)
    })
    .inner
}

/// A drop-down of `(value, label)` choices. True if the choice changed.
pub fn choice<T: PartialEq + Copy>(ui: &mut egui::Ui, id: &str, v: &mut T, options: &[(T, String)]) -> bool {
    let shown = options.iter().find(|(o, _)| o == v).map_or("", |(_, l)| l.as_str()).to_string();
    let mut changed = false;
    egui::ComboBox::from_id_salt(id).selected_text(shown).width(ui.available_width().clamp(80.0, 220.0) - 12.0).show_ui(ui, |ui| {
        for (o, l) in options {
            if ui.selectable_label(o == v, l).clicked() && o != v {
                *v = *o;
                changed = true;
            }
        }
    });
    changed
}

pub const SIZES: [(u32, u32, &str); 12] = [
    (1280, 720, "HD 720"),
    (1920, 1080, "HD 1080"),
    (2560, 1440, "QHD"),
    (3840, 2160, "Ultra HD"),
    (4096, 2160, "DCI 4K"),
    (7680, 4320, "8K Ultra HD"),
    (8192, 4320, "DCI 8K"),
    (1080, 1080, "Square"),
    (1080, 1350, "Portrait 4:5"),
    (1080, 1920, "Vertical HD"),
    (2160, 3840, "Vertical Ultra HD"),
    (4320, 7680, "Vertical 8K"),
];

pub const RATES: [(u32, u32); 12] = [(24000, 1001), (24, 1), (25, 1), (30000, 1001), (30, 1), (48, 1), (50, 1), (60000, 1001), (60, 1), (100, 1), (120000, 1001), (120, 1)];

/// Stands for "Custom" in the lists of sizes and rates.
pub const CUSTOM: Option<(u32, u32)> = Some((0, 0));

/// A typed frame rate as a fraction: 29.97 and its kin mean the exact NTSC rates (30000/1001).
pub fn rate_of(v: f64) -> (u32, u32) {
    let v = v.clamp(1.0, 120.0);
    let whole = v.ceil();
    if v < whole && (v - whole / 1.001).abs() < 0.006 {
        return (whole as u32 * 1000, 1001);
    }
    let n = (v * 1000.0).round() as u32;
    let gcd = |mut a: u32, mut b: u32| {
        while b != 0 {
            (a, b) = (b, a % b);
        }
        a
    };
    (n / gcd(n, 1000), 1000 / gcd(n, 1000))
}

pub fn rate_label((n, d): (u32, u32)) -> String {
    let v = n as f64 / d as f64;
    if d == 1 { format!("{v} fps") } else { format!("{v:.3} fps") }
}

/// A timeline's size and frame rate, and whether pictures of another shape fill it; None follows its first clip, whose picture is `first`. `custom_on`: which of the two are
/// shown as custom numbers even where they match a preset.
pub fn format_rows(ui: &mut egui::Ui, f: &mut Option<Format>, fill: &mut bool, first: Option<&crate::mf::Info>, custom_on: &mut [bool; 2]) {
    // Size: None follows the first clip; a preset; or custom numbers.
    let size = f.map(|f| (f.width, f.height));
    let matched = first.map_or("no picture yet".into(), |i| format!("{} × {}", i.width, i.height));
    let own = first.map_or((1920, 1080), |i| (i.width & !1, i.height & !1));
    let (mut pick, mut custom_size, mut custom_rate) = (size, false, false);
    row(ui, "Timeline resolution", "The size of the picture you edit and render. Clips of another shape are fitted inside it with black bars, unless Zoom to Fit is on.", |ui| {
        let mut opts: Vec<(Option<(u32, u32)>, String)> = vec![(None, format!("Match first clip ({matched})"))];
        opts.extend(SIZES.iter().map(|&(w, h, n)| (Some((w, h)), format!("{n}  {w} × {h}"))));
        opts.push((CUSTOM, "Custom".into()));
        let custom = size.is_some_and(|s| custom_on[0] || !SIZES.iter().any(|&(w, h, _)| (w, h) == s));
        let mut v = if custom { CUSTOM } else { size };
        if choice(ui, "tl-size", &mut v, &opts) {
            custom_on[0] = v == CUSTOM;
        }
        // Custom starts from the size it had.
        pick = if v == CUSTOM { size.or(Some(own)) } else { v };
        custom_size = v == CUSTOM;
    });
    if let Some((mut w, mut h)) = pick.filter(|_| custom_size) {
        row(ui, "Custom resolution", "Width × height, 16 to 8192 each (8K is 7680 × 4320). Drag, or click to type.", |ui| {
            ui.add(egui::DragValue::new(&mut w).range(16..=8192).speed(2.0).update_while_editing(false));
            ui.label("×");
            ui.add(egui::DragValue::new(&mut h).range(16..=8192).speed(2.0).update_while_editing(false));
        });
        pick = Some((w & !1, h & !1));
    }
    row(ui, "Zoom to Fit", "Clips of another shape fill the whole picture, cut off at two sides, instead of having black bars: 16:9 clips on a 9:16 timeline, say. Zoom and Position in the inspector go on from there.", |ui| ui.checkbox(fill, ""));
    let fallback_fps = first.map_or((30, 1), |i| i.fps);
    let rate = f.map(|f| f.fps);
    let mut fps = rate;
    row(ui, "Timeline frame rate", "Playback, snapping and timecode follow it; clips at other rates are conformed (frames repeated or dropped) in the render.", |ui| {
        let mut opts: Vec<(Option<(u32, u32)>, String)> = vec![(None, format!("Match first clip ({})", rate_label(fallback_fps)))];
        opts.extend(RATES.iter().map(|&r| (Some(r), rate_label(r))));
        opts.push((CUSTOM, "Custom".into()));
        let custom = rate.is_some_and(|r| custom_on[1] || !RATES.contains(&r));
        let mut v = if custom { CUSTOM } else { rate };
        if choice(ui, "tl-fps", &mut v, &opts) {
            custom_on[1] = v == CUSTOM;
        }
        fps = if v == CUSTOM { rate.or(Some(fallback_fps)) } else { v };
        custom_rate = v == CUSTOM;
    });
    if let Some(r) = fps.filter(|_| custom_rate) {
        let mut v = r.0 as f64 / r.1.max(1) as f64;
        row(ui, "Custom frame rate", "1 to 120 frames a second. 23.976, 29.97, 59.94 and 119.88 become the exact broadcast rates.", |ui| {
            if ui.add(egui::DragValue::new(&mut v).range(1.0..=120.0).speed(0.1).max_decimals(3).suffix(" fps").update_while_editing(false)).changed() {
                fps = Some(rate_of(v));
            }
        });
    }
    // Setting one of size or rate fixes the other at its current value.
    *f = match (pick, fps) {
        (None, None) => None,
        (s, r) => {
            let (w, h) = s.unwrap_or(own);
            Some(Format { width: w, height: h, fps: r.unwrap_or(fallback_fps) })
        }
    };
}

impl App {
    /// Open (or bring forward) the Settings window on `page`, in the middle of the screen.
    pub(super) fn open_settings(&mut self, page: Page) {
        self.settings_page = Some(page);
        self.settings_at = None;
    }

    /// The Settings window: a window of its own (a second native window), placed in the middle of the
    /// screen the app is on each time it's opened.
    pub(super) fn settings_ui(&mut self, ctx: &egui::Context) {
        let Some(mut page) = self.settings_page else {
            self.keymap_ed.capturing = None; // closed by the gear, or keys would go on waiting for it
            return;
        };
        let size = vec2(760.0, 620.0);
        let newly = self.settings_at.is_none();
        let at = *self.settings_at.get_or_insert_with(|| centred(ctx, size));
        let builder = egui::ViewportBuilder::default()
            .with_title("Settings")
            .with_icon(crate::icon())
            .with_inner_size(size)
            .with_position(at)
            .with_resizable(false)
            .with_minimize_button(false)
            .with_maximize_button(false);
        let id = egui::ViewportId::from_hash_of("settings");
        if newly {
            ctx.send_viewport_cmd_to(id, egui::ViewportCommand::OuterPosition(at));
            ctx.send_viewport_cmd_to(id, egui::ViewportCommand::Focus);
        }
        let mut open = true;
        ctx.show_viewport_immediate(id, builder, |ui, _| {
            let (close, held) = ui.ctx().input(|i| (i.viewport().close_requested(), i.pointer.any_down()));
            open = !close;
            self.settings_held = held;
            egui::CentralPanel::default().show(ui, |ui| self.settings_contents(ui, &mut page));
        });
        if page != Page::Ai || !open {
            self.connect = Default::default(); // what's connected is looked up again
        }
        if page != Page::Keyboard || !open {
            self.keymap_ed.capturing = None;
        }
        if !open {
            self.settings_held = false;
        }
        self.settings_page = open.then_some(page);
    }

    fn settings_contents(&mut self, ui: &mut egui::Ui, page: &mut Page) {
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                ui.set_width(140.0);
                for (p, name, _) in Page::ALL {
                    let text = RichText::new(name).size(13.0);
                    if ui.add_sized([140.0, 28.0], egui::Button::selectable(*page == p, text)).clicked() {
                        *page = p;
                    }
                }
            });
            ui.separator();
            ui.vertical(|ui| {
                let (_, name, about) = Page::ALL.into_iter().find(|(p, ..)| p == page).unwrap();
                ui.label(RichText::new(name).size(16.0).strong());
                ui.label(RichText::new(about).weak());
                // The keyboard stays in view; only its list scrolls.
                if *page == Page::Keyboard {
                    if keymap::panel(ui, &mut self.keymap, &mut self.keymap_ed) {
                        self.keymap.save(&self.library.root);
                    }
                    return;
                }
                egui::ScrollArea::vertical().id_salt(name).auto_shrink(false).show(ui, |ui| match *page {
                    Page::Project => self.project_settings(ui),
                    Page::General => self.general_settings(ui),
                    Page::Playback => self.playback_settings(ui),
                    Page::Editing => self.editing_settings(ui),
                    Page::Downloads => self.downloads_ui(ui),
                    Page::Ai => self.connect_ui(ui),
                    Page::Keyboard => {}
                });
            });
        });
    }

    fn project_settings(&mut self, ui: &mut egui::Ui) {
        if self.open.is_none() {
            ui.add_space(12.0);
            ui.label(RichText::new("Open a project to change its settings.").weak());
            return;
        }
        let first = self.first_picture(&self.timeline);
        let before = self.timeline.clone();
        let (mut f, mut fill) = (self.timeline.format, self.timeline.fill);
        section(ui, "Timeline Format");
        format_rows(ui, &mut f, &mut fill, first.as_ref(), &mut self.custom_format);
        if (f, fill) != (self.timeline.format, self.timeline.fill) {
            self.look_before.get_or_insert(before); // one undo step per drag
            (self.timeline.format, self.timeline.fill) = (f, fill);
        }
        let (w, h) = self.canvas().map_or((0, 0), |[w, h]| (w, h));
        row(ui, "Render size", "What Deliver writes at most: H.264 stops at 4096 a side, H.265 at 8192", |ui| {
            let [a, b] = [false, true].map(|hevc| crate::export::export_size(w, h, hevc));
            ui.label(if a == b { format!("{} × {}", a.0, a.1) } else { format!("H.264: {} × {}   H.265: {} × {}", a.0, a.1, b.0, b.1) });
        });
        section(ui, "Data Burn-In");
        let mut burn = self.timeline.burn.clone();
        row(ui, "Timecode", "The timeline's time along the bottom of every frame, in the viewer and in renders: for drafts others comment on", |ui| ui.checkbox(&mut burn.timecode, ""));
        row(ui, "Clip name", "The name of the clip on screen", |ui| ui.checkbox(&mut burn.clip, ""));
        row(ui, "Own text", "Beside them: a version, or whose copy it is", |ui| ui.add(egui::TextEdit::singleline(&mut burn.text).desired_width(260.0)));
        if burn != self.timeline.burn {
            self.look_before.get_or_insert_with(|| self.timeline.clone());
            self.timeline.burn = burn;
        }
    }

    fn general_settings(&mut self, ui: &mut egui::Ui) {
        let mut p = self.prefs.clone();
        section(ui, "Saving");
        row(ui, "Live save", "Every change is on disk within seconds", |ui| ui.checkbox(&mut p.live_save, ""));
        row(ui, "Auto-save", "Without live save: save the open project this often while it has unsaved changes", |ui| {
            if p.live_save {
                ui.disable();
            }
            let opts: Vec<(u32, String)> = [0, 1, 2, 5, 10, 15, 30].iter().map(|&m| (m, if m == 0 { "Off".into() } else { format!("Every {m} min") })).collect();
            choice(ui, "autosave", &mut p.autosave_min, &opts);
        });
        row(ui, "Project backups", "While you work, a copy every 10 minutes: the last six, one an hour for 8 hours and one a day for a week. Open them with File ▸ Project Backups, or right-click a project in the project manager", |ui| ui.checkbox(&mut p.backups, ""));
        section(ui, "Interface");
        row(ui, "Layout", "Vertical puts a full-height viewer on the right of the Color page, and one viewer instead of two on the Edit page", |ui| {
            choice(ui, "layout", &mut p.layout, &[(None, "Automatic (follows the timeline)".into()), (Some(false), "Landscape".into()), (Some(true), "Vertical".into())]);
        });
        row(ui, "Interface size", "Scale every panel, button and font", |ui| {
            let opts: Vec<(u32, String)> = [80, 90, 100, 110, 125, 150, 175, 200].iter().map(|&v| (v, format!("{v} %"))).collect();
            let mut pct = (p.ui_scale * 100.0).round() as u32;
            if choice(ui, "ui-scale", &mut pct, &opts) {
                p.ui_scale = pct as f32 / 100.0;
            }
        });
        row(ui, "Animations", "Short fades between pages and on buttons, and a timeline that glides when it zooms or follows the playhead", |ui| ui.checkbox(&mut p.animations, ""));
        section(ui, "Updates");
        row(ui, "Look at every start", "Asks GitHub whether there's a new version. Nothing about you or this PC is sent along", |ui| ui.checkbox(&mut p.check_updates, ""));
        self.set_prefs(p);
        self.update_ui(ui);
    }

    fn playback_settings(&mut self, ui: &mut egui::Ui) {
        let mut p = self.prefs.clone();
        section(ui, "Playback");
        row(ui, "Playback resolution", super::widgets::RESOLUTION_TIP, |ui| {
            choice(ui, "playback-size", &mut p.playback, &super::widgets::RESOLUTIONS.map(|(n, name)| (n, name.to_string())));
        });
        row(ui, "Heavy effects", "Where effects take too long to play smoothly, the picture is made smaller until you stop. Renders are never affected.", |ui| ui.checkbox(&mut p.keep_up, "Lower the resolution while playing"));
        section(ui, "Render Cache");
        row(ui, "Cache mode", "None: never. Smart: clips with a composition or grade, plus flagged ones. User: only clips you flag (right-click ▸ Render Cache Clip).", |ui| {
            let opts: Vec<(cache::Mode, String)> = cache::Mode::ALL.iter().map(|&(m, n)| (m, n.to_string())).collect();
            choice(ui, "cache-mode", &mut p.cache.mode, &opts);
        });
        let max = (cache::ram_gb() * 0.75).floor().max(1.0);
        row(ui, "Memory limit", "RAM the cache may use at most. Lowering it frees memory at once. It stops growing by itself when the computer runs short of memory.", |ui| ui.add(egui::Slider::new(&mut p.cache.ram_gb, 0.5..=max).step_by(0.5).suffix(" GB")));
        let (used, limit) = CACHE.usage();
        let gb = |b: usize| b as f64 / (1u64 << 30) as f64;
        row(ui, "In use", "", |ui| {
            ui.add(egui::ProgressBar::new((used as f32 / limit.max(1) as f32).min(1.0)).desired_width(260.0).text(format!("{:.2} of {:.1} GB · this PC has {:.0} GB", gb(used), gb(limit), cache::ram_gb())));
        });
        row(ui, "", "", |ui| {
            if ui.button("Clear Render Cache").clicked() {
                CACHE.clear();
                self.renderer.kick();
            }
        });
        section(ui, "Noise Removal");
        row(ui, "Cleaned sound", "Clips with noise removal keep their cleaned sound on disk; it's made again when needed", |ui| {
            ui.label(super::widgets::format_size(crate::clean::disk_use()));
            if ui.add_enabled(self.render.is_none(), egui::Button::new("Clear")).on_disabled_hover_text("A render is using it").clicked() {
                crate::clean::trim(0);
            }
        });
        self.set_prefs(p);
    }

    fn editing_settings(&mut self, ui: &mut egui::Ui) {
        let mut p = self.prefs.clone();
        section(ui, "Timeline");
        row(ui, "Snapping", &format!("Clips, the playhead and marks snap to edits and markers while dragging ({} toggles it)", self.keymap.label("snapping")), |ui| ui.checkbox(&mut p.snapping, ""));
        row(ui, "Selection follows playhead", "Moving the playhead selects the clip under it", |ui| ui.checkbox(&mut p.follow_selection, ""));
        timeline_view(ui, &mut p);
        row(ui, "Standard still duration", "How long a photo, title or generator is when it's put on the timeline", |ui| {
            ui.add(egui::DragValue::new(&mut p.still_secs).range(0.1..=600.0).speed(0.1).fixed_decimals(1).suffix(" s"));
        });
        row(ui, "Standard transition length", "How long a transition is when it's added from the Effects tab", |ui| {
            ui.add(egui::DragValue::new(&mut p.trans_secs).range(0.1..=10.0).speed(0.05).fixed_decimals(2).suffix(" s"));
        });
        for (label, name, group) in [("Standard video transition", &mut p.std_video, crate::fx::Group::Transition), ("Standard audio transition", &mut p.std_audio, crate::fx::Group::AudioTransition)] {
            row(ui, label, "What Add Transition puts on the edits (also: right-click one in the Effects tab)", |ui| {
                egui::ComboBox::from_id_salt(label).selected_text(name.as_str()).width(200.0).show_ui(ui, |ui| {
                    for s in crate::fx::SPECS.iter().filter(|s| s.group == group) {
                        ui.selectable_value(name, s.name.into(), s.name);
                    }
                });
            });
        }
        self.set_prefs(p);
    }

    pub(super) fn set_prefs(&mut self, p: Prefs) {
        self.prefs = p;
    }

    /// Apply and keep preferences that changed (from here, a shortcut or a toolbar button), once no
    /// button is held, so a dragged slider is applied when it's let go.
    pub(super) fn store_prefs(&mut self, ctx: &egui::Context) {
        if self.prefs.panels != self.panels {
            self.prefs.panels = self.panels.clone();
        }
        self.prefs.open = self.open_panels().into_iter().map(|(name, on)| (name.to_string(), *on)).collect();
        if self.prefs == self.prefs_saved || self.settings_held || ctx.input(|i| i.pointer.any_down()) {
            return;
        }
        if self.prefs.ui_scale != self.prefs_saved.ui_scale {
            ctx.set_zoom_factor(self.prefs.ui_scale);
        }
        self.prefs.set_motion(ctx);
        self.prefs.save(&self.library.root);
        self.prefs_saved = self.prefs.clone();
        self.renderer.kick();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One value this version doesn't know costs only itself, and a save that can't be written leaves the file as it was.
    #[test]
    fn settings_survive_unknown_values_and_failed_writes() {
        let dir = std::env::temp_dir().join("rustcut-test").join("settings-damaged");
        let _ = std::fs::remove_dir_all(&dir);
        let mut p = Prefs { autosave_min: 7, ..Prefs::default() };
        p.favorites.insert("Effects/Glow".into());
        p.render_presets.insert("Mine".into(), Default::default());
        p.save(&dir);
        assert!(Prefs::load(&dir) == p);
        let mut file: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join("settings.json")).unwrap()).unwrap();
        file["render"]["subtitles"] = "Karaoke".into();
        file["still_secs"] = "long".into();
        std::fs::write(dir.join("settings.json"), file.to_string()).unwrap();
        assert!(Prefs::load(&dir) == p, "{:?}", Prefs::load(&dir));

        // A folder in the way stands in for a full disk.
        p.save(&dir);
        std::fs::create_dir(dir.join("settings.tmp")).unwrap();
        Prefs::default().save(&dir);
        assert!(Prefs::load(&dir) == p);
    }

    #[test]
    fn settings_window_centres_on_any_screen_and_scale() {
        let size = vec2(760.0, 540.0);
        // In pixels, the window (title bar included) must sit with its middle on the work area's middle.
        let frame = [8.0, 31.0]; // Windows 11 at 100 %: invisible side border, title bar
        let check = |work: [i32; 4], ppp: f32| {
            let at = centre_in(work, ppp, size, frame);
            let (w, h) = (size.x * ppp, size.y * ppp + frame[1]);
            let mid = (at.x * ppp + frame[0] + w / 2.0, at.y * ppp + h / 2.0);
            let want = ((work[0] + work[2]) as f32 / 2.0, (work[1] + work[3]) as f32 / 2.0);
            assert!((mid.0 - want.0).abs() < 0.5 && (mid.1 - want.1).abs() < 0.5, "{work:?} at {ppp}: middle {mid:?}, want {want:?}");
            at
        };
        // This PC: 2560×1440 with a 48 px taskbar, 100 %. The visible window then spans 900..1660 × 410.5..981.5.
        assert_eq!(check([0, 0, 2560, 1392], 1.0), egui::pos2(892.0, 410.5));
        check([0, 0, 2560, 1392], 1.5); // interface size 150 %
        check([0, 0, 1920, 1040], 2.0); // a small screen at 200 %: the window may overhang, still centred
        check([2560, 0, 4480, 1040], 1.25); // a second monitor to the right
        check([-1920, -200, 0, 880], 1.0); // one to the left and higher (negative coordinates)
        check([0, 1440, 3840, 3550], 1.5); // one below
    }

    #[test]
    fn preferences_round_trip_and_read_old_files() {
        // The file before this page existed held only the cache settings.
        let old: Prefs = serde_json::from_str(r#"{"mode":"User","ram_gb":3.5}"#).unwrap();
        assert_eq!((old.cache.mode, old.cache.ram_gb), (cache::Mode::User, 3.5));
        assert_eq!((old.ui_scale, old.autosave_min, old.snapping), (1.0, 5, true), "new settings take their defaults");
        let p = Prefs { layout: Some(true), ui_scale: 1.25, autosave_min: 0, snapping: false, still_secs: 2.5, favorites: ["Effects/Twirl".into()].into(), ..old };
        let back: Prefs = serde_json::from_str(&serde_json::to_string(&p).unwrap()).unwrap();
        assert_eq!(back, p);
    }

    #[test]
    fn typed_frame_rates() {
        for (v, want) in [(29.97, (30000, 1001)), (23.976, (24000, 1001)), (23.98, (24000, 1001)), (119.88, (120000, 1001)), (30.0, (30, 1)), (120.0, (120, 1)), (12.5, (25, 2)), (500.0, (120, 1)), (0.0, (1, 1)), (15.9, (159, 10))] {
            assert_eq!(rate_of(v), want, "{v}");
        }
        // Shown and typed again, a rate stays itself.
        for r in RATES {
            assert_eq!(rate_of(r.0 as f64 / r.1 as f64), r);
        }
    }
}
