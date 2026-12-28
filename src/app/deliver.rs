//! Deliver page: render settings, the render queue, viewer and timeline.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::time::Duration;

use eframe::egui::{self, Color32, RichText, Sense, vec2};

use super::widgets::{bare, pane, strip, title};
use super::{App, Msg};
use serde::{Deserialize, Serialize};

use crate::export::{self, Codec, Container, Effort, Rate, Settings, Sound};
use crate::player::looks::{self, Looks};
use crate::player::Program;
use crate::timeline::{Format, SEC};

/// What to write. None follows the timeline.
#[derive(Clone, PartialEq, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Options {
    set: Settings,
    /// The picture's shorter side; the timeline's shape is kept.
    short: Option<u32>,
    /// Exactly this size instead.
    size: Option<(u32, u32)>,
    fps: Option<(u32, u32)>,
    subtitles: Subtitles,
}

/// What a render does with subtitle tracks.
#[derive(Clone, Copy, PartialEq, Debug, Default, Serialize, Deserialize)]
enum Subtitles {
    #[default]
    BurnIn,
    /// An .srt file beside the render.
    File,
    Both,
    Off,
}

/// Built-in presets: name, and what differs from the standard settings.
fn presets() -> Vec<(&'static str, Options)> {
    let with = |f: fn(&mut Options)| {
        let mut o = Options::default();
        f(&mut o);
        o
    };
    vec![
        ("Standard (H.264)", with(|_| {})),
        ("Web Video 1080p", with(|o| (o.short, o.set.bitrate) = (Some(1080), 16_000_000))),
        ("Web Video 4K", with(|o| (o.short, o.set.codec, o.set.bitrate) = (Some(2160), Codec::H265, 50_000_000))),
        ("Small File", with(|o| (o.short, o.set.codec, o.set.bitrate, o.set.sound_kbps) = (Some(1080), Codec::H265, 5_000_000, 128))),
        ("Fast Draft", with(|o| (o.short, o.set.effort, o.set.bitrate) = (Some(720), Effort::Fast, 6_000_000))),
        ("Best Quality (H.265)", with(|o| (o.set.codec, o.set.rate, o.set.quality, o.set.effort) = (Codec::H265, Rate::Quality, 90, Effort::Best))),
        ("Editing Master (ProRes)", with(|o| (o.set.codec, o.set.container, o.set.profile, o.set.sound) = (Codec::ProRes, Container::Mov, 3, Sound::Pcm))),
        ("Sound Only (WAV)", with(|o| (o.set.codec, o.set.sound) = (Codec::SoundOnly, Sound::Pcm))),
    ]
}

/// One render. It holds its own copy of the timeline, so editing goes on while it waits.
#[derive(Serialize, Deserialize)]
pub struct Job {
    out: PathBuf,
    program: Program,
    settings: Settings,
    /// An .srt to write beside it once it's done.
    srt: Option<String>,
    state: State,
    /// The page's settings it was made with, to go back to.
    options: Options,
    #[serde(skip)]
    selected: bool,
    /// Its turn comes in the present run.
    #[serde(skip)]
    run: bool,
    /// The file that was there when it was added may go: the save dialog asked.
    #[serde(skip)]
    replace: bool,
}

#[derive(Serialize, Deserialize)]
enum State {
    Waiting,
    Rendering,
    Done(String),
    Failed(String),
}

/// The queue as it's kept from one start to the next, with the compound clips its jobs show.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Queue {
    jobs: Vec<serde_json::Value>,
    nests: HashMap<PathBuf, serde_json::Value>,
    /// What segments name by number (`player::looks`).
    comps: Vec<serde_json::Value>,
    grades: Vec<serde_json::Value>,
}

fn read<T: serde::de::DeserializeOwned>(v: Vec<serde_json::Value>) -> looks::List<T> {
    v.into_iter().map(|v| serde_json::from_value(v).ok().map(Arc::new)).collect()
}

fn queue_file(library: &Path) -> PathBuf {
    library.join("queue.json")
}

/// The jobs of last time. What was being rendered waits again, under another name if there's a file by its own now.
pub(super) fn saved_jobs(library: &Path) -> Vec<Job> {
    let file = queue_file(library);
    if !super::ONLY_WINDOW.load(Ordering::Relaxed) || !file.exists() {
        return Vec::new();
    }
    let q: Option<Queue> = std::fs::read(&file).ok().and_then(|b| serde_json::from_slice(&b).ok());
    let mut whole = q.is_some();
    let q = q.unwrap_or_default();
    looks::LOOKS.set(Looks { comps: read(q.comps), grades: read(q.grades) });
    for (path, n) in q.nests {
        match serde_json::from_value(n) {
            Ok(n) => crate::nest::restore(path, n),
            Err(_) => whole = false,
        }
    }
    // One that another version made differently is left out.
    let all = q.jobs.len();
    let mut jobs: Vec<Job> = q.jobs.into_iter().filter_map(|j| serde_json::from_value(j).ok()).collect();
    looks::LOOKS.take();
    whole &= jobs.len() == all;
    if !whole {
        let _ = std::fs::copy(&file, library.join("queue.old.json")); // the queue is written anew soon
    }
    for i in 0..jobs.len() {
        if matches!(jobs[i].state, State::Rendering) {
            jobs[i].state = State::Waiting;
        }
        if matches!(jobs[i].state, State::Waiting) && jobs[i].out.exists() {
            jobs[i].out = again(&jobs, i);
        }
    }
    jobs
}

/// The same file for Windows, which overlooks upper and lower case. Neither has to be there yet.
fn same_name(a: &Path, b: &Path) -> bool {
    let low = |p: &Path| PathBuf::from(p.to_string_lossy().to_lowercase());
    low(a) == low(b)
}

/// The Videos folder, wherever Windows has it.
fn videos() -> Option<PathBuf> {
    use windows::Win32::{System::Com::CoTaskMemFree, UI::Shell::{FOLDERID_Videos, KF_FLAG_DEFAULT, SHGetKnownFolderPath}};
    unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_Videos, KF_FLAG_DEFAULT, None).ok()?;
        let s = p.to_string();
        CoTaskMemFree(Some(p.0 as _));
        s.ok().map(PathBuf::from)
    }
}

/// A free name for rendering job `i` once more.
fn again(jobs: &[Job], i: usize) -> PathBuf {
    let (out, folder) = (&jobs[i].out, jobs[i].settings.images());
    let part = |p: Option<&std::ffi::OsStr>| p.unwrap_or_default().to_string_lossy().into_owned();
    let (name, ext) = if folder { (part(out.file_name()), String::new()) } else { (part(out.file_stem()), part(out.extension())) };
    let taken = |p: &Path| jobs.iter().enumerate().any(|(k, j)| k != i && same_name(&j.out, p) && matches!(j.state, State::Waiting | State::Rendering));
    free_name(out.parent().unwrap_or(Path::new("")), &name, &ext, taken)
}

fn clock(secs: f64) -> String {
    let s = secs.round() as u64;
    if s < 3600 { format!("{}:{:02}", s / 60, s % 60) } else { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) }
}

/// A name Windows takes as a file name.
pub(super) fn clean_name(s: &str) -> String {
    let s: String = s.chars().map(|c| if c.is_control() || r#"\/:*?"<>|"#.contains(c) { '_' } else { c }).collect();
    let s = s.trim().trim_end_matches('.');
    if s.is_empty() { "Untitled".into() } else { s.into() }
}

/// `dir\name.ext` (`dir\name` without an `ext`), or "name (2).ext" and so on when that file is there already or `taken`.
fn free_name(dir: &Path, name: &str, ext: &str, taken: impl Fn(&Path) -> bool) -> PathBuf {
    let dot = if ext.is_empty() { "" } else { "." };
    let first = dir.join(format!("{name}{dot}{ext}"));
    let more = (2..).map(|n| dir.join(format!("{name} ({n}){dot}{ext}")));
    std::iter::once(first).chain(more).find(|p| !p.exists() && !taken(p)).unwrap()
}

/// `w`×`h` scaled so its shorter side is `short`, as the encoder will write it.
fn scaled(w: u32, h: u32, short: u32, hevc: bool) -> (u32, u32) {
    let k = short as f64 / w.min(h).max(1) as f64;
    export::export_size((w as f64 * k).round() as u32, (h as f64 * k).round() as u32, hevc)
}

impl App {
    pub(super) fn deliver_page(&mut self, ui: &mut egui::Ui) {
        let (w, h) = (ui.available_width(), ui.available_height());
        if self.panels.render {
            egui::Panel::left("deliver").resizable(true).default_size((w * 0.175).max(330.0)).frame(pane()).show(ui, |ui| self.render_settings_ui(ui));
        }
        egui::Panel::bottom("deliver-timeline").resizable(true).default_size(h * 0.38).min_size(190.0).frame(bare()).show(ui, |ui| self.timeline_ui(ui));
        if self.panels.strip {
            let current = self.look_clip();
            egui::Panel::bottom("deliver-clips").exact_size(super::color::STRIP_TILE.y + 16.0).frame(pane()).show(ui, |ui| self.clip_strip(ui, current));
        }
        if self.panels.queue {
            egui::Panel::right("render-queue").resizable(true).default_size((w * 0.164).max(270.0)).frame(pane()).show(ui, |ui| self.queue_ui(ui));
        }
        egui::CentralPanel::default().frame(pane()).show(ui, |ui| {
            let name = self.timelines[self.current_tl].name.clone();
            self.viewer_strip(ui, false, &name, |_, _| {});
            strip(ui, |ui| {
                let (fps, (a, b)) = (self.fps(), self.render_span());
                for (label, t) in [("IN", a), ("OUT", b)] {
                    ui.weak(RichText::new(label).size(10.5));
                    let whole = (a, b) == (0, self.timeline.duration());
                    ui.label(RichText::new(fps.timecode(t)).size(12.0).color(if whole { Color32::from_gray(200) } else { super::ACCENT })).on_hover_text(if whole { "The whole timeline is rendered" } else { "Only In to Out is rendered" });
                    ui.add_space(10.0);
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(RichText::new(fps.timecode(b - a)).size(12.0));
                    ui.weak(RichText::new("DURATION").size(10.5));
                });
            });
            let (rect, resp) = ui.allocate_exact_size((ui.available_size() - vec2(0.0, 52.0)).max(vec2(10.0, 10.0)), Sense::click_and_drag());
            self.timeline_mon.navigate(ui, &resp);
            self.timeline_mon.paint(ui, rect, "Add media to the timeline to render it");
            self.transport_ui(ui, false);
        });
    }

    /// The name the next render gets: the one typed, else the timeline's.
    fn file_name(&self) -> String {
        clean_name(if self.render_name.trim().is_empty() { &self.timelines[self.current_tl].name } else { &self.render_name })
    }

    fn render_dir(&self) -> PathBuf {
        let home = || std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_default();
        self.prefs.render_dir.clone().filter(|d| d.is_dir()).or_else(|| videos().filter(|d| d.is_dir())).unwrap_or_else(home)
    }

    fn render_settings_ui(&mut self, ui: &mut egui::Ui) {
        use super::settings::{CUSTOM, RATES, choice, rate_label, rate_of, row, section};
        title(ui, "Render Settings", |_| {});
        egui::Panel::bottom("render-footer").exact_size(46.0).frame(bare()).show(ui, |ui| self.render_footer(ui));
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            ui.add_space(6.0);
            self.preset_ui(ui);
            row(ui, "File name", "Leave it empty to use the timeline's name", |ui| {
                let hint = self.timelines[self.current_tl].name.clone();
                ui.add(egui::TextEdit::singleline(&mut self.render_name).hint_text(hint).desired_width(f32::INFINITY));
            });
            row(ui, "Location", "The folder the file goes in", |ui| {
                let dir = self.render_dir();
                if ui.button("Browse").clicked()
                    && let Some(d) = rfd::FileDialog::new().set_directory(&dir).pick_folder()
                {
                    self.prefs.render_dir = Some(d);
                }
                let dir = dir.display().to_string();
                ui.add(egui::Label::new(&dir).truncate()).on_hover_text(dir);
            });
            ui.add_space(6.0);
            let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::hover());
            let bar = bar.shrink2(vec2(bar.width() * 0.15, 0.0));
            let tab = &mut self.panels.render_tab;
            for (i, name) in ["Video", "Audio", "File"].into_iter().enumerate() {
                let r = egui::Rect::from_min_size(bar.min + vec2(i as f32 * bar.width() / 3.0, 0.0), vec2(bar.width() / 3.0, bar.height()));
                if ui.interact(r, ui.scope_id().with(("render-tab", i)), Sense::click()).clicked() {
                    *tab = i;
                }
                let on = *tab == i;
                let r = r.shrink2(vec2(0.0, 3.0));
                ui.painter().rect(r, 0.0, if on { super::widgets::FIELD } else { super::widgets::PANEL }, egui::Stroke::new(1.0, Color32::from_gray(26)), egui::StrokeKind::Inside);
                ui.painter().text(r.center(), egui::Align2::CENTER_CENTER, name, egui::FontId::proportional(12.0), Color32::from_gray(if on { 240 } else { 145 }));
            }
            let tab = *tab;
            ui.add_space(4.0);
            let [w, h] = self.canvas().unwrap_or([1920, 1080]);
            let fps = self.fps();
            let o = &mut self.prefs.render;
            let set = &mut o.set;
            let picture = set.codec != Codec::SoundOnly;
            if tab == 0 {
            row(ui, "Codec", "H.264 plays everywhere. H.265 and AV1 make smaller files for the same quality. ProRes and DNxHR are big files made for more editing.", |ui| {
                choice(ui, "codec", &mut set.codec, &[(Codec::H264, "H.264".into()), (Codec::H265, "H.265".into()), (Codec::Av1, "AV1".into()), (Codec::ProRes, "ProRes 422".into()), (Codec::DnxHr, "DNxHR".into()), (Codec::Images, "Image sequence".into()), (Codec::SoundOnly, "Sound only".into())]);
            });
            }
            if tab == 2 {
            if picture && !set.images() {
                row(ui, "File type", "MP4 plays everywhere, MOV suits editing programs, MKV holds anything", |ui| {
                    let all = [(Container::Mp4, "MP4"), (Container::Mov, "MOV"), (Container::Mkv, "MKV")];
                    let opts: Vec<_> = all.into_iter().filter(|c| !(set.master() && c.0 == Container::Mp4)).map(|(c, n)| (c, n.to_string())).collect();
                    choice(ui, "container", &mut set.container, &opts);
                });
            }
            }
            let levels: &[(u32, &str)] = match set.codec {
                Codec::H264 => &[(0, "Automatic"), (66, "Baseline (oldest players)"), (77, "Main"), (100, "High")],
                Codec::ProRes => &[(0, "Proxy (smallest)"), (1, "LT"), (2, "Standard"), (3, "HQ (best)")],
                Codec::DnxHr => &[(0, "LB (smallest)"), (1, "SQ"), (2, "HQ (best)")],
                Codec::Images => &[(0, "PNG"), (1, "TIFF"), (2, "JPEG (smaller)")],
                _ => &[],
            };
            if tab == 0 && !levels.is_empty() {
                row(ui, if set.images() { "Format" } else { "Profile" }, if set.images() { "One numbered picture for each frame, in a folder of their own. Without sound" } else { "" }, |ui| choice(ui, "profile", &mut set.profile, &levels.iter().map(|l| (l.0, l.1.to_string())).collect::<Vec<_>>()));
            }
            if tab == 0 && picture && !set.master() {
                section(ui, "Quality");
                row(ui, "Encoder", "The graphics card is much faster. The processor makes smaller files for the same quality. On an AMD card, Balanced and Best quality use its own encoder through FFmpeg, with B-frames where it has them; Best also looks ahead.", |ui| {
                    ui.radio_value(&mut set.software, false, "Graphics card");
                    ui.radio_value(&mut set.software, true, "Processor");
                });
                row(ui, "Control", "Variable spends more on hard pictures; constant suits streaming; quality keeps the same look throughout, whatever the file size", |ui| {
                    let all = [(Rate::Variable, "Variable bitrate"), (Rate::Constant, "Constant bitrate"), (Rate::Quality, "Constant quality")];
                    let opts: Vec<_> = all.into_iter().filter(|r| r.0 != Rate::Constant || set.can_hold_rate()).map(|(r, n)| (r, n.to_string())).collect();
                    choice(ui, "rate", &mut set.rate, &opts);
                });
                if set.rate == Rate::Quality {
                    row(ui, "Quality", "75 looks clean; over 90 is close to the original and big", |ui| ui.add(egui::Slider::new(&mut set.quality, 1..=100)));
                } else {
                    row(ui, "Bitrate", "Higher keeps more detail and makes bigger files", |ui| {
                        let mut mbps = set.bitrate as f64 / 1e6;
                        if ui.add(egui::DragValue::new(&mut mbps).range(0.1..=800.0).speed(0.2).max_decimals(1).suffix(" Mb/s")).changed() {
                            set.bitrate = (mbps * 1e6) as u32;
                        }
                    });
                }
                row(ui, "Encoding speed", "Slower looks better at the same file size", |ui| {
                    choice(ui, "effort", &mut set.effort, &[(Effort::Fast, "Fastest".into()), (Effort::Balanced, "Balanced".into()), (Effort::Best, "Best quality".into())]);
                });
                row(ui, "Key frames", "More of them make the file quicker to scrub and cut, and bigger", |ui| {
                    choice(ui, "gop", &mut set.key_secs, &[(0.0, "Automatic".into()), (0.5, "Every ½ second".into()), (1.0, "Every second".into()), (2.0, "Every 2 seconds".into()), (5.0, "Every 5 seconds".into()), (10.0, "Every 10 seconds".into())]);
                });
            }
            if tab == 0 && picture {
                section(ui, "Picture");
                let big = set.big();
                row(ui, "Resolution", "Presets keep the timeline's shape; a custom size of another shape gets black bars", |ui| {
                    let (tw, th) = export::export_size(w, h, big);
                    // Only H.264 on the graphics card stops at 4096.
                    if !big && o.short == Some(4320) {
                        o.short = None;
                    }
                    let mut opts = vec![(None, format!("Timeline  {tw} × {th}"))];
                    let sizes = [4320, 2160, 1440, 1080, 720, 480].into_iter().skip(!big as usize);
                    opts.extend(sizes.map(|s| (Some(s), scaled(w, h, s, big))).map(|(s, (w, h))| (s, format!("{w} × {h}"))));
                    opts.push((Some(0), "Custom".into()));
                    let mut v = if o.size.is_some() { Some(0) } else { o.short };
                    if choice(ui, "render-size", &mut v, &opts) {
                        (o.short, o.size) = if v == Some(0) { (None, Some((tw, th))) } else { (v, None) };
                    }
                });
                if let Some((cw, ch)) = &mut o.size {
                    row(ui, "Custom size", "Width × height, 160 × 64 to 8192 each", |ui| {
                        ui.add(egui::DragValue::new(cw).range(160..=8192).speed(2.0).update_while_editing(false));
                        ui.label("×");
                        ui.add(egui::DragValue::new(ch).range(64..=8192).speed(2.0).update_while_editing(false));
                    });
                }
                let largest = o.size.map_or(if o.short.is_none() { w.max(h) } else { 0 }, |s| s.0.max(s.1));
                if !big && largest > 4096 {
                    row(ui, "", "", |ui| ui.weak("H.264 stops at 4096 a side. Choose H.265 for the full size."));
                }
                row(ui, "Frame rate", "Frames are repeated or dropped to fit", |ui| {
                    let mut opts = vec![(None, format!("Timeline  {}", rate_label((fps.0 as u32, fps.1 as u32))))];
                    opts.extend(RATES.iter().map(|&r| (Some(r), rate_label(r))));
                    opts.push((CUSTOM, "Custom".into()));
                    let mut v = if o.fps.is_some_and(|r| !RATES.contains(&r)) { CUSTOM } else { o.fps };
                    if choice(ui, "render-fps", &mut v, &opts) {
                        // Custom starts at a rate that isn't in the list, so it stays custom.
                        o.fps = if v == CUSTOM { Some((15, 1)) } else { v };
                    }
                    if v == CUSTOM {
                        let r = o.fps.unwrap_or((15, 1));
                        let mut v = r.0 as f64 / r.1.max(1) as f64;
                        if ui.add(egui::DragValue::new(&mut v).range(1.0..=120.0).speed(0.1).max_decimals(3).suffix(" fps").update_while_editing(false)).changed() {
                            o.fps = Some(rate_of(v));
                        }
                    }
                });
            }
            if tab == 1 && set.images() {
                ui.weak("Image sequences have no sound.");
            }
            if tab == 1 && !set.images() {
            let all = [(Sound::None, "None"), (Sound::Aac, "AAC"), (Sound::Mp3, "MP3"), (Sound::Flac, "FLAC (lossless)"), (Sound::Pcm, "PCM / WAV (uncompressed)")];
            row(ui, "Sound", "48 kHz stereo", |ui| {
                // Only what the file type can hold.
                let fits = |s: Sound| {
                    let mut t = Settings { sound: s, ..o.set.clone() };
                    t.fix();
                    t.sound == s
                };
                let opts: Vec<_> = all.into_iter().filter(|a| fits(a.0)).map(|(s, n)| (s, n.to_string())).collect();
                choice(ui, "sound", &mut o.set.sound, &opts);
            });
            if matches!(o.set.sound, Sound::Aac | Sound::Mp3) {
                row(ui, "Sound quality", "192 kb/s is plenty for most", |ui| choice(ui, "kbps", &mut o.set.sound_kbps, &[96, 128, 160, 192, 256, 320].map(|k| (k, format!("{k} kb/s")))));
            }
            }
            if tab == 2 {
            row(ui, "Processor use", "Frames with effects, grades, titles or resizing are made on every core at once", |ui| {
                ui.radio_value(&mut o.set.gentle, false, "Fastest");
                ui.radio_value(&mut o.set.gentle, true, "Half");
            });
            }
            o.set.fix();
            let marks = matches!((self.timeline.mark_in, self.timeline.mark_out), (Some(_), Some(_)));
            if tab == 2 {
            row(ui, "Render", &format!("Set In and Out marks on the timeline ({} and {}) to render part of it", self.keymap.label("mark_in"), self.keymap.label("mark_out")), |ui| {
                ui.radio_value(&mut self.render_range, false, "Entire timeline");
                ui.add_enabled_ui(marks, |ui| ui.radio_value(&mut self.render_range, true, "In/Out range"));
            });
            row(ui, "Files", "Individual clips makes a numbered file for every clip in that stretch, as it looks on the timeline", |ui| {
                ui.radio_value(&mut self.render_clips, false, "Single file");
                ui.radio_value(&mut self.render_clips, true, "Individual clips");
            });
            }
            if self.has_captions() {
                row(ui, "Subtitles", "Burned in, they're part of the picture. A separate .srt file goes beside the render, under the same name", |ui| {
                    ui.vertical(|ui| {
                        for (v, label) in [(Subtitles::BurnIn, "Burn into the picture"), (Subtitles::File, "Separate .srt file"), (Subtitles::Both, "Both"), (Subtitles::Off, "Leave out")] {
                            ui.radio_value(&mut self.prefs.render.subtitles, v, label);
                        }
                    });
                });
            }
            if !marks {
                self.render_range = false;
            }
            if self.prefs.render.set.needs_ffmpeg() && crate::ff::tool("ffmpeg").is_none() {
                ui.add(egui::Label::new(RichText::new("These settings need FFmpeg. MP4 on the graphics card with AAC up to 192 kb/s, or WAV, works without it.").color(Color32::from_rgb(230, 110, 90))).wrap());
                self.ffmpeg_ui(ui);
            }
        });
    }

    fn render_footer(&mut self, ui: &mut egui::Ui) {
        let set = self.prefs.render.set.clone();
        let (a, b) = self.render_span();
        let secs = (b - a) as f64 / SEC as f64;
        let sound = match set.sound {
            Sound::None => 0.0,
            Sound::Aac | Sound::Mp3 => set.sound_kbps as f64 * 1e3,
            Sound::Flac => 800e3,
            Sound::Pcm => 1536e3,
        };
        // Quality and editing codecs take what the picture needs.
        let known = set.codec == Codec::SoundOnly || !set.master() && set.rate != Rate::Quality;
        let bits = if set.codec == Codec::SoundOnly { sound } else { set.bitrate as f64 + sound };
        let size = if known { super::widgets::format_size((bits / 8.0 * secs) as u64) } else { "varies".into() };
        let missing = set.needs_ffmpeg() && crate::ff::tool("ffmpeg").is_none();
        ui.horizontal_centered(|ui| {
            ui.weak(RichText::new("Estimated File Size").size(11.5)).on_hover_text("From the bitrate; simple pictures come out smaller");
            ui.label(RichText::new(size).size(12.0));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.add_enabled(!self.timeline.is_empty() && !missing, egui::Button::new("Add to Render Queue").min_size(vec2(150.0, 26.0))).clicked() {
                    self.queue_renders();
                }
            });
        });
    }

    /// Add to the queue: the whole stretch, or each of its clips.
    fn queue_renders(&mut self) {
        let (a, b) = self.render_span();
        let name = self.file_name();
        let parts: Vec<(String, (i64, i64))> = if self.render_clips {
            let v = self.clip_spans(a, b);
            v.into_iter().enumerate().map(|(i, s)| (format!("{name} {:02}", i + 1), s)).collect()
        } else {
            vec![(name, (a, b))]
        };
        if parts.is_empty() {
            self.status = "There are no clips to render there".into();
        }
        for (name, span) in parts {
            let out = free_name(&self.render_dir(), &name, self.prefs.render.set.ext(), |p| self.jobs.iter().any(|j| same_name(&j.out, p)));
            if !self.add_job(out, span) {
                return;
            }
        }
    }

    /// Where each clip lies within `a..b`: the shown video clips, titles aside, else the audio ones. Clips over the same stretch count once.
    fn clip_spans(&self, a: i64, b: i64) -> Vec<(i64, i64)> {
        let of = |tracks: &[crate::timeline::Track]| {
            let clips = tracks.iter().filter(|t| !t.off).flat_map(|t| &t.clips).filter(|c| !c.disabled && !c.adjust && !super::is_generator(&self.media[c.media].path));
            let mut v: Vec<(i64, i64)> = clips.map(|c| (c.start.max(a), c.end().min(b))).filter(|(a, b)| b > a).collect();
            v.sort();
            v.dedup();
            v
        };
        Some(of(&self.timeline.video)).filter(|v| !v.is_empty()).unwrap_or_else(|| of(&self.timeline.audio))
    }

    /// The header's Quick Export: a preset and a file, and it starts.
    pub(super) fn quick_export_ui(&mut self, ui: &mut egui::Ui) {
        ui.add_enabled_ui(!self.timeline.is_empty(), |ui| {
            super::widgets::drop_menu(ui, "Quick Export", |ui| {
                for (n, o) in presets() {
                    if o.set.needs_ffmpeg() && crate::ff::tool("ffmpeg").is_none() || !ui.button(n).clicked() {
                        continue;
                    }
                    ui.close();
                    let ext = o.set.ext();
                    let name = format!("{}.{ext}", self.file_name());
                    let Some(out) = rfd::FileDialog::new().add_filter(ext.to_uppercase(), &[ext]).set_directory(self.render_dir()).set_file_name(name).save_file() else { continue };
                    let part = if self.render_span() == (0, self.timeline.duration()) { "" } else { " In to Out" };
                    if self.export_now(o, out, self.render_span(), ui.ctx()) {
                        self.status = format!("Exporting{part}; the Deliver page's render queue shows how far it is");
                    }
                }
            });
        });
    }

    /// Render with these settings, now or after what's being rendered. The Deliver page keeps its own.
    fn export_now(&mut self, o: Options, out: PathBuf, span: (i64, i64), ctx: &egui::Context) -> bool {
        let kept = std::mem::replace(&mut self.prefs.render, o);
        let added = self.add_job(out, span);
        self.prefs.render = kept;
        if added {
            let last = self.jobs.len() - 1;
            self.jobs[last].run = true;
            if self.render.is_none() { self.start_job(last, ctx) } else { self.queue_running = true }
        }
        added
    }

    /// Render a stretch with a built-in preset to a new file in the render folder.
    pub(super) fn render_preset(&mut self, preset: &str, name: &str, span: (i64, i64), ctx: &egui::Context) -> Result<PathBuf, String> {
        let Some((_, o)) = presets().into_iter().find(|p| p.0.eq_ignore_ascii_case(preset)) else {
            return Err(format!("There's no preset {preset:?}; there are {:?}", presets().iter().map(|p| p.0).collect::<Vec<_>>()));
        };
        if o.set.needs_ffmpeg() && crate::ff::tool("ffmpeg").is_none() {
            return Err("That preset needs FFmpeg, which isn't installed: Settings > Downloads gets it".into());
        }
        let name = if name.is_empty() { clean_name(&self.timelines[self.current_tl].name) } else { clean_name(name) };
        let out = free_name(&self.render_dir(), &name, o.set.ext(), |p| self.jobs.iter().any(|j| same_name(&j.out, p)));
        if !self.export_now(o, out.clone(), span, ctx) {
            return Err(self.status.clone());
        }
        self.status = format!("Rendering {}", out.display());
        Ok(out)
    }

    /// The queue, for AI apps.
    pub(super) fn renders(&self) -> Vec<serde_json::Value> {
        let percent = self.render.as_ref().map_or(0, |(p, len, ..)| p.load(Ordering::Relaxed) * 100 / (*len).max(1));
        let state = |j: &Job| match &j.state {
            State::Waiting => "waiting".into(),
            State::Rendering => format!("rendering, {percent} %"),
            State::Done(_) => "done".into(),
            State::Failed(e) => format!("failed: {e}"),
        };
        self.jobs.iter().map(|j| serde_json::json!({ "file": j.out, "state": state(j) })).collect()
    }

    /// Built-in and saved sets of settings.
    fn preset_ui(&mut self, ui: &mut egui::Ui) {
        use super::settings::row;
        let built = presets();
        let p = &mut self.prefs;
        let saved = p.render_presets.iter().find(|(_, o)| **o == p.render).map(|(n, _)| n.clone());
        let now = saved.clone().or(built.iter().find(|(_, o)| *o == p.render).map(|(n, _)| n.to_string()));
        row(ui, "Preset", "Start from a set of settings, then change what you like", |ui| {
            egui::ComboBox::from_id_salt("render-preset").selected_text(now.as_deref().unwrap_or("Custom")).width(220.0).show_ui(ui, |ui| {
                for (n, o) in built.into_iter().map(|(n, o)| (n.to_string(), o)).chain(p.render_presets.clone()) {
                    if ui.selectable_label(now.as_ref() == Some(&n), n).clicked() {
                        p.render = o;
                    }
                }
            });
            if let Some(n) = saved
                && ui.button("Delete").on_hover_text("Remove this saved preset").clicked()
            {
                p.render_presets.remove(&n);
            }
        });
        if now.is_none() {
            row(ui, "Save as preset", "Keep these settings under a name", |ui| {
                ui.add(egui::TextEdit::singleline(&mut self.preset_name).hint_text("Preset name").desired_width(150.0));
                let name = self.preset_name.trim().to_string();
                let ok = !name.is_empty() && !presets().iter().any(|b| b.0 == name);
                if ui.add_enabled(ok, egui::Button::new("Save")).clicked() {
                    p.render_presets.insert(name, p.render.clone());
                    self.preset_name.clear();
                }
            });
        }
    }

    fn queue_ui(&mut self, ui: &mut egui::Ui) {
        title(ui, "Render Queue", |_| {});
        egui::Panel::bottom("queue-footer").exact_size(44.0).frame(bare()).show(ui, |ui| {
            ui.add_space(8.0);
            let waiting = |only: bool| self.jobs.iter().filter(|j| matches!(j.state, State::Waiting) && (j.selected || !only)).count();
            let picked = self.jobs.iter().any(|j| j.selected);
            let label = match waiting(true) {
                _ if !picked => "Render All".into(),
                1 => "Render 1 Job".into(),
                n => format!("Render {n} Jobs"),
            };
            let ready = self.render.is_none() && waiting(picked) > 0;
            ui.vertical_centered(|ui| {
                let button = ui.add_enabled(ready, egui::Button::new(label).min_size(vec2(150.0, 28.0)));
                if button.on_hover_text("The selected jobs, or all that wait if none is. Click a job to select it, Ctrl+click adds").clicked() {
                    self.render_queue(ui.ctx());
                }
            });
        });
        if self.jobs.is_empty() {
            let r = ui.available_rect_before_wrap();
            return super::widgets::empty_state(ui, r, "No jobs in queue", "Add to Render Queue puts this timeline here");
        }
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| self.jobs_ui(ui));
    }

    fn jobs_ui(&mut self, ui: &mut egui::Ui) {
        ui.add_space(6.0);
        let (mut remove, mut click, mut again, mut edit) = (None, None, None, None);
        for (i, j) in self.jobs.iter().enumerate() {
            let row = ui.scope_builder(egui::UiBuilder::new().id_salt(("job", i)).sense(Sense::click()), |ui| {
                ui.set_min_width(ui.available_width());
                ui.style_mut().interaction.selectable_labels = false; // a click selects the job
                ui.horizontal(|ui| {
                    ui.strong(j.out.file_name().unwrap_or_default().to_string_lossy()).on_hover_text(j.out.display().to_string());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| match &j.state {
                        State::Rendering => {
                            if let Some((.., stop)) = &self.render
                                && ui.small_button("Stop").clicked()
                            {
                                stop.store(true, Ordering::Relaxed);
                            }
                        }
                        s => {
                            if ui.small_button("×").on_hover_text("Take it off the list (files stay)").clicked() {
                                remove = Some(i);
                            }
                            if matches!(s, State::Done(_)) && ui.small_button("Show").on_hover_text("Reveal in File Explorer").clicked() {
                                App::reveal(&j.out);
                            }
                        }
                    });
                });
                match &j.state {
                    State::Waiting => {
                        ui.weak("Waiting");
                    }
                    State::Rendering => {
                        if let Some((progress, total, started, _)) = &self.render {
                            let done = progress.load(Ordering::Relaxed) as f64 / (*total).max(1) as f64;
                            ui.add(egui::ProgressBar::new(done as f32).show_percentage());
                            let spent = started.elapsed().as_secs_f64();
                            if done > 0.01 && spent > 1.0 {
                                let left = (spent / done - spent).max(0.0);
                                ui.weak(format!("{} left  ·  {:.1}× real time", clock(left), done * *total as f64 / SEC as f64 / spent));
                            }
                            ui.ctx().request_repaint_after(Duration::from_millis(100));
                        }
                    }
                    State::Done(how) => {
                        let (short, more) = how.split_once('\n').unwrap_or((how, ""));
                        ui.weak(short).on_hover_text(more);
                    }
                    State::Failed(why) => {
                        ui.add(egui::Label::new(RichText::new(why).color(Color32::from_rgb(230, 110, 90))).wrap());
                    }
                }
            }).response;
            if j.selected {
                super::widgets::round_stroke(ui.painter(), row.rect.expand2(vec2(5.0, 2.0)), 3.0, egui::Stroke::new(1.5, super::ACCENT), egui::StrokeKind::Inside);
            }
            if row.clicked() {
                click = Some(i);
            }
            row.context_menu(|ui| {
                let (busy, new) = (matches!(j.state, State::Rendering), matches!(j.state, State::Waiting));
                if ui.add_enabled(!busy && !new, egui::Button::new("Clear Render Status")).on_hover_text("Make it wait again, to be rendered once more as it was. A file that's there already stays: the new one gets another name").clicked() {
                    again = Some(i);
                }
                if ui.add_enabled(!busy, egui::Button::new("Edit Job")).on_hover_text("Back to the render settings with it. Adding it again takes the timeline as it is then").clicked() {
                    edit = Some(i);
                }
                if ui.add_enabled(j.out.exists(), egui::Button::new("Show in File Explorer")).clicked() {
                    App::reveal(&j.out);
                }
                if ui.add_enabled(!busy, egui::Button::new("Remove")).clicked() {
                    remove = Some(i);
                }
            });
            ui.add_space(4.0);
        }
        let empty = ui.available_rect_before_wrap();
        if ui.allocate_rect(empty, Sense::click()).clicked() {
            self.jobs.iter_mut().for_each(|j| j.selected = false);
        }
        if let Some(i) = click {
            let (add, alone) = (ui.input(|i| i.modifiers.command), self.jobs.iter().filter(|j| j.selected).count() == 1);
            for (k, j) in self.jobs.iter_mut().enumerate() {
                // Clicking the only one selected lets go of it.
                j.selected = if k != i { add && j.selected } else { !(j.selected && (add || alone)) };
            }
        }
        if let Some(i) = again {
            self.render_again(i);
        }
        if let Some(i) = edit {
            let j = self.jobs.remove(i);
            self.render_name = if j.settings.images() { j.out.file_name() } else { j.out.file_stem() }.unwrap_or_default().to_string_lossy().into_owned();
            self.prefs.render_dir = j.out.parent().map(Path::to_path_buf);
            self.prefs.render = j.options;
            self.panels.render = true;
        }
        if let Some(i) = remove {
            self.jobs.remove(i);
        }
    }

    pub(super) fn render_again(&mut self, i: usize) {
        let out = again(&self.jobs, i);
        let j = &mut self.jobs[i];
        (j.out, j.state, j.run, j.replace) = (out, State::Waiting, false, false);
    }

    /// Write the queue to disk when it changed, so it's there at the next start.
    // shortcut: written whole on this thread at each change; use another one if long smart masks make that slow.
    pub(super) fn keep_queue(&mut self) {
        let mut h = std::hash::DefaultHasher::new();
        self.jobs.iter().for_each(|j| (&j.out, std::mem::discriminant(&j.state)).hash(&mut h));
        let (now, file) = (h.finish(), queue_file(&self.library.root));
        if !super::ONLY_WINDOW.load(Ordering::Relaxed) || std::mem::replace(&mut self.queue_seen, now) == now || self.jobs.is_empty() && !file.exists() {
            return;
        }
        let mut nests = HashMap::new();
        self.jobs.iter().for_each(|j| crate::nest::inside(&j.program, &mut nests));
        let nests: HashMap<_, _> = nests.iter().map(|(p, n)| (p, &**n)).collect();
        let write = || -> std::io::Result<()> {
            looks::LOOKS.take();
            let mut b = b"{\"jobs\":".to_vec();
            serde_json::to_writer(&mut b, &self.jobs)?;
            b.extend(b",\"nests\":");
            serde_json::to_writer(&mut b, &nests)?;
            let looks = looks::LOOKS.take(); // those the jobs and compound clips named
            b.extend(b",\"comps\":");
            serde_json::to_writer(&mut b, &looks.comps)?;
            b.extend(b",\"grades\":");
            serde_json::to_writer(&mut b, &looks.grades)?;
            b.push(b'}');
            crate::project::write_atomic(&file, &b)
        };
        let done = write();
        if let Err(e) = done {
            self.status = format!("Couldn't save the render queue: {e}");
        }
    }

    /// Render what's selected in the queue, or all that waits.
    pub(super) fn render_queue(&mut self, ctx: &egui::Context) {
        let picked = self.jobs.iter().any(|j| j.selected);
        self.jobs.iter_mut().for_each(|j| j.run = j.selected || !picked);
        self.queue_running = true;
        self.next_job(ctx);
    }

    /// The timeline time to render: all of it, or In to Out.
    pub(super) fn render_span(&self) -> (i64, i64) {
        let end = self.timeline.duration();
        match (self.render_range, self.timeline.mark_in, self.timeline.mark_out) {
            // Marks can be left behind the end when the timeline gets shorter.
            (true, Some(a), Some(b)) if b.min(end) > a => (a, b.min(end)),
            _ => (0, end),
        }
    }

    /// Add this timeline, with the current settings, to the queue. False if it can't go to `out`.
    pub(super) fn add_job(&mut self, out: PathBuf, (a, b): (i64, i64)) -> bool {
        let ext = self.prefs.render.set.ext();
        if !ext.is_empty() && !out.extension().is_some_and(|e| e.eq_ignore_ascii_case(ext)) {
            self.status = format!("These settings make a .{ext} file; give it that ending");
            return false;
        }
        if self.media.iter().any(|m| export::same_file(&m.path, &out)) {
            self.status = "That file is a clip in the media pool; pick another name".into();
            return false;
        }
        if self.jobs.iter().any(|j| same_name(&j.out, &out) && matches!(j.state, State::Waiting | State::Rendering)) {
            self.status = "A render to that file is already in the queue".into();
            return false;
        }
        let o = &self.prefs.render;
        // What the page shows, not what the program's own first clip has: that may be another one than the timeline's.
        let format = if o.short.is_none() && o.size.is_none() && o.fps.is_none() && (self.timeline.format.is_some() || self.canvas().is_none()) {
            self.timeline.format
        } else {
            let [w, h] = self.canvas().unwrap_or([1920, 1080]);
            let (width, height) = o.size.unwrap_or(o.short.map_or((w, h), |s| scaled(w, h, s, o.set.big())));
            let fps = self.fps();
            Some(Format { width, height, fps: o.fps.unwrap_or((fps.0 as u32, fps.1 as u32)) })
        };
        let settings = Settings { format, ..o.set.clone() };
        let subtitles = self.prefs.render.subtitles;
        let srt = matches!(subtitles, Subtitles::File | Subtitles::Both).then(|| self.captions_in(a, b)).filter(|c| !c.is_empty()).map(|c| crate::srt::write(&c));
        let before = self.timeline.clone();
        if matches!(subtitles, Subtitles::File | Subtitles::Off) {
            self.timeline.video.iter_mut().filter(|t| t.subtitle.is_some()).for_each(|t| t.off = true);
        }
        let program = self.output_program().range(a, b);
        self.timeline = before;
        // Added while all that waits is being rendered, it joins them.
        let run = self.queue_running && !self.jobs.iter().any(|j| matches!(j.state, State::Waiting) && !j.run);
        let replace = out.exists();
        self.jobs.push(Job { out, replace, program, settings, srt, state: State::Waiting, options: self.prefs.render.clone(), selected: false, run });
        true
    }

    fn start_job(&mut self, i: usize, ctx: &egui::Context) {
        // A file that came there while it waited stays.
        if !self.jobs[i].replace && self.jobs[i].out.exists() {
            self.jobs[i].out = again(&self.jobs, i);
        }
        let j = &mut self.jobs[i];
        j.state = State::Rendering;
        let (progress, stop) = (Arc::new(AtomicI64::new(0)), Arc::new(AtomicBool::new(false)));
        self.render = Some((progress.clone(), j.program.duration(), std::time::Instant::now(), stop.clone()));
        let (program, out, settings) = (j.program.clone(), j.out.clone(), j.settings.clone());
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            let result = export::export(&program, &out, &settings, &progress, &stop).map_err(|e| if stop.load(Ordering::Relaxed) { "Stopped".into() } else { format!("Render failed: {}", e.message()) });
            let _ = tx.send(Msg::Rendered(result));
            ctx.request_repaint();
        });
    }

    fn next_job(&mut self, ctx: &egui::Context) {
        match self.jobs.iter().position(|j| j.run && matches!(j.state, State::Waiting)) {
            Some(i) => self.start_job(i, ctx),
            None => self.queue_running = false,
        }
    }

    pub(super) fn render_finished(&mut self, result: Result<String, String>, ctx: &egui::Context) {
        let spent = self.render.take().map_or(0.0, |r| r.2.elapsed().as_secs_f64());
        if let Some(j) = self.jobs.iter_mut().find(|j| matches!(j.state, State::Rendering)) {
            self.status = match &result {
                Ok(_) => format!("Rendered {}", j.out.display()),
                Err(e) => e.clone(),
            };
            let speed = j.program.duration() as f64 / SEC as f64 / spent.max(0.01);
            let beside = j.srt.as_ref().filter(|_| result.is_ok()).map(|s| super::subtitles::write_beside(&j.out, j.settings.images(), s));
            let result = result.map(|how| beside.map_or(how.clone(), |s| format!("{how}\n{s}")));
            j.state = result.map_or_else(State::Failed, |how| State::Done(format!("Done in {}  ·  {speed:.1}× real time\n{how}", clock(spent))));
        }
        if self.queue_running {
            self.next_job(ctx);
        }
    }
}

#[cfg(test)]
mod tests {
    /// A part of the timeline comes out in the timeline's size and rate (its first clip's), not in those of the part's first clip.
    #[test]
    fn parts_are_rendered_in_the_timelines_format() {
        use crate::timeline::{Format, SEC};
        let dir = std::env::temp_dir().join("rustcut-test").join("part-format");
        let mut r = crate::app::tests::Rig::new(&dir);
        for (i, (width, height, fps)) in [(1920, 1080, 30), (640, 480, 25)].into_iter().enumerate() {
            let info = crate::mf::Info { width, height, fps: (fps, 1), duration: 5 * SEC, has_audio: false, still: false };
            r.app.media.push(crate::app::Media { path: format!("no-such-{i}").into(), name: i.to_string(), bin: 0, info, meta: Default::default(), thumb: None, thumb_px: None, offline: true });
            assert!(r.app.place_media(i, 0, 5 * SEC, i as i64 * 5 * SEC, false, Some(0), None));
        }
        assert!(r.app.add_job(dir.join("part.mp4"), (5 * SEC, 10 * SEC)) && r.app.add_job(dir.join("all.mp4"), (0, 10 * SEC)));
        assert!(!r.app.add_job(dir.join("PART.mp4"), (0, SEC)), "the same file for Windows");
        r.app.prefs.render_dir = Some(dir.join("gone"));
        assert!(r.app.render_dir().is_dir());
        // Another clip over the first one from the start: still the timeline's.
        assert!(r.app.place_media(1, 0, 5 * SEC, 0, false, Some(1), None) && r.app.add_job(dir.join("over.mp4"), (0, 10 * SEC)));
        assert!(r.app.jobs.iter().all(|j| j.settings.format == Some(Format { width: 1920, height: 1080, fps: (30, 1) })));
    }

    /// The queue is there again at the next start, compound clips included.
    #[test]
    fn the_queue_outlives_the_app() {
        use crate::timeline::{Format, SEC};
        let dir = std::env::temp_dir().join("rustcut-test").join("kept-queue");
        let mut r = crate::app::tests::Rig::new(&dir);
        let info = crate::mf::Info { width: 1920, height: 1080, fps: (30, 1), duration: 5 * SEC, has_audio: true, still: false };
        r.app.media.push(crate::app::Media { path: "no-such".into(), name: "a".into(), bin: 0, info, meta: Default::default(), thumb: None, thumb_px: None, offline: true });
        r.app.append_clip(0);
        let c = &mut r.app.timeline.audio[0].clips[0];
        (c.volume, c.fade_in) = (-7.3, SEC / 3);
        r.app.timeline.video[0].clips[0].grade = Some(std::sync::Arc::new(crate::grade::Grade { saturation: 0.3, ..Default::default() }));
        r.app.prefs.render.size = Some((1280, 720));
        assert!(r.app.add_job(dir.join("a.mp4"), (SEC, 4 * SEC)));
        let i = crate::app::effects::library().iter().position(|i| i.name == "Lower Third").unwrap();
        r.app.place_generated(i, SEC, 2 * SEC, None);
        r.app.selection = vec![crate::timeline::ClipRef { kind: crate::timeline::Kind::Video, track: 0, start: 0 }];
        r.app.new_compound();
        r.app.prefs.render.set.codec = super::Codec::Images;
        assert!(r.app.add_job(dir.join("b v1.2"), (0, 5 * SEC)), "{}", r.app.status);
        r.app.jobs[1].state = super::State::Rendering;
        r.step(vec![]);
        let file = super::queue_file(&dir);
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains("timeline:1#"));
        // The title cuts the clip in three; its grade is written once all the same.
        assert_eq!(text.matches("\"saturation\":0.3").count(), 1);
        let jobs = super::saved_jobs(&dir);
        assert_eq!(jobs.len(), 2);
        for (a, b) in jobs.iter().zip(&r.app.jobs) {
            assert!(a.program == b.program && a.settings == b.settings && a.options == b.options && (&a.out, &a.srt) == (&b.out, &b.srt) && matches!(a.state, super::State::Waiting));
        }
        assert_eq!(jobs[0].settings.format, Some(Format { width: 1280, height: 720, fps: (30, 1) }));
        // With another file by that name now it takes a new one; an entry that can't be read leaves the others alone.
        std::fs::create_dir(dir.join("b v1.2")).unwrap();
        std::fs::write(&file, text.replacen("\"jobs\":[", "\"jobs\":[{\"odd\":1},", 1)).unwrap();
        assert!(!dir.join("queue.old.json").exists());
        assert_eq!(super::saved_jobs(&dir).iter().map(|j| j.out.clone()).collect::<Vec<_>>(), [dir.join("a.mp4"), dir.join("b v1.2 (2)")]);
        assert!(dir.join("queue.old.json").exists());
        r.app.jobs.clear();
        r.step(vec![]);
        assert!(super::saved_jobs(&dir).is_empty());
    }

    #[test]
    fn renders_never_reuse_a_name() {
        let dir = std::env::temp_dir().join("rustcut-test").join("names");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.mp4"), "").unwrap();
        assert_eq!(super::free_name(&dir, "a", "mp4", |_| false), dir.join("a (2).mp4"));
        assert_eq!(super::free_name(&dir, "a", "mp4", |p| p == dir.join("a (2).mp4")), dir.join("a (3).mp4"));
        assert_eq!(super::free_name(&dir, "b", "mp4", |_| false), dir.join("b.mp4"));
        assert_eq!(super::free_name(&dir, "Cut", "mp4", |p| super::same_name(&dir.join("cut.MP4"), p)), dir.join("Cut (2).mp4"));
        assert_eq!(super::free_name(&dir, "a.mp4", "", |_| false), dir.join("a.mp4 (2)"));
        assert_eq!(["My: cut?", " ..", "a/b."].map(super::clean_name), ["My_ cut_", "Untitled", "a_b"]);
    }

    #[test]
    fn render_sizes_keep_the_timelines_shape() {
        assert_eq!(super::scaled(1920, 1080, 720, false), (1280, 720));
        assert_eq!(super::scaled(1080, 1920, 720, false), (720, 1280));
        assert_eq!(super::scaled(1280, 720, 2160, false), (3840, 2160));
    }

    #[test]
    fn presets_make_sense_and_survive_saving() {
        for (name, o) in super::presets() {
            let mut fixed = o.set.clone();
            fixed.fix();
            assert_eq!(fixed, o.set, "{name} holds together");
            let back: super::Options = serde_json::from_str(&serde_json::to_string(&o).unwrap()).unwrap();
            assert_eq!(back, o, "{name}");
        }
        assert_eq!((super::clock(75.4), super::clock(3725.0)), ("1:15".into(), "1:02:05".into()));
    }
}
