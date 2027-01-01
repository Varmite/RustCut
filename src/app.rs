//! Application state and the frame loop. Each page lives in its own file under `app/`.

mod ai;
mod clean;
mod color;
mod compose;
mod connect;
mod cutting;
mod deliver;
mod downloads;
mod edit;
#[cfg(test)]
mod edit_tests;
mod effects;
mod eq;
mod gallery;
mod icons;
mod index;
mod grading;
mod keymap;
mod listen;
mod sound;
mod subtitles;
mod transcribe;
mod keys;
mod manager;
mod media;
mod settings;
mod skim;
mod smart;
mod timelines;
mod widgets;
mod window;

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};

use serde::{Deserialize, Serialize};

use eframe::egui::{self, Align, Color32, Key, Layout, RichText, TextureHandle, TextureOptions, vec2};

use crate::audio::Audio;
use crate::cache::{self, CACHE};
use crate::comp::{Comp, Node};
use crate::grade::Grade;
use crate::decode::{AUDIO_EXTS, Decoder, IMAGE_EXTS, VIDEO, VIDEO_EXTS, VideoOut, is_generator, is_made, is_media};
use crate::mf::{self, Gpu, Info};
use crate::monitor::{Fps, Monitor};
use crate::player::{Frame, Layer, Program, Seg, Stack};
use crate::project::{self, Library, MediaRef, Meta, Project, Thumb};
use crate::timeline::{Clip, ClipRef, Kind, Piece, SEC, Shown, Span, Timeline, Track};

pub const ACCENT: Color32 = Color32::from_rgb(230, 75, 61);

/// Drag-and-drop payloads.
pub struct DragMedia(pub Vec<usize>);

/// What happens to a file once it's imported.
#[derive(Clone, Copy, PartialEq)]
pub enum Then {
    Pool,
    /// At the end of the timeline.
    Append,
    /// On the timeline at `at`, on tracks `v` and `a`. Files dropped together share `first`.
    Place { at: i64, v: usize, a: usize, first: std::time::Instant },
}
pub struct DragTimeline(pub usize);
pub struct DragFiles(pub Vec<PathBuf>);

pub struct Media {
    pub path: PathBuf,
    pub name: String,
    pub bin: usize,
    pub info: Info,
    pub meta: Meta,
    pub thumb: Option<TextureHandle>,
    pub thumb_px: Option<Thumb>,
    pub offline: bool,
}

/// What the background prober found out about a file.
pub enum Probe {
    Pending,
    Ok { info: Info, thumb: Option<TextureHandle>, px: Option<Thumb> },
    Failed(String),
}

enum Msg {
    Probed(PathBuf, Result<(Info, Option<Frame>), String>),
    Rendered(Result<String, String>),
    /// With the job's stop flag, which tells jobs apart.
    Track(Arc<AtomicBool>, compose::TrackMsg),
    Wave(PathBuf, Vec<u8>),
    /// Files found for clips whose own are gone: old and new path.
    /// What was found, and how many weren't.
    Relinked(Vec<(PathBuf, PathBuf)>, usize),
    /// These of the missing files are there.
    Back(HashSet<(PathBuf, u64, Option<std::time::SystemTime>)>),
    /// How loud clips of timeline `tl` are.
    Loudness { tl: usize, found: Vec<(ClipRef, Clip, crate::loud::Loud)>, how: sound::Normalize },
    /// A frame of the pool clip under the pointer.
    Skimmed(PathBuf, Frame),
    /// What was said on timeline `tl`; `stop` says which transcription this is from.
    Transcribed { tl: usize, words: Result<Vec<crate::speech::Word>, String>, stop: Arc<std::sync::atomic::AtomicBool> },
    /// Scene cuts found in clips of a timeline.
    Scenes(usize, Result<cutting::Found, String>),
    /// The beats in clips of timeline .0, in its time.
    Beats(usize, Vec<(ClipRef, Clip, Vec<i64>)>),
    /// How much later than `still` the sound of each clip begins (None: nothing in common).
    LinedUp { tl: usize, still: (ClipRef, Clip), found: Vec<(ClipRef, Clip, Option<i64>)> },
    /// Grades worked out from the picture, for clips of timeline .0, and how many clips had none to measure.
    Graded(usize, grading::Found, usize),
    /// Something finished: for the status line.
    Note(String),
    /// An AI app wants something done.
    Ai(crate::mcp::Call),
}

#[derive(PartialEq, Clone, Copy)]
pub enum Page {
    Media,
    Edit,
    Compose,
    Color,
    Sound,
    Deliver,
}

/// Which panels are open, beyond the ones that were always there. Kept between starts (`Prefs::panels`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Panels {
    /// Color page: stills, LUTs or the media pool beside the nodes.
    gallery: Option<usize>,
    strip: bool,
    color_timeline: bool,
    color_nodes: bool,
    color_fx: bool,
    scopes: bool,
    comp_pool: bool,
    comp_strip: bool,
    comp_nodes: bool,
    comp_inspector: bool,
    /// Two viewers side by side on the Edit page (None: only when the picture isn't tall).
    two: Option<bool>,
    /// Handles in the Edit page's viewer that move, size and turn the selected clip.
    transform: bool,
    metadata: bool,
    /// Edit page inspector: video, audio, effects or file.
    inspector_tab: usize,
    /// The mixer on the Edit and the Sound page.
    mixer: [bool; 2],
    sound_pool: bool,
    sound_meters: bool,
    sound_inspector: bool,
    /// Edit page: the list of clips and markers.
    index: bool,
    render: bool,
    queue: bool,
    /// Deliver page: video, audio or file settings.
    render_tab: usize,
}

impl Default for Panels {
    fn default() -> Self {
        Self {
            gallery: Some(0),
            strip: true,
            color_timeline: true,
            color_nodes: true,
            color_fx: true,
            scopes: true,
            comp_pool: true,
            comp_strip: false,
            comp_nodes: true,
            comp_inspector: true,
            two: None,
            transform: false,
            metadata: false,
            inspector_tab: 0,
            mixer: [false, true],
            sound_pool: false,
            sound_meters: true,
            sound_inspector: false,
            index: false,
            render: true,
            queue: true,
            render_tab: 0,
        }
    }
}

/// Pages and their names (their shortcuts are the keymap's `page.<name>` actions).
pub const PAGES: [(Page, &str); 6] = [(Page::Media, "Media"), (Page::Edit, "Edit"), (Page::Compose, "Compose"), (Page::Color, "Color"), (Page::Sound, "Sound"), (Page::Deliver, "Deliver")];

#[derive(PartialEq, Clone, Copy)]
pub enum Tool {
    Select,
    Blade,
    /// Edges ripple, cuts roll, and dragging a clip slips its source.
    Trim,
}

/// Three-point edits from the source viewer.
#[derive(PartialEq, Clone, Copy)]
pub enum SourceEdit {
    Insert,
    Overwrite,
    Append,
    /// What's at the playhead (or In to Out) is swapped for the source, with the frames under both playheads lined up.
    Replace,
    /// On the first free tracks above everything there.
    OnTop,
    /// In place of what's at the playhead (or In to Out), and what follows moves by the difference.
    RippleOverwrite,
    /// At the speed that fills In to Out, or the clip or gap at the playhead.
    FitToFill,
}

/// These in the Edit menu, by action.
const SOURCE_EDITS: [(&str, &str, SourceEdit); 7] = [
    ("insert", "Insert", SourceEdit::Insert),
    ("overwrite", "Overwrite", SourceEdit::Overwrite),
    ("replace", "Replace", SourceEdit::Replace),
    ("on_top", "Place on Top", SourceEdit::OnTop),
    ("ripple_overwrite", "Ripple Overwrite", SourceEdit::RippleOverwrite),
    ("fit_to_fill", "Fit to Fill", SourceEdit::FitToFill),
    ("append", "Append at End", SourceEdit::Append),
];

/// Three-point editing: from the source marks, the timeline marks and the playhead, the source range to
/// use and where it goes. Two timeline marks set the length; an Out mark alone back-times (the edit ends
/// there). `len` is the clip's default length, `dur` the most the source has.
pub fn three_point(src: (Option<i64>, Option<i64>), tl: (Option<i64>, Option<i64>), playhead: i64, len: i64, dur: i64) -> (i64, i64, i64) {
    let fill = match tl {
        (Some(i), Some(o)) if o > i => Some(o - i),
        _ => None,
    };
    let (a, b) = match (src, fill) {
        // Source Out only: the edit ends at it.
        ((None, Some(o)), Some(l)) => ((o.min(dur) - l).max(0), o.min(dur)),
        ((i, _), Some(l)) => {
            let i = i.unwrap_or(0);
            (i, (i + l).min(dur))
        }
        ((i, o), None) => (i.unwrap_or(0), o.unwrap_or(len).min(dur)),
    };
    let at = match tl {
        (Some(i), _) => i,
        (None, Some(o)) => (o - (b - a)).max(0),
        (None, None) => playhead,
    };
    (a, b, at)
}

#[derive(PartialEq, Clone, Copy)]
pub enum Sort {
    Name,
    Duration,
    Resolution,
    Rate,
    Used,
    Added,
}

pub enum Dialog {
    /// The first start: what's being fetched, and what else there is.
    Welcome,
    /// The first start after an update that has something new to download.
    News,
    /// Make captions of what's said, or share the words of a track's captions out again.
    Transcribe(transcribe::Source),
    /// There's a new version.
    Update,
    NewProject(String),
    RenameProject { id: String, name: String },
    DeleteProject { id: String, name: String },
    DeleteTimeline(usize),
    RenameBin { index: usize, name: String },
    /// A smart bin's name and rules. None: a new one.
    SmartBin { index: Option<usize>, bin: project::SmartBin },
    /// A timeline marker's name, note and colour.
    EditMarker { index: usize, m: crate::timeline::Marker },
    /// Name a new timeline (`index` None), which starts with the pool items `media`, or rename one. `format`: its settings
    /// too, not only the name.
    NameTimeline { index: Option<usize>, name: String, media: Vec<usize>, format: Option<(Option<crate::timeline::Format>, bool)> },
    RemoveMedia(Vec<usize>),
    /// Set these audio clips' levels.
    Normalize(Vec<ClipRef>),
    /// Cut the silence out of these audio clips.
    Silence(Vec<ClipRef>),
    /// Which of the copied clip's settings to paste.
    PasteAttributes,
    /// How long the selected clips should last, as typed.
    ClipDuration(String),
    /// Turn these audio clips down while another track (None: any) is heard.
    Duck(Vec<ClipRef>, Option<usize>, Option<(listen::Duck, Option<usize>, String)>),
    /// A project's backups: what each is, and its file.
    Backups { id: String, list: Vec<(String, PathBuf)> },
    /// The window was closed, but saving failed.
    Unsaved,
    /// These files weren't in the folder picked: look through the ones inside it?
    RelinkDeeper { dir: PathBuf, missing: Vec<PathBuf> },
}

/// Media page file browser.
#[derive(Default)]
pub struct Browser {
    pub dir: Option<PathBuf>,
    pub back: Vec<PathBuf>,
    pub forward: Vec<PathBuf>,
    pub listing: Vec<DirItem>,
    pub listed: Option<PathBuf>,
    pub subdirs: HashMap<PathBuf, Vec<PathBuf>>,
    pub selected: Vec<PathBuf>,
    pub list_view: bool,
    pub search: String,
    /// Shortcut folders and drives (with usage), read once and on refresh.
    pub roots: Vec<(PathBuf, String)>,
}

pub struct DirItem {
    pub path: PathBuf,
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
}

/// Project manager screen state.
pub struct Manager {
    pub entries: Vec<project::Entry>,
    pub thumbs: HashMap<String, TextureHandle>,
    pub selected: Option<String>,
    pub search: String,
    pub list_view: bool,
    pub tile: f32,
    pub by_name: bool,
    pub details: bool,
}

/// No other RustCut was open when this one started. Only then it keeps the render queue: two would overwrite each other's.
pub static ONLY_WINDOW: AtomicBool = AtomicBool::new(true);

pub struct App {
    library: Library,
    manager: Manager,
    /// Library id of the open project; None shows the project manager.
    open: Option<String>,
    project_name: String,
    created: u64,
    saved: Option<Project>,
    /// The window may close with changes that can't be saved.
    leave: bool,
    /// A live save being written, and what `saved` is once it's done.
    saving: Option<std::thread::JoinHandle<std::io::Result<Project>>>,
    /// Keeps other windows out of the open project.
    lock: Option<std::fs::File>,
    /// Missing files are looked for again now and then: when last, and which were there (each is read again once).
    looked: Option<std::time::Instant>,
    back: HashSet<(PathBuf, u64, Option<std::time::SystemTime>)>,
    /// FFmpeg is being installed.
    ffmpeg_coming: bool,
    /// The pointer has left the spot where it went down on the timeline.
    drag_moved: bool,

    bins: Vec<String>,
    bin_parent: Vec<usize>,
    smart_bins: Vec<project::SmartBin>,
    /// The smart bin the pool shows. `bin` stays the one new files and timelines go to.
    smart_bin: Option<usize>,
    /// Every timeline in the project; `self.timeline` is the open one (`timelines[current_tl]`, whose
    /// own content is kept empty while it's open). Undo history is kept per timeline in `tl_undo`.
    timelines: Vec<project::NamedTimeline>,
    current_tl: usize,
    tl_undo: Vec<(Vec<Timeline>, Vec<Timeline>)>,
    media: Vec<Media>,
    timeline: Timeline,
    page: Page,

    audio: Audio,
    volume: f32,
    muted: bool,
    meters: [f32; 2],
    timeline_mon: Monitor,
    source_mon: Monitor,
    /// File shown in the source viewer (Media page).
    source: Option<PathBuf>,

    // media pool
    bin: usize,
    selected_media: Option<usize>,
    /// Every clip picked in the pool, `selected_media` among them (`pool_selected`).
    pool_sel: Vec<usize>,
    /// The page whose media pool was pressed last: Delete is for its clips.
    pool_focus: Option<Page>,
    /// A box being dragged in the pool: where it began, and what was picked before.
    pool_box: Option<(egui::Pos2, Vec<usize>)>,
    pool_list_view: bool,
    pool_search: String,
    pool_sort: Sort,
    /// Largest or last first.
    pool_desc: bool,

    // media page
    browser: Browser,
    show_storage: bool,
    show_meters: bool,
    show_metadata: bool,

    // edit page
    selection: Vec<ClipRef>,
    undo: Vec<Timeline>,
    redo: Vec<Timeline>,
    tool: Tool,
    drag: Option<edit::Drag>,
    /// The source viewer (not the timeline viewer) has the keyboard on the Edit page.
    source_focus: bool,
    /// Settings ▸ AI: what AI apps reach while it's on, what they asked for, and the page that connects them.
    ai_server: Option<crate::mcp::Server>,
    ai_calls: VecDeque<crate::mcp::Call>,
    connect: connect::Connect,
    /// Source viewer in and out (out is exclusive).
    source_marks: (Option<i64>, Option<i64>),
    pps: f64,
    scroll: f64,
    show_pool: bool,
    /// The Effects tab beside the media pool, and the transition selected on the timeline.
    effects: effects::Tab,
    cut_sel: Option<effects::CutRef>,
    /// The video and the audio track that edits from the source viewer and the pool go to. None: that half is left out.
    dest: [Option<usize>; 2],
    /// The empty stretch of a track last clicked (`App::gap`).
    gap_sel: Option<(Kind, usize, i64, i64)>,
    /// The edit picked to be trimmed with keys, read through `App::edit_point`.
    edit_point: Option<(effects::CutRef, cutting::Side)>,
    index_search: String,
    /// The zoom that Zoom to Fit goes back to when it's used again.
    zoom_back: Option<f64>,
    /// Where the playhead was when the selection last followed it (`Prefs::follow_selection`).
    followed: i64,
    /// The volume keyframe last clicked: its clip and source time. Delete removes it.
    vol_key: Option<(ClipRef, i64)>,
    /// Captions' compositions (`caption_comp`).
    captions: std::cell::RefCell<subtitles::Made>,
    /// The track whose name is being typed, and what is typed.
    renaming: Option<(crate::timeline::Kind, usize, String)>,
    /// A time being typed in a viewer (true: the source viewer's).
    time_entry: Option<(bool, String)>,
    scenes: Option<cutting::Scenes>,
    /// The running transcription, and what one heard for a timeline (by number) that isn't open.
    listening: Option<crate::speech::Job>,
    /// Dynamic Zoom's boxes show in the timeline viewer.
    zoom_edit: bool,
    /// Results that came during a drag.
    msgs_held: Vec<Msg>,
    transcript: Option<(usize, Vec<crate::speech::Word>)>,
    /// The new version was offered.
    update_asked: bool,
    /// Where the Edit timeline's zoom and scroll are gliding to.
    tl_glide: Option<(f64, f64)>,
    /// "Custom" is picked for the timeline's size and rate (Settings ▸ Project), even if the value is a preset's.
    custom_format: [bool; 2],
    show_inspector: bool,
    panels: Panels,
    window_size: egui::Vec2,
    /// One viewer fills the screen, and when that began (egui's time).
    cinema: bool,
    cinema_from: Option<f64>,
    /// Saved grades with a picture (Color page), and their textures by picture.
    stills: Vec<project::Still>,
    still_tex: HashMap<String, TextureHandle>,
    /// The clip selected in the gallery.
    still_sel: Option<usize>,
    /// Peak level of each audio track, for the mixer.
    track_levels: Vec<f32>,
    /// How the frame's colours are spread, drawn behind the curves: frame number, then R, G, B.
    histogram: (u64, [[f32; 128]; 3]),
    /// Compose page: the left viewer, showing the node being looked at.
    node_mon: Monitor,
    /// Deliver page: the file's name (empty: the timeline's).
    render_name: String,

    // compose page
    /// The node the inspector shows; `comp_multi` is every selected node (it includes `comp_sel`).
    comp_sel: Option<u32>,
    /// Where the Add Node shortcut's menu is open.
    node_menu: Option<egui::Pos2>,
    /// The search in it, and the row picked with the arrows (None: it's just being opened); the node added last.
    node_find: Option<(String, usize)>,
    node_last: Option<&'static str>,
    comp_multi: Vec<u32>,
    /// Drag-select in the node editor: start (canvas coordinates) and what was selected before (Ctrl adds).
    comp_band: Option<(egui::Pos2, Vec<u32>)>,
    /// Node shown in the viewer instead of the output (Compose page only).
    comp_view: Option<u32>,
    /// Node shown in the right viewer instead of the output, and the clip that's for.
    comp_right: Option<(u32, ClipRef)>,
    comp_pan: egui::Vec2,
    /// How big the node editor draws its nodes; 0 fits them all in the next frame.
    comp_zoom: f32,
    /// Output of this node is being wired to an input.
    comp_wire: Option<u32>,
    /// The node being Shift-dragged out of its wires.
    comp_pull: Option<u32>,
    /// Nodes copied on the Compose page, and where their clip's source began (keys keep their place in the clip).
    node_board: (Vec<Node>, (i64, (i64, bool))),
    /// The node being renamed on its tile, and the name so far.
    node_rename: Option<(u32, String)>,
    overlay_drag: Option<compose::Handle>,
    track_job: Option<compose::TrackJob>,
    show_keys: bool,
    show_spline: bool,

    // settings
    prefs: settings::Prefs,
    /// What's on disk, to notice changes.
    prefs_saved: settings::Prefs,
    /// The Settings window's page, when it's open.
    settings_page: Option<settings::Page>,
    /// Where the Settings window was put when it opened (None: centre it again).
    settings_at: Option<egui::Pos2>,
    /// A mouse button is down in the Settings window (a slider is being dragged).
    settings_held: bool,
    /// When the project was last saved by auto-save (or opened).
    autosaved: std::time::Instant,
    renderer: cache::Renderer,
    keymap: keymap::Keymap,
    keymap_ed: keymap::Editor,
    /// Curves hidden in the Spline panel, by value name.
    spline_hidden: std::collections::HashSet<String>,
    /// Selected keys: node, the values each covers (empty: the whole node) and its time.
    key_sel: Vec<keys::KeySel>,
    /// The clip those keys are in: another one can have the same nodes.
    key_clip: Option<ClipRef>,
    key_drag: Option<keys::KeyDrag>,
    handle_drag: Option<keys::HandleDrag>,
    /// The box being dragged round keys: in the Spline panel?, where it began, and what was selected before.
    key_box: Option<(bool, egui::Pos2, Vec<keys::KeySel>)>,
    /// The part of the clip the key panels show (0..1), and which clip that's for; how far the rows are scrolled.
    key_view: Option<(ClipRef, f64, f64)>,
    key_scroll: f32,
    spline: keys::Spline,
    /// The Keyframes or Spline panel was pressed last: Delete is for its keys, not the nodes.
    key_focus: bool,
    /// Timeline before the composition/grade edit in progress: one undo step per gesture.
    look_before: Option<Timeline>,
    /// Smart Mask: strokes add (or take away), show the selection, the stroke being drawn, a run to start, and
    /// the selection as last drawn.
    smart_add: bool,
    smart_show: bool,
    smart_stroke: Vec<[f32; 2]>,
    smart_go: Option<smart::Go>,
    smart_tex: Option<((Arc<str>, bool), egui::TextureHandle)>,

    // color page
    desk: grading::Desk,
    grade_bypass: bool,
    /// With the file it was made on.
    grade_clipboard: Option<(PathBuf, Grade)>,
    /// Clips copied on the Edit page (Ctrl+C), pasted at the playhead (Ctrl+V).
    clip_board: crate::timeline::Clipboard,
    /// The clip whose composition was copied.
    comp_board: Option<crate::timeline::Clip>,
    /// Width of the timeline's track area last frame, for zoom to fit.
    tl_width: f32,
    /// How far the video and the audio tracks are scrolled away from the line between them, and where that line is
    /// (a share of the height; None: by what they need) while they don't all fit.
    tl_vscroll: [f32; 2],
    tl_split: Option<f32>,
    curve_channel: usize,
    /// Which curves are shown: 0 the custom ones, then `grade::HUE_CURVES`.
    curve_kind: usize,
    /// Track the window, these ways (true: forwards), once the grade is stored.
    window_go: Vec<bool>,
    /// The selected colour node (0 = the first).
    color_node: usize,
    /// The panel beside the wheels: curves, qualifier or window.
    color_tab: usize,
    /// Show what the selected node is limited to.
    color_highlight: bool,
    /// What a click or drag in the viewer does with the colours under it.
    color_pick: Option<grading::Pick>,
    /// Scroll of the Color page's node area.
    color_pan: egui::Vec2,
    scope: color::Scope,
    scope_tex: Option<(egui::TextureHandle, u64, color::Scope)>,

    // deliver page
    /// The render running now: progress, its length, and the flag that stops it.
    render: Option<(Arc<AtomicI64>, i64, std::time::Instant, Arc<AtomicBool>)>,
    jobs: Vec<deliver::Job>,
    /// What the queue was when it was last written (`keep_queue`).
    queue_seen: u64,
    /// Start the next waiting job when one finishes.
    queue_running: bool,
    /// Being typed on the Deliver page.
    preset_name: String,
    /// Render just the In to Out range.
    render_range: bool,
    /// The open timeline's marks when `render_range` last followed them.
    marks_seen: (usize, Option<i64>, Option<i64>),
    /// Each clip as a file of its own.
    render_clips: bool,

    tx: Sender<Msg>,
    /// A timeline to open once nothing is being drawn any more, and where to go in it.
    go_to: Option<(usize, Option<i64>)>,
    /// Audio peaks per file for timeline waveforms (`WAVE_RATE` a second, 0..255); empty while reading.
    waves: HashMap<PathBuf, Arc<Vec<u8>>>,
    rx: Receiver<Msg>,
    prober: Sender<(PathBuf, Option<i64>)>,
    skim: Option<skim::Skim>,
    skimmer: Option<Sender<(PathBuf, i64)>>,
    probes: HashMap<PathBuf, Probe>,
    /// Files waiting for their probe before joining the pool, in order: (path, bin, append to timeline).
    imports: VecDeque<(PathBuf, usize, Then)>,
    /// Pool items' new files being read: their size and length replace the old ones.
    relinking: std::collections::HashSet<PathBuf>,
    /// Files being dragged over the window from Windows: where they are, and once let go which they are.
    file_drag: Option<egui::Pos2>,
    file_drop: Vec<PathBuf>,
    file_wait: Vec<PathBuf>,
    status: String,
    dialog: Option<Dialog>,
}

impl App {
    pub fn new(cc: &eframe::CreationContext) -> Self {
        // Neutral dark greys, small type, flat controls.
        let mut v = egui::Visuals::dark();
        v.panel_fill = widgets::PANEL;
        v.window_fill = widgets::PANEL;
        v.extreme_bg_color = Color32::from_rgb(20, 20, 22);
        v.faint_bg_color = Color32::from_rgb(36, 36, 39);
        v.selection.bg_fill = Color32::from_rgb(98, 44, 40);
        v.selection.stroke.color = Color32::from_gray(240);
        v.widgets.noninteractive.bg_stroke.color = widgets::LINE;
        for (w, fill, edge) in [(&mut v.widgets.inactive, widgets::FIELD, 58), (&mut v.widgets.hovered, Color32::from_gray(44), 92), (&mut v.widgets.active, Color32::from_gray(54), 110)] {
            w.weak_bg_fill = fill;
            w.bg_fill = fill;
            w.corner_radius = egui::CornerRadius::ZERO; // only squircles round things (widgets::squircle)
            w.bg_stroke = egui::Stroke::new(1.0, Color32::from_gray(edge));
            w.expansion = 0.0;
        }
        v.widgets.inactive.fg_stroke.color = Color32::from_gray(200);
        v.handle_shape = egui::style::HandleShape::Circle;
        v.window_corner_radius = egui::CornerRadius::ZERO;
        v.menu_corner_radius = egui::CornerRadius::ZERO;
        cc.egui_ctx.set_visuals(v);
        // Windows' own interface font; egui's stays for what it lacks.
        if let Ok(bytes) = std::fs::read("C:/Windows/Fonts/segoeui.ttf") {
            let mut fonts = egui::FontDefinitions::default();
            fonts.font_data.insert("segoe".into(), Arc::new(egui::FontData::from_owned(bytes)));
            fonts.families.entry(egui::FontFamily::Proportional).or_default().insert(0, "segoe".into());
            cc.egui_ctx.set_fonts(fonts);
        }
        cc.egui_ctx.all_styles_mut(|s| {
            use egui::{FontId, TextStyle};
            for (t, size) in [(TextStyle::Body, 12.5), (TextStyle::Button, 12.5), (TextStyle::Small, 10.0), (TextStyle::Heading, 15.0), (TextStyle::Monospace, 12.0)] {
                let mono = t == TextStyle::Monospace;
                s.text_styles.insert(t, if mono { FontId::monospace(size) } else { FontId::proportional(size) });
            }
            s.spacing.item_spacing = egui::vec2(6.0, 4.0);
            s.spacing.button_padding = egui::vec2(6.0, 2.0);
        });

        let ctx = cc.egui_ctx.clone();
        let (tx, rx) = channel();
        std::thread::spawn(|| {
            crate::clean::trim(crate::clean::KEEP);
            crate::nvafx::tidy();
        });
        let prober = spawn_prober(tx.clone(), ctx.clone());
        let library = Library { root: Library::default_root() };
        let prefs = settings::Prefs::load(&library.root);
        ctx.set_zoom_factor(prefs.ui_scale);
        ctx.options_mut(|o| o.zoom_with_keyboard = false); // Ctrl+= is for the timeline; the interface's size is a setting
        prefs.set_motion(&ctx);
        let mut app = Self {
            prefs_saved: prefs.clone(),
            prefs,
            settings_page: None,
            settings_at: None,
            settings_held: false,
            autosaved: std::time::Instant::now(),
            renderer: cache::Renderer::new(ctx.clone()),
            keymap: keymap::Keymap::load(&library.root),
            keymap_ed: keymap::Editor::default(),
            go_to: None,
            waves: HashMap::new(),
            manager: Manager { entries: Vec::new(), thumbs: HashMap::new(), selected: None, search: String::new(), list_view: false, tile: 230.0, by_name: false, details: false },
            library,
            open: None,
            project_name: String::new(),
            created: 0,
            saved: None,
            saving: None,
            lock: None,
            looked: None,
            back: HashSet::new(),
            ffmpeg_coming: false,
            drag_moved: false,
            bins: vec!["Master".into()],
            bin_parent: vec![0],
            smart_bins: Vec::new(),
            smart_bin: None,
            timelines: vec![project::NamedTimeline::new("Timeline 1", 0)],
            current_tl: 0,
            tl_undo: vec![Default::default()],
            media: Vec::new(),
            timeline: Timeline::default(),
            page: Page::Edit,
            audio: Audio::new(),
            volume: 1.0,
            muted: false,
            meters: [0.0; 2],
            timeline_mon: Monitor::new(&ctx, "timeline-viewer"),
            source_mon: Monitor::new(&ctx, "source-viewer"),
            source: None,
            bin: 0,
            selected_media: None,
            pool_sel: Vec::new(),
            pool_focus: None,
            pool_box: None,
            pool_list_view: false,
            pool_search: String::new(),
            pool_sort: Sort::Added,
            pool_desc: false,
            browser: Browser::default(),
            show_storage: true,
            show_meters: true,
            show_metadata: true,
            selection: Vec::new(),
            undo: Vec::new(),
            redo: Vec::new(),
            tool: Tool::Select,
            drag: None,
            source_focus: false,
            ai_server: None,
            ai_calls: VecDeque::new(),
            connect: Default::default(),
            source_marks: (None, None),
            pps: 40.0,
            scroll: 0.0,
            comp_sel: None,
            node_menu: None,
            node_find: None,
            node_last: None,
            comp_multi: Vec::new(),
            comp_band: None,
            comp_view: None,
            comp_right: None,
            comp_pan: egui::Vec2::ZERO,
            comp_zoom: 1.0,
            comp_wire: None,
            comp_pull: None,
            node_board: Default::default(),
            node_rename: None,
            overlay_drag: None,
            track_job: None,
            show_keys: false,
            show_spline: false,
            spline_hidden: Default::default(),
            key_sel: Vec::new(),
            key_clip: None,
            key_drag: None,
            handle_drag: None,
            key_box: None,
            key_view: None,
            key_scroll: 0.0,
            spline: Default::default(),
            key_focus: false,
            look_before: None,
            smart_add: true,
            smart_show: true,
            smart_stroke: Vec::new(),
            smart_go: None,
            smart_tex: None,
            desk: grading::Desk::new(),
            grade_bypass: false,
            grade_clipboard: None,
            clip_board: Vec::new(),
            comp_board: None,
            tl_width: 800.0,
            tl_vscroll: [0.0; 2],
            tl_split: None,
            curve_channel: 0,
            curve_kind: std::env::var("RUSTCUT_CURVE").ok().and_then(|n| n.parse().ok()).unwrap_or(0),
            window_go: Vec::new(),
            color_node: 0,
            // RUSTCUT_TAB=3 (Smart Mask) etc. picks the Color page's tab, for screenshots.
            color_tab: std::env::var("RUSTCUT_TAB").ok().and_then(|n| n.parse().ok()).unwrap_or(0),
            color_highlight: false,
            color_pick: None,
            color_pan: egui::Vec2::ZERO,
            scope: color::Scope::Parade,
            scope_tex: None,
            show_pool: true,
            effects: effects::Tab::default(),
            cut_sel: None,
            dest: [Some(0); 2],
            gap_sel: None,
            edit_point: None,
            index_search: String::new(),
            zoom_back: None,
            followed: 0,
            vol_key: None,
            captions: Default::default(),
            renaming: None,
            time_entry: None,
            scenes: None,
            listening: None,
            msgs_held: Vec::new(),
            zoom_edit: false,
            transcript: None,
            update_asked: false,
            tl_glide: None,
            custom_format: [false; 2],
            show_inspector: true,
            panels: Panels::default(),
            window_size: egui::Vec2::ZERO,
            cinema: false,
            cinema_from: None,
            stills: Vec::new(),
            still_tex: HashMap::new(),
            still_sel: None,
            track_levels: Vec::new(),
            histogram: (u64::MAX, [[0.0; 128]; 3]),
            node_mon: Monitor::new(&ctx, "node-viewer"),
            render_name: String::new(),
            render: None,
            jobs: deliver::saved_jobs(&Library::default_root()),
            queue_seen: 0,
            queue_running: false,
            preset_name: String::new(),
            render_range: false,
            marks_seen: Default::default(),
            render_clips: false,
            tx,
            rx,
            prober,
            skim: None,
            skimmer: None,
            probes: HashMap::new(),
            imports: VecDeque::new(),
            relinking: Default::default(),
            file_drag: None,
            file_drop: Vec::new(),
            file_wait: Vec::new(),
            status: String::new(),
            dialog: None,
            leave: false,
        };
        app.restore_panels();
        if let Ok(tab) = std::env::var("RUSTCUT_EFFECTS") {
            app.effects.on = true;
            app.effects.tab = tab.parse::<usize>().unwrap_or(1).saturating_sub(1);
        }
        app.refresh_projects(&ctx);
        // Files given on the command line open in a fresh project, laid on the timeline.
        let args: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
        if !args.is_empty() {
            app.new_project("Untitled Project", &ctx);
            app.import(args, Then::Append);
            app.page = Page::Edit;
        }
        // RUSTCUT_TRANSCRIBE=1 shows the Transcribe window, for screenshots.
        if std::env::var_os("RUSTCUT_TRANSCRIBE").is_some() {
            app.dialog = Some(Dialog::Transcribe(transcribe::Source::Timeline));
        }
        // RUSTCUT_OPEN=<project id> opens that project with the top clip selected and showing.
        if let Ok(id) = std::env::var("RUSTCUT_OPEN") {
            app.open_project(&id, &ctx);
            let top = app.timeline.video.iter().enumerate().rev().find_map(|(track, t)| Some((track, t.clips.first()?)));
            if let (None, Some(c)) = (&top, app.timeline.audio.first().and_then(|t| t.clips.first())) {
                app.selection = vec![ClipRef { kind: Kind::Audio, track: 0, start: c.start }];
            }
            if let Some((r, at)) = top.map(|(track, c)| (ClipRef { kind: Kind::Video, track, start: c.start }, c.start + c.len() / 4)) {
                app.selection = vec![r];
                app.comp_sel = app.comp_of(r).nodes.last().map(|n| n.id);
                app.timeline_mon.playhead = at;
            }
            // RUSTCUT_SHOW=duck, paste, duration, timeline, ramp, zoom or curve (a Time Stretcher's, on the Compose page): that window, or that on the clip.
            let first = app.selection.clone();
            match std::env::var("RUSTCUT_SHOW").as_deref() {
                Ok("duck") => app.dialog = Some(Dialog::Duck(app.heard(), None, None)),
                Ok("paste") => (app.clip_board, app.dialog) = (app.timeline.copy(&first), Some(Dialog::PasteAttributes)),
                Ok("duration") => app.dialog = Some(Dialog::ClipDuration(String::new())),
                Ok("timeline") => app.ask_timeline(app.current_tl, true),
                Ok("curve") => {
                    if let Some(&r) = first.iter().find(|r| r.kind == crate::timeline::Kind::Video) {
                        let mut c = app.comp_of(r);
                        let out = c.output();
                        let id = compose::add_node(&mut c, crate::comp::Op::Stretch { frame: 0.0, fill: crate::flow::Fill::Flow, count: None }, out, [0.0; 2]);
                        app.set_comp(r, c);
                        let mut c = app.comp_of(r);
                        let curve = c.node_mut(id).and_then(|n| n.anim.get_mut(crate::comp::FRAME)).filter(|c| c.keys.len() > 1);
                        if let Some(curve) = curve {
                            let far = (curve.keys[1].t - curve.keys[0].t) as f32;
                            curve.pull(0, 1, [far * 0.5, 0.0], false);
                            app.key_sel = curve.keys.iter().map(|k| (id, vec![crate::comp::FRAME.to_string()], k.t)).collect();
                        }
                        app.set_comp(r, c);
                        (app.comp_sel, app.show_spline, app.key_clip) = (Some(id), true, Some(r));
                    }
                }
                Ok("ramp") => app.speed_ramp(&first, &[2.0, 0.4, 2.0]),
                Ok("zoom") => {
                    if let Some(c) = first.first().and_then(|&r| app.timeline.get_mut(r)) {
                        (c.zoom, app.zoom_edit) = (Some(crate::timeline::Zoom { from: ([0.4, 0.4], 1.3), to: ([0.65, 0.6], 2.2), ease: true }), true);
                    }
                }
                _ => {}
            }
        }
        // Open straight on a page (e.g. RUSTCUT_PAGE=color) for screenshots and demos without any input.
        if let Some(p) = std::env::var("RUSTCUT_PAGE").ok().and_then(|n| PAGES.iter().find(|p| p.1.eq_ignore_ascii_case(&n))) {
            app.page = p.0;
        }
        // ...and RUSTCUT_SETTINGS=keyboard (etc.) opens the Settings window on that page.
        if let Some(p) = std::env::var("RUSTCUT_SETTINGS").ok().and_then(|n| settings::Page::ALL.into_iter().find(|p| p.1.eq_ignore_ascii_case(&n))) {
            app.settings_page = Some(p.0);
        }
        app
    }

    /// The panels that aren't in `Panels`, by the name they're kept under.
    fn open_panels(&mut self) -> [(&'static str, &mut bool); 10] {
        [
            ("storage", &mut self.show_storage),
            ("meters", &mut self.show_meters),
            ("metadata", &mut self.show_metadata),
            ("pool", &mut self.show_pool),
            ("inspector", &mut self.show_inspector),
            ("effects", &mut self.effects.on),
            ("keyframes", &mut self.show_keys),
            ("spline", &mut self.show_spline),
            ("pool_list", &mut self.pool_list_view),
            ("browser_list", &mut self.browser.list_view),
        ]
    }

    fn restore_panels(&mut self) {
        self.panels = self.prefs.panels.clone();
        let open = self.prefs.open.clone();
        for (name, on) in self.open_panels() {
            *on = open.get(name).copied().unwrap_or(*on);
        }
    }

    // ---- project ------------------------------------------------------------------------------

    /// The first picture on the timeline, else the first pool item: sets the timeline's rate and thumbnail.
    fn first_media(&self) -> Option<usize> {
        self.first_media_of(&self.timeline)
    }

    fn first_media_of(&self, t: &Timeline) -> Option<usize> {
        // Titles and generators have no size or rate of their own: they take the timeline's.
        // Nor has a compound clip without a picture.
        let real = |m: usize| !is_generator(&self.media[m].path) && (crate::nest::id(&self.media[m].path).is_none() || self.media[m].info.has_video());
        let firsts = t.video.iter().filter_map(|t| t.clips.iter().find(|c| real(c.media)));
        firsts.min_by_key(|c| c.start).map(|c| c.media).or_else(|| (0..self.media.len()).find(|&m| real(m)))
    }

    /// What timeline `t` takes its size and rate from while it has no format of its own.
    fn first_picture(&self, t: &Timeline) -> Option<Info> {
        self.first_media_of(t).map(|m| self.media[m].info.clone()).filter(|i| i.has_video())
    }

    /// The timeline's picture size: its set format, else the first picture's.
    pub fn canvas(&self) -> Option<[u32; 2]> {
        match self.timeline.format {
            Some(f) => Some([f.width, f.height]),
            None => self.first_media().map(|m| &self.media[m].info).filter(|i| i.has_video()).map(|i| [i.width, i.height]),
        }
    }

    /// Use the vertical layout: the timeline's picture is taller than wide, unless the user picked one.
    pub fn vertical(&self) -> bool {
        self.prefs.layout.unwrap_or_else(|| self.canvas().is_some_and(|[w, h]| h > w))
    }

    /// A viewer column that fits the timeline's tall picture at this page's height.
    pub fn vertical_viewer_width(&self, ui: &egui::Ui) -> f32 {
        let aspect = self.canvas().filter(|[w, h]| h > w).map_or(9.0 / 16.0, |[w, h]| w as f32 / h as f32);
        ((ui.available_height() - 120.0) * aspect).clamp(240.0, ui.available_width() * 0.215)
    }

    pub fn fps(&self) -> Fps {
        match self.timeline.format {
            Some(f) => Fps(f.fps.0 as i64, f.fps.1 as i64),
            None => self.first_media().map_or(Fps(30, 1), |m| Fps::of(&self.media[m].info)),
        }
    }

    pub fn source_fps(&self) -> Fps {
        self.source_info().map_or(Fps(30, 1), |i| Fps::of(&i))
    }

    fn to_project(&self) -> Project {
        Project {
            name: self.project_name.clone(),
            created: self.created,
            modified: self.saved.as_ref().map_or(0, |s| s.modified),
            bins: self.bins.clone(),
            bin_parent: self.bin_parent.clone(),
            media: (self.media.iter())
                .map(|m| MediaRef { path: crate::nest::saved(&m.path), name: m.name.clone(), bin: m.bin, info: m.info.clone(), meta: m.meta.clone() })
                .collect(),
            timeline: self.timeline.clone(),
            timelines: {
                let mut all = self.timelines.clone();
                all[self.current_tl].view = self.view();
                all
            },
            current: self.current_tl,
            stills: self.stills.clone(),
            smart_bins: self.smart_bins.clone(),
        }
    }

    pub fn edited(&self) -> bool {
        self.saved.as_ref().is_some_and(|s| *s != self.to_project())
    }

    /// Save the open project. False if it couldn't be written.
    pub fn save_project(&mut self) -> bool {
        let Some(id) = self.open.clone() else { return true };
        self.end_live_save(true); // or an older state could land on top of this one
        let mut p = self.to_project();
        if self.prefs.backups {
            let _ = self.library.backup(&id); // a failed copy mustn't stop the save
        }
        let thumb = self.first_media().and_then(|m| self.media[m].thumb_px.as_ref());
        match self.library.save(&id, &mut p, thumb) {
            Ok(()) => {
                self.status = format!("Saved {}", p.name);
                self.saved = Some(p);
                true
            }
            Err(e) => {
                self.status = format!("Couldn't save the project: {e}");
                false
            }
        }
    }

    /// Write a changed project on a thread of its own (Settings ▸ General ▸ Live save), at most every two seconds.
    fn live_save(&mut self, ctx: &egui::Context) {
        self.end_live_save(false);
        // Not `drag`: one let go on a page without a timeline stays until that page is left.
        let busy = self.saving.is_some() || ctx.input(|i| i.pointer.any_down());
        let Some(id) = self.open.clone().filter(|_| !busy) else { return };
        if !self.edited() {
            return;
        }
        let wait = std::time::Duration::from_secs(2).saturating_sub(self.autosaved.elapsed());
        if !wait.is_zero() {
            return ctx.request_repaint_after(wait);
        }
        self.autosaved = std::time::Instant::now();
        let (library, mut p, backups, ctx) = (self.library.clone(), self.to_project(), self.prefs.backups, ctx.clone());
        let thumb = self.first_media().and_then(|m| self.media[m].thumb_px.clone());
        self.saving = Some(std::thread::spawn(move || {
            if backups {
                let _ = library.backup(&id);
            }
            let done = library.save(&id, &mut p, thumb.as_ref()).map(|_| p);
            ctx.request_repaint();
            done
        }));
    }

    /// Take in a live save that's done, or with `wait` see it through.
    fn end_live_save(&mut self, wait: bool) {
        let Some(job) = self.saving.take_if(|j| wait || j.is_finished()) else { return };
        match job.join() {
            Ok(Ok(p)) => {
                if self.status.starts_with("Couldn't save the project") {
                    self.status = format!("Saved {}", p.name);
                }
                self.saved = Some(p);
            }
            Ok(Err(e)) => self.status = format!("Couldn't save the project: {e}"),
            Err(_) => self.status = "Couldn't save the project".into(),
        }
    }

    pub fn refresh_projects(&mut self, ctx: &egui::Context) {
        self.manager.entries = self.library.list();
        self.manager.thumbs.clear();
        for e in &self.manager.entries {
            if let Some(t) = &e.thumb {
                let img = egui::ColorImage::from_rgba_premultiplied([t.width, t.height], &t.rgba);
                self.manager.thumbs.insert(e.id.clone(), ctx.load_texture(format!("project-{}", e.id), img, TextureOptions::LINEAR));
            }
        }
    }

    pub fn new_project(&mut self, name: &str, ctx: &egui::Context) {
        match self.library.create(name) {
            Ok((id, _)) => self.open_project(&id, ctx),
            Err(e) => self.status = format!("Couldn't create the project: {e}"),
        }
    }

    pub fn open_project(&mut self, id: &str, ctx: &egui::Context) {
        let again = self.open.as_deref() == Some(id);
        if again && !self.save_project() {
            return;
        }
        // Two windows would save over each other.
        let lock = if again { Ok(None) } else { self.library.lock(id) };
        let (p, lock) = match lock.and_then(|l| Ok((self.library.load(id)?, l))) {
            Ok(p) => p,
            Err(e) => return self.status = format!("Couldn't open the project: {e}"),
        };
        if !self.close_project(ctx) {
            return;
        }
        self.lock = if again { self.library.lock(id).unwrap_or(None) } else { lock };
        self.bins = p.bins.clone();
        self.bin_parent = p.bin_parent.clone();
        self.smart_bins = p.smart_bins.clone();
        self.timelines = p.timelines.clone();
        self.current_tl = p.current;
        self.stills = p.stills.clone();
        self.still_tex.clear();
        self.still_sel = None;
        self.desk.wipe = Default::default();
        self.tl_undo = vec![Default::default(); self.timelines.len()];
        self.media = (p.media.iter())
            .map(|m| Media {
                path: m.path.clone(),
                name: m.name.clone(),
                bin: if m.bin < self.bins.len() { m.bin } else { 0 },
                info: m.info.clone(),
                meta: m.meta.clone(),
                thumb: None,
                thumb_px: None,
                offline: !is_made(&m.path) && !m.path.exists(),
            })
            .collect();
        let count = self.media.len();
        self.timeline = p.timeline.clone();
        // Clips of missing pool items are dropped; every timeline gets at least one track of each kind.
        let current = self.current_tl;
        for t in std::iter::once(&mut self.timeline).chain(self.timelines.iter_mut().enumerate().filter(|(i, _)| *i != current).map(|(_, n)| &mut n.timeline)) {
            for tr in t.all_tracks_mut() {
                tr.clips.retain(|c| c.media < count);
            }
            for kind in [Kind::Video, Kind::Audio] {
                if t.tracks(kind).is_empty() {
                    t.tracks_mut(kind).push(Track::default());
                }
            }
        }
        self.restore_view();
        for path in self.media.iter().map(|m| m.path.clone()).filter(|p| !is_made(p)).collect::<Vec<_>>() {
            self.probes.remove(&path); // refresh thumbnails from disk
            self.waves.remove(&path);
            self.request_probe(&path);
        }
        self.project_name = p.name.clone();
        self.dest = [Some(0); 2];
        self.created = p.created;
        self.open = Some(id.to_owned());
        self.page = if self.media.is_empty() { Page::Media } else { Page::Edit };
        self.refresh_nests();
        // Baseline for "Edited": what's loaded now (minus anything dropped as invalid above).
        self.saved = Some(Project { modified: p.modified, ..self.to_project() });
        ctx.send_viewport_cmd(egui::ViewportCommand::Title(format!("{} - RustCut", self.project_name)));
        self.status = format!("Opened {}", self.project_name);
    }

    /// Save and go back to the project manager. If saving fails the project stays open (false), so
    /// nothing is lost.
    pub fn close_project(&mut self, ctx: &egui::Context) -> bool {
        self.end_track();
        if !self.save_project() {
            return false;
        }
        self.look_before = None;
        self.stop_listening();
        self.desk.forget();
        self.clip_board.clear(); // its clips point into this project's pool
        self.comp_board = None;
        (self.comp_sel, self.comp_view, self.comp_right, self.cut_sel) = (None, None, None, None);
        self.timeline_mon.reset(&self.audio);
        self.source_mon.reset(&self.audio);
        self.open = None;
        self.saved = None;
        self.lock = None;
        self.media.clear();
        self.timeline = Timeline::default();
        self.undo.clear();
        self.redo.clear();
        self.drag = None;
        self.source_marks = (None, None);
        self.bins = vec!["Master".into()];
        self.bin_parent = vec![0];
        (self.smart_bins, self.smart_bin) = Default::default();
        self.index_search.clear();
        self.timelines = vec![project::NamedTimeline::new("Timeline 1", 0)];
        self.current_tl = 0;
        self.tl_undo = vec![Default::default()];
        self.bin = 0;
        self.source = None;
        self.selected_media = None;
        self.pool_sel.clear();
        self.selection.clear();
        self.imports.clear();
        self.relinking.clear();
        ctx.send_viewport_cmd(egui::ViewportCommand::Title("RustCut".into()));
        self.refresh_projects(ctx);
        true
    }

    // ---- media --------------------------------------------------------------------------------

    pub fn request_probe(&mut self, path: &Path) {
        // One that failed gets another chance: it may have been in use, or FFmpeg wasn't here yet.
        if !matches!(self.probes.get(path), Some(Probe::Pending | Probe::Ok { .. })) {
            self.probes.insert(path.to_path_buf(), Probe::Pending);
            let poster = self.media.iter().find(|m| m.path == path).and_then(|m| m.meta.poster);
            let _ = self.prober.send((path.to_path_buf(), poster));
        }
    }

    /// Files that were missing may be back (a drive connected again): look on a thread, every few seconds.
    fn look_for_missing(&mut self, ctx: &egui::Context) {
        let coming = matches!(*crate::ff::STEP.lock().unwrap(), crate::ff::Step::Loading(_) | crate::ff::Step::Unpacking);
        if std::mem::replace(&mut self.ffmpeg_coming, coming) && !coming {
            // What nothing could read before gets another try.
            self.back.clear();
            (self.looked, self.browser.listed) = (None, None);
        }
        let gone: Vec<PathBuf> = self.media.iter().filter(|m| m.offline && !is_made(&m.path)).map(|m| m.path.clone()).collect();
        let every = std::time::Duration::from_secs(3);
        if gone.is_empty() {
            return;
        }
        if self.looked.is_some_and(|l| l.elapsed() < every) {
            return ctx.request_repaint_after(every);
        }
        // The answer moves this on; a drive that doesn't answer isn't asked twice.
        self.looked = Some(std::time::Instant::now() + std::time::Duration::from_secs(3600));
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            // With size and time: one that's still being copied is read again when it has changed.
            let there = |p: PathBuf| std::fs::metadata(&p).ok().map(|m| (p, m.len(), m.modified().ok()));
            let _ = tx.send(Msg::Back(gone.into_iter().filter_map(there).collect()));
            ctx.request_repaint();
        });
    }

    fn files_back(&mut self, found: HashSet<(PathBuf, u64, Option<std::time::SystemTime>)>) {
        self.looked = Some(std::time::Instant::now());
        let new: Vec<_> = found.difference(&self.back).cloned().collect();
        self.back = found;
        for new in new {
            let p = new.0.clone();
            if matches!(self.probes.get(&p), Some(Probe::Pending)) {
                self.back.remove(&new); // it's being read: see what comes of it first
                continue;
            }
            self.waves.remove(&p);
            self.probes.remove(&p);
            self.request_probe(&p);
        }
    }

    /// Queue files for the pool (current bin); they join in order once probed.
    pub fn import(&mut self, paths: Vec<PathBuf>, then: Then) {
        self.import_into(paths, self.bin, then);
    }

    fn import_into(&mut self, paths: Vec<PathBuf>, bin: usize, then: Then) {
        for p in paths {
            if p.is_dir() {
                self.import_folder(&p, bin, then, 0);
                continue;
            }
            if p.extension().is_some_and(|e| e.eq_ignore_ascii_case("srt")) {
                self.import_subtitles(&p);
                continue;
            }
            if p.to_str().is_none() {
                self.status = format!("Can't import {}: rename it first, its name has a character that isn't valid", p.display());
                continue;
            }
            self.request_probe(&p);
            self.imports.push_back((p, bin, then));
        }
    }

    /// A folder's files join `bin`; the folders in it become bins inside `bin`, holding theirs. Only the pool
    /// gets those: a folder dropped on the timeline lays down just its own files.
    /// shortcut: read on the interface thread, at most 12 folders deep and 5000 files at a time; use a thread if someone needs more.
    fn import_folder(&mut self, dir: &Path, bin: usize, then: Then, depth: usize) {
        let (mut files, mut dirs) = (Vec::new(), Vec::new());
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            match e.metadata() {
                Ok(m) if m.is_dir() && !media::hidden(&m) => dirs.push(e.path()),
                Ok(m) if !m.is_dir() && is_media(&e.path()) => files.push(e.path()),
                _ => {}
            }
        }
        files.sort();
        dirs.sort();
        self.import_into(files, bin, then);
        for d in dirs {
            if depth >= 12 || self.imports.len() > 5000 {
                return self.status = format!("{} holds too much to import at once: add its folders one by one", dir.display());
            }
            let name = d.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
            let same = |i: &usize| self.bin_parent[*i] == bin && self.bins[*i].eq_ignore_ascii_case(&name);
            let (old, waiting) = ((1..self.bins.len()).find(same), self.imports.len());
            let b = old.unwrap_or_else(|| {
                self.bins.push(name);
                self.bin_parent.push(bin);
                self.bins.len() - 1
            });
            self.import_folder(&d, b, Then::Pool, depth + 1);
            // A folder without any media makes no bin. What was added after it is empty too, and gone already.
            if old.is_none() && self.imports.len() == waiting {
                self.bins.truncate(b);
                self.bin_parent.truncate(b);
            }
        }
    }

    pub fn pick_import(&mut self) {
        if let Some(paths) = rfd::FileDialog::new()
            .add_filter("All media", &all_exts())
            .add_filter("Video", VIDEO_EXTS)
            .add_filter("Audio", AUDIO_EXTS)
            .add_filter("Images", IMAGE_EXTS)
            .pick_files() {
            self.import(paths, Then::Pool);
        }
    }

    fn drain_imports(&mut self) {
        // A drag puts the timeline back to how it was when it began, and would take placed clips away again.
        let held = self.drag.is_some() || self.look_before.is_some();
        while let Some((path, bin, then)) = self.imports.front().cloned().filter(|i| !held || matches!(i.2, Then::Pool)) {
            match self.probes.get(&path) {
                Some(Probe::Pending) | None => break,
                Some(Probe::Failed(e)) => self.status = format!("Can't import {}: {e}", path.display()),
                Some(Probe::Ok { info, thumb, px }) => {
                    // Importing a file twice reuses its pool entry.
                    let index = self.media.iter().position(|m| m.path == path).unwrap_or_else(|| {
                        let name = path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
                        let px = px.as_ref().map(|t| Thumb { width: t.width, height: t.height, rgba: t.rgba.clone() });
                        self.media.push(Media { path: path.clone(), name, bin, info: info.clone(), meta: Meta::default(), thumb: thumb.clone(), thumb_px: px, offline: false });
                        self.media.len() - 1
                    });
                    self.status = format!("Imported {}", self.media[index].name);
                    match then {
                        Then::Pool => {}
                        Then::Append => self.append_clip(index),
                        Then::Place { at, v, a, first } => {
                            let len = self.media[index].info.clip_len();
                            if self.place_media(index, 0, len, at, false, Some(v), Some(a)) {
                                let on = self.selection.first().filter(|r| r.kind == Kind::Video).map_or(v, |r| r.track);
                                // The files dropped with it follow one after the other.
                                for (.., t) in self.imports.iter_mut() {
                                    if let Then::Place { at, v, first: f, .. } = t
                                        && *f == first
                                    {
                                        *at += len;
                                        *v = on; // it may have been a new track under the subtitles
                                    }
                                }
                            }
                        }
                    }
                }
            }
            self.imports.pop_front();
        }
    }

    /// The clips picked in the media pool, as far as it shows them.
    fn pool_selected(&self) -> Vec<usize> {
        let shown = self.pool_test();
        match self.selected_media.filter(|&i| i < self.media.len()) {
            Some(i) if self.pool_sel.contains(&i) => self.pool_sel.clone(),
            i => i.into_iter().collect(),
        }
        .into_iter()
        .filter(|&i| shown(i))
        .collect()
    }

    /// Remove a pool item, the timeline clips that use it, and shift later indices down.
    pub fn remove_media(&mut self, index: usize) {
        self.end_track(); // it holds a snapshot with the old indices
        crate::timeline::forget_media(&mut self.clip_board, index);
        // Every timeline, open or not, loses the clips and renumbers the rest.
        for t in std::iter::once(&mut self.timeline).chain(self.timelines.iter_mut().map(|n| &mut n.timeline)) {
            for tr in t.all_tracks_mut() {
                tr.clips.retain(|c| c.media != index);
                for c in &mut tr.clips {
                    if c.media > index {
                        c.media -= 1;
                    }
                }
            }
        }
        // Undo snapshots hold pool indices, so they can't outlive a removal.
        self.undo.clear();
        self.redo.clear();
        for u in &mut self.tl_undo {
            *u = Default::default();
        }
        self.desk.forget();
        let removed = self.media.remove(index);
        if self.source.as_ref() == Some(&removed.path) {
            self.source = None;
        }
        self.selected_media = None;
        self.pool_sel.clear();
        self.selection.clear();
        self.refresh_nests();
    }

    /// What the timeline viewer of this page shows.
    pub fn timeline_program(&self) -> Program {
        self.program_showing(self.right_node(), self.page == Page::Color, false, self.zoom_clip())
    }

    /// The node in the Compose page's right viewer; None: the output.
    fn right_node(&self) -> Option<u32> {
        let (id, r) = self.comp_right.filter(|_| self.page == Page::Compose)?;
        (self.look_clip() == Some(r) && self.comp_of(r).node(id).is_some()).then_some(id)
    }

    /// The timeline as it renders: without the Color page's highlight, colour picking and bypass.
    pub fn output_program(&self) -> Program {
        self.program_showing(None, false, false, None)
    }

    /// The timeline with the current clip as the selected colour node receives it.
    fn input_program(&self) -> Program {
        self.program_showing(None, false, true, None)
    }

    /// What the Compose page's left viewer shows: the node being looked at.
    fn node_program(&self) -> Program {
        if self.comp_view.is_some() { self.program_showing(self.comp_view, false, false, None) } else { Program::default() }
    }

    /// The timeline, with one node of the current clip's composition in place of its output, or with the Color page's
    /// viewing aids (`color`), or with just the colour nodes before the selected one (`input`), or with clip `flat` standing still instead of
    /// moving by its Dynamic Zoom.
    fn program_showing(&self, node: Option<u32>, color: bool, input: bool, flat: Option<ClipRef>) -> Program {
        let flat = flat.and_then(|r| self.timeline.get(r));
        let current = self.look_clip().and_then(|r| self.timeline.get(r)).and_then(|c| c.comp.clone());
        let viewing = |c: &Option<Arc<Comp>>| match (c, &current) {
            (Some(a), Some(b)) if Arc::ptr_eq(a, b) => node,
            _ => None,
        };
        // Color page: highlighting shows what the selected node is limited to. Neither that nor its input is cached.
        let picked = (input || color && self.color_highlight).then(|| self.look_clip()).flatten().and_then(|r| self.timeline.get(r)).and_then(|c| c.grade.clone());
        let special = |g: &Arc<Grade>| -> Option<Arc<Grade>> {
            let (mut g, node) = ((**g).clone(), self.color_node.min(g.more.len()));
            if !input {
                g.node_mut(node).highlight = true;
                g.node_mut(node).highlight_matte = self.desk.matte;
            } else {
                return g.before(node).map(Arc::new);
            }
            Some(Arc::new(g))
        };
        let bypass = self.grade_bypass && color;
        let canvas = self.canvas().unwrap_or([1920, 1080]);
        let fps = self.fps();
        // `at`: the timeline time the segment starts at.
        let seg = |c: &Clip, at: i64, len: i64| {
            let temporary = !bypass && matches!((&c.grade, &picked), (Some(a), Some(b)) if Arc::ptr_eq(a, b));
            let grade = if bypass { None } else if temporary { c.grade.as_ref().and_then(&special) } else { c.grade.clone() };
            let look = if c.caption { Some(self.caption_comp(c)) } else { c.comp.clone() };
            let view = viewing(&look);
            // shortcut: a fresh Arc per call makes cache::key re-hash the comp; memo by content if it shows in profiles.
            // A held frame stays the one it is.
            let look = look.map(|l| if c.rate.speed == 0.0 && l.stretches(view) { Arc::new(l.unstretched()) } else { l });
            let look = look.map(|l| if l.has_trails() {
                let m = &self.media[c.media];
                let f = if is_generator(&m.path) { fps } else { Fps::of(&m.info) };
                Arc::new(l.paced((if c.rate.speed < 0.0 { -f.0 } else { f.0 }, f.1)))
            } else { l });
            let comp = match c.look_fade() {
                [0, 0, 0, 0] => look.clone(),
                f => Some(Arc::new(look.as_deref().cloned().unwrap_or_default().with_fade(f))),
            };
            // One node on its own is shown as it is.
            let comp = match c.look_zoom().filter(|_| view.is_none() && !flat.is_some_and(|f| std::ptr::eq(f, c))) {
                Some((z, a, b)) if a != b => Some(Arc::new(comp.as_deref().cloned().unwrap_or_default().with_zoom(&z, a, b))),
                _ => comp,
            };
            let heavy = c.zoom.is_some() || look.as_ref().is_some_and(|c| !c.is_passthrough(view)) || grade.as_ref().is_some_and(|g| !g.is_identity());
            let cache = !temporary && self.caches(heavy || c.cache, c.cache);
            let src_in = c.src_in + at - c.start;
            Seg { path: Some(self.media[c.media].path.clone()), src_in, src_out: src_in + len, comp, view, grade, cache, rate: c.rate.clone(), upscale: c.upscale, ..Seg::default() }
        };
        let fills = |c: &Clip| {
            let i = &self.media[c.media].info;
            crate::comp::same_shape((i.width as usize, i.height as usize), (canvas[0] as usize, canvas[1] as usize))
        };
        // Moved, scaled or filling the frame on a timeline of another shape: it's put together in the timeline's frame.
        let fill = self.timeline.fill;
        let wide = |c: &Clip| !fills(c) && (fill || c.comp.as_ref().is_some_and(|c| c.is_placed()));
        let opaque = |c: &Clip| {
            let m = &self.media[c.media];
            // One node on its own (Compose page) hides the tracks below, so it can be judged by itself.
            viewing(&c.comp).is_some() || c.blend == crate::comp::Blend::Normal && !c.adjust && !is_made(&m.path) && (fill || fills(c)) && c.comp.as_ref().is_none_or(|c| c.is_opaque()) && c.grade.as_ref().is_none_or(|g| !g.cuts())
        };
        // Not over one node on its own, nor in what colours are picked from.
        let burns = !self.timeline.burn.is_off() && node.is_none() && !input && self.canvas().is_some();
        let burnt = |s: &Span| {
            let filmed = s.layers.iter().flat_map(|l| [l.clip, l.cut.and_then(|c| c.from)]).flatten().find(|c| !is_generator(&self.media[c.media].path));
            let name = filmed.map(|c| if c.name.is_empty() { &self.media[c.media].name } else { &c.name });
            Layer { seg: Seg { path: Some(crate::decode::GENERATOR.into()), src_in: s.start, src_out: s.start + s.len, comp: Some(self.burn_comp(name.map(String::as_str))), ..Seg::default() }, ..Layer::default() }
        };
        let picture = |s: &Span| {
            let nothing = Layer::default;
            match &s.layers[..] {
                _ if burns => {}
                [] => return Seg { src_out: s.len, ..Seg::default() },
                // One clip with nothing under it plays straight from its file.
                [Shown { clip: Some(c), cut: None }] if !c.adjust && !wide(c) && c.comp.as_ref().is_none_or(|c| c.clips().next().is_none() && !c.stretches(None) && !c.stretches(node)) && c.rate.is_normal() && !c.upscale && !is_made(&self.media[c.media].path) => return seg(c, s.start, s.len),
                _ => {}
            }
            let layer = |c: &Clip| Layer { seg: seg(c, s.start, s.len), adjust: c.adjust, fill, blend: c.blend, from: None };
            let layers: Vec<Layer> = (s.layers.iter().rev())
                .map(|l| Layer {
                    from: l.cut.map(|c| Box::new((c.from.map_or_else(nothing, layer), c.trans.fx.clone(), c.start - s.start, c.end - s.start))),
                    ..l.clip.map_or_else(nothing, layer)
                })
                .chain(burns.then(|| burnt(s)))
                .collect();
            let clips = || s.layers.iter().flat_map(|l| [l.clip, l.cut.and_then(|c| c.from)]).flatten();
            let temporary = picked.is_some() && clips().any(|c| matches!((&c.grade, &picked), (Some(a), Some(b)) if Arc::ptr_eq(a, b)));
            let cache = !temporary && self.caches(true, clips().any(|c| c.cache));
            Seg { src_out: s.len, cache, stack: Some(Arc::new(Stack { size: (canvas[0], canvas[1]), fps, phase: s.start - fps.snap(s.start), layers })), ..Seg::default() }
        };
        let audio_seg = |p: &Piece| Seg {
            path: p.media.map(|m| self.media[m].path.clone()),
            src_in: p.src_in,
            src_out: p.src_in + p.len,
            volume: p.volume,
            volume_keys: p.volume_keys.clone(),
            pan: p.pan,
            fade: p.fade,
            sound_fx: p.sound_fx.clone(),
            clean: p.clean,
            eq: p.eq,
            rate: p.rate.clone(),
            track: p.track.clone(),
            cross: p.cross.clone(),
            ..Seg::default()
        };
        Program {
            video: self.timeline.spans(opaque, |t| fps.snap(t)).iter().map(picture).collect(),
            audio: self.timeline.audio_pieces().iter().map(|t| t.iter().map(audio_seg).collect()).collect(),
        }
    }

    /// Whether the render cache keeps something: `heavy` to play, or flagged by hand.
    fn caches(&self, heavy: bool, flagged: bool) -> bool {
        match self.prefs.cache.mode {
            cache::Mode::Off => false,
            cache::Mode::Smart => heavy,
            cache::Mode::User => flagged,
        }
    }

    /// The clip the Compose and Color pages work on: the one you see at the playhead (top visible video track).
    pub fn look_clip(&self) -> Option<ClipRef> {
        let t = self.timeline_mon.playhead.min(self.timeline.duration() - 1);
        // Subtitles sit over everything and have no look to work on.
        let shows = |r: &ClipRef| self.timeline.get(*r).is_some_and(|c| !c.disabled && !c.caption);
        (0..self.timeline.video.len()).rev().filter(|&i| !self.timeline.video[i].off).find_map(|i| self.timeline.at(Kind::Video, i, t).filter(shows))
    }

    /// The clip's own source time under the playhead (what its compositions and tracks are keyed by).
    pub fn clip_time(&self, r: ClipRef) -> i64 {
        self.timeline.get(r).map_or(0, |c| {
            let (a, b) = c.file_range();
            c.look_at(self.timeline_mon.playhead).clamp(a, (b - 1).max(a))
        })
    }

    /// Where a key of a node with this `op` goes in clip `r`'s composition for timeline time `t`: on the file's frame that shows. A
    /// Time Stretcher goes by every frame of the timeline: in slow motion several of those share one of the file's.
    pub fn key_time(&self, r: ClipRef, op: &crate::comp::Op, t: i64) -> i64 {
        let (Some(c), fps) = (self.timeline.get(r), self.clip_fps(r)) else { return 0 };
        let (a, b) = c.file_range();
        let within = |t: i64| t.clamp(a, (b - 1).max(a));
        if !matches!(op, crate::comp::Op::Stretch { .. }) {
            return fps.snap(within(c.look_at(t)));
        }
        let at = within(c.look_at(self.fps().snap(t).max(c.start)));
        let at = if c.rate.speed < 0.0 { at + SEC / 1000 - fps.time_of(1) } else { at }; // see `Comp::moment`
        let near = fps.snap(at + SEC / 2000);
        if (near - at).abs() < SEC / 2000 { near } else { at }
    }

    /// The frame rate a clip's keyframes sit on: its source's, or the timeline's for a title or generator.
    pub fn clip_fps(&self, r: ClipRef) -> Fps {
        match self.timeline.get(r).map(|c| &self.media[c.media]) {
            Some(m) if !is_generator(&m.path) => Fps::of(&m.info),
            _ => self.fps(),
        }
    }

    /// Where a clip's own picture (before its look) sits in the timeline viewer drawn in `rect`.
    pub fn clip_rect(&self, r: ClipRef, rect: egui::Rect) -> Option<egui::Rect> {
        let img = self.timeline_mon.image_rect(rect)?;
        let m = &self.media[self.timeline.get(r)?.media];
        let own = !is_generator(&m.path) && m.info.has_video();
        let place = if self.timeline.fill { crate::monitor::fill } else { crate::monitor::fit };
        Some(if own { place(vec2(m.info.width as f32, m.info.height as f32), img) } else { img })
    }

    /// How big a clip's picture is on the timeline before it's moved or scaled, in the timeline's pixels.
    pub fn clip_size(&self, r: ClipRef) -> [f32; 2] {
        let [w, h] = self.canvas().unwrap_or([1920, 1080]).map(|v| v as f32);
        let all = egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(w, h));
        let Some(m) = self.timeline.get(r).map(|c| &self.media[c.media]).filter(|m| !is_generator(&m.path) && m.info.has_video()) else { return [w, h] };
        let place = if self.timeline.fill { crate::monitor::fill } else { crate::monitor::fit };
        place(vec2(m.info.width as f32, m.info.height as f32), all).size().into()
    }

    pub fn comp_of(&self, r: ClipRef) -> Comp {
        self.timeline.get(r).and_then(|c| c.comp.as_deref().cloned()).unwrap_or_default()
    }

    pub fn grade_of(&self, r: ClipRef) -> Grade {
        self.timeline.get(r).and_then(|c| c.grade.as_deref().cloned()).unwrap_or_default()
    }

    /// Store an edited composition. Edits until the pointer is released make one undo step.
    pub fn set_comp(&mut self, r: ClipRef, mut comp: Comp) {
        if self.is_locked(r) {
            return;
        }
        self.look_before.get_or_insert_with(|| self.timeline.clone());
        let fps = self.clip_fps(r);
        if let Some(c) = self.timeline.get_mut(r) {
            comp.settle(c.file_range(), c.rate.speed < 0.0, fps);
            c.comp = Some(Arc::new(comp));
        }
    }

    /// The clip's track is locked: says so, and nothing about the clip may change.
    fn is_locked(&mut self, r: ClipRef) -> bool {
        let locked = self.timeline.tracks(r.kind).get(r.track).is_none_or(|t| t.locked);
        if locked {
            self.status = "This clip's track is locked".into();
        }
        locked
    }

    pub fn set_grade(&mut self, r: ClipRef, grade: Grade) {
        if self.is_locked(r) {
            return;
        }
        self.look_before.get_or_insert_with(|| self.timeline.clone());
        if let Some(c) = self.timeline.get_mut(r) {
            c.grade = (grade != Grade::default()).then(|| Arc::new(grade)); // empty extra nodes are kept
        }
    }

    pub fn source_info(&self) -> Option<Info> {
        let p = self.source.as_ref()?;
        match self.probes.get(p) {
            Some(Probe::Ok { info, .. }) => Some(info.clone()),
            _ => self.media.iter().find(|m| &m.path == p).map(|m| m.info.clone()),
        }
    }

    pub fn source_program(&self) -> Program {
        match (&self.source, self.source_info()) {
            (Some(path), Some(info)) if info.duration > 0 => {
                let seg = Seg { path: Some(path.clone()), src_in: 0, src_out: info.clip_len(), ..Seg::default() };
                Program { video: vec![seg.clone()], audio: vec![vec![seg]] }
            }
            _ => Program::default(),
        }
    }

    pub fn load_source(&mut self, path: PathBuf) {
        if is_generator(&path) {
            return self.status = "A title or generator has no source to open".into();
        }
        if is_made(&path) {
            return self.status = "Open the compound clip (double-click it) to see what's in it".into();
        }
        if self.source.as_ref() != Some(&path) {
            self.request_probe(&path);
            self.source = Some(path);
            self.source_marks = (None, None);
            self.source_mon.reset(&self.audio);
        }
    }

    pub fn reveal(path: &Path) {
        let _ = std::process::Command::new("explorer").arg(format!("/select,{}", path.display())).spawn();
    }

    // ---- editing ------------------------------------------------------------------------------

    /// Keep `before` for undo if the timeline has changed since.
    pub fn commit(&mut self, before: Timeline) {
        if before != self.timeline {
            self.undo.push(before);
            if self.undo.len() > 200 {
                self.undo.remove(0);
            }
            self.redo.clear();
        }
    }

    /// Everything `f` changes is one undo step, however often it commits.
    pub fn one_step(&mut self, f: impl FnOnce(&mut Self)) {
        let (undo, before) = (std::mem::take(&mut self.undo), self.timeline.clone());
        f(self);
        self.undo = undo;
        self.commit(before);
    }

    pub fn undo(&mut self) {
        self.end_track(); // what it has so far is the step this takes back
        if let Some(t) = self.undo.pop() {
            let now = std::mem::replace(&mut self.timeline, t);
            if self.loops() {
                self.undo.push(std::mem::replace(&mut self.timeline, now));
                return self.status = "Undo would put this timeline inside itself; take it out of the compound clip first".into();
            }
            self.redo.push(now);
            self.timeline.solo.0 = false;
            self.status = "Undo".into();
        }
    }

    pub fn redo(&mut self) {
        if !self.redo.is_empty() {
            self.end_track();
        }
        if let Some(t) = self.redo.pop() {
            let now = std::mem::replace(&mut self.timeline, t);
            if self.loops() {
                self.redo.push(std::mem::replace(&mut self.timeline, now));
                return self.status = "Redo would put this timeline inside itself; take it out of the compound clip first".into();
            }
            self.undo.push(now);
            self.timeline.solo.0 = false;
            self.status = "Redo".into();
        }
    }

    pub fn copy_clips(&mut self, ctx: &egui::Context) {
        let range = self.marked_range();
        if !self.selection.is_empty() || range.is_some() {
            self.clip_board = range.map_or_else(|| self.timeline.copy(&self.selection), |(a, b)| self.timeline.copy_range(a, b));
            self.status = format!("Copied {} clip(s)", self.clip_board.len());
            // Ctrl+V only arrives while the Windows clipboard holds something, so put a note there.
            ctx.copy_text(self.status.clone());
        }
    }

    /// Ask which of the first copied clip's settings the selected clips should get.
    fn ask_attributes(&mut self) {
        if self.clip_board.is_empty() || self.selection.is_empty() {
            self.status = "Copy a clip, select others, then paste its attributes".into();
        } else {
            self.dialog = Some(Dialog::PasteAttributes);
        }
    }

    /// Give the selected clips the first copied clip's look and sound settings.
    pub fn paste_attributes(&mut self, what: crate::timeline::Attributes) {
        if self.clip_board.is_empty() || self.selection.is_empty() {
            return self.status = "Copy a clip, select others, then paste its attributes".into();
        }
        self.end_track(); // it may follow a grade that goes now
        self.one_step(|app| {
            // The speed first: volume keys and fades then land where they are in the copied clip.
            if what.speed {
                app.paste_speed();
            }
            app.give_attributes(&app.clip_board.clone(), &app.selection.clone(), what);
        });
        if what.grade {
            self.color_node = 0;
        }
        self.status = "Pasted attributes".into();
    }

    fn give_attributes(&mut self, from: &crate::timeline::Clipboard, refs: &[ClipRef], what: crate::timeline::Attributes) {
        let before = self.timeline.clone();
        self.timeline.paste_attributes(from, refs, what);
        for &r in refs {
            let fps = self.clip_fps(r);
            if let Some(c) = self.timeline.get_mut(r).filter(|c| c.comp.as_ref().is_some_and(|k| k.stretches(None))) {
                let (range, back) = (c.file_range(), c.rate.speed < 0.0);
                c.comp.as_mut().map(Arc::make_mut).unwrap().settle(range, back, fps);
            }
        }
        self.commit(before);
    }

    /// The clips Copy and Paste Composition are about: the one that's open on the Compose page, else the selected pictures.
    pub(crate) fn comp_clips(&self) -> Vec<ClipRef> {
        if self.page == Page::Compose {
            return self.look_clip().into_iter().collect();
        }
        let mut refs: Vec<ClipRef> = self.selection.iter().flat_map(|&r| self.timeline.with_links(r)).filter(|&r| r.kind == Kind::Video && self.timeline.get(r).is_some_and(|c| !c.caption)).collect();
        refs.sort_by_key(|r| (r.start, r.track));
        refs.dedup();
        refs
    }

    /// Nodes of its own, besides what the Edit page's inspector does.
    fn has_comp(&self, r: ClipRef) -> bool {
        self.timeline.get(r).and_then(|c| c.comp.as_ref()).is_some_and(|c| c.nodes.iter().any(|n| !matches!(n.op, crate::comp::Op::MediaIn | crate::comp::Op::MediaOut | crate::comp::Op::Inspector(_))))
    }

    pub(crate) fn copy_comp(&mut self, refs: &[ClipRef]) {
        match refs.iter().find(|&&r| self.has_comp(r)).and_then(|&r| self.timeline.get(r)).cloned() {
            Some(c) => (self.comp_board, self.status) = (Some(c), "Copied the composition".into()),
            None => self.status = "Select a clip that has a composition to copy".into(),
        }
    }

    /// Replace these clips' compositions by the copied one. Their inspector settings stay.
    pub(crate) fn paste_comp(&mut self, refs: &[ClipRef]) {
        let Some(from) = self.comp_board.clone() else { return self.status = "Copy a clip's composition first".into() };
        let refs: Vec<ClipRef> = refs.iter().copied().filter(|r| self.timeline.tracks(r.kind).get(r.track).is_some_and(|t| !t.locked)).collect();
        if refs.is_empty() {
            return self.status = "Select clips on unlocked tracks to paste the composition to".into();
        }
        self.end_track(); // it may follow a node that goes now
        let what = crate::timeline::Attributes { inspector: false, grade: false, blend: false, zoom: false, ..Default::default() };
        self.give_attributes(&vec![(Kind::Video, 0, from)], &refs, what);
        // They name nodes of the compositions that went.
        (self.comp_sel, self.comp_view, self.comp_right) = (None, None, None);
        self.comp_multi.clear();
        self.key_sel.clear();
        self.status = format!("Pasted the composition to {} clip(s)", refs.len());
    }

    pub(crate) fn comp_menu(&mut self, ui: &mut egui::Ui, refs: &[ClipRef]) {
        if ui.add_enabled(refs.iter().any(|&r| self.has_comp(r)), egui::Button::new("Copy Composition").shortcut_text(self.keymap.label("copy_comp"))).clicked() {
            self.copy_comp(refs);
        }
        let paste = egui::Button::new("Paste Composition").shortcut_text(self.keymap.label("paste_comp"));
        if ui.add_enabled(self.comp_board.is_some(), paste).on_hover_text("Replaces the composition; position, crop and opacity from the Inspector stay").clicked() {
            self.paste_comp(refs);
        }
    }

    /// Move the selected clips by whole frames.
    pub fn nudge(&mut self, frames: i64) {
        if let Some(e) = self.edit_point() {
            return self.nudge_edit(e, frames);
        }
        let Some(&first) = self.selection.first() else { return };
        let fps = self.fps();
        let before = self.timeline.clone();
        let dt = fps.time_of((fps.frame_of(first.start) + frames).max(0)) - first.start;
        self.selection = self.timeline.move_clips(&self.selection, dt, 0, 0);
        self.commit(before);
    }

    /// Ripple the start (or end) of the clips under the playhead to it: the selected ones, or else the one on the
    /// lowest track with Auto Select on. The other tracks stay in step.
    pub fn trim_to_playhead(&mut self, left: bool) {
        let fps = self.fps();
        let t = fps.snap(self.timeline_mon.playhead);
        let under = |r: &ClipRef| self.timeline.get(*r).is_some_and(|c| c.start < t && t < c.end());
        let mut refs: Vec<ClipRef> = self.selection.iter().copied().filter(under).collect();
        if refs.is_empty() {
            refs.extend(self.timeline.auto_tracks().into_iter().filter_map(|(k, i)| self.timeline.at(k, i, t)).find(under));
        }
        // The nearest edge goes to the playhead, the others by as much.
        refs.sort_by_key(|&r| if left { -r.start } else { self.timeline.get(r).map_or(0, Clip::end) });
        let Some(&first) = refs.first() else { return };
        let before = self.timeline.clone();
        let lens: Vec<i64> = self.media.iter().map(|m| m.info.duration).collect();
        self.timeline.ripple_trim(&refs, left, t, |m| lens[m], fps.time_of(1));
        // What was under the playhead is now at the start of the trimmed clip.
        if left && self.timeline != before {
            let audio = self.audio.clone();
            self.timeline_mon.seek(&audio, first.start);
        }
        self.commit(before);
    }

    /// Paste copied clips at the playhead (overwriting), then select them and move past them.
    pub fn paste_clips(&mut self, insert: bool) {
        if self.clip_board.is_empty() {
            return self.status = format!("Copy clips first ({})", self.keymap.label("copy"));
        }
        if self.clip_board.iter().any(|c| self.holds_this(c.2.media)) {
            return self.status = "A compound clip can't be put inside itself".into();
        }
        let before = self.timeline.clone();
        let at = self.fps().snap(self.timeline_mon.playhead);
        self.timeline.solo.0 = false;
        let mut clips = self.clip_board.clone();
        self.settle_captions(&mut clips);
        // A picture from the track that has the subtitles here gets a new one under them.
        let new = |c: &(Kind, usize, Clip)| !c.2.caption && self.timeline.is_subtitles(c.0, c.1);
        clips.retain(|c| new(c) || self.timeline.tracks(c.0).get(c.1).is_none_or(|t| t.auto()));
        if insert {
            let mut tracks: Vec<(Kind, usize)> = clips.iter().filter(|c| !new(c)).map(|c| (c.0, c.1)).collect();
            tracks.dedup();
            self.timeline.insert_space(at, clips.iter().map(|c| c.2.end()).max().unwrap_or(0), &tracks);
        }
        self.selection = self.timeline.paste(&clips, at);
        if self.selection.is_empty() {
            self.status = "Nothing pasted: the tracks they came from are locked or have Auto Select off".into();
        }
        let end = self.selection.iter().filter_map(|&r| self.timeline.get(r)).map(|c| c.end()).max();
        self.commit(before);
        if let Some(end) = end {
            let audio = self.audio.clone();
            self.timeline_mon.seek(&audio, end);
        }
    }

    /// Show the source frame of the clip at the playhead (the selected clip, if it's there) in the
    /// source viewer.
    pub fn match_frame(&mut self) {
        let t = self.timeline_mon.playhead;
        // Subtitles, titles and generators have no source: the picture under them does.
        let filmed = |r: &ClipRef| self.timeline.get(*r).is_some_and(|c| !c.disabled && !is_made(&self.media[c.media].path));
        let shown = self.timeline.video.iter().enumerate().rev().filter(|(_, t)| !t.off && !t.no_auto);
        let picture = shown.filter_map(|(i, _)| self.timeline.at(Kind::Video, i, t)).find(filmed);
        let r = self.selection.iter().copied().find(|&r| self.timeline.get(r).is_some_and(|c| c.start <= t && t < c.end())).or(picture).or_else(|| self.timeline.clip_at(t));
        let Some(c) = r.and_then(|r| self.timeline.get(r)).cloned() else {
            return self.status = "No clip at the playhead".into();
        };
        let path = self.media[c.media].path.clone();
        let none = is_made(&path);
        self.load_source(path);
        if none {
            return; // the source viewer keeps its clip and marks
        }
        self.source_marks = c.file_marks();
        let audio = self.audio.clone();
        // With a Time Stretcher that's another one than the clip's own.
        let slow = !c.rate.is_normal() || c.comp.as_ref().is_some_and(|k| k.stretches(None));
        let t = if slow { self.fps().snap(t).max(c.start) } else { t }; // as the viewer shows it, wherever in a frame it was paused
        let at = c.rate.file(c.src_in + t - c.start);
        let at = c.comp.as_ref().filter(|_| c.rate.speed != 0.0).map_or(at, |k| k.shown_at(at).max(0));
        self.source_mon.seek(&audio, at);
        self.source_focus = true;
        self.selected_media = Some(c.media);
    }

    /// The whole timeline in view; from there, back to the zoom before it, around the playhead.
    pub fn zoom_to_fit(&mut self) {
        let secs = (self.timeline.duration() as f64 / SEC as f64).max(1.0);
        let fit = (self.tl_width as f64 * 0.96 / secs).clamp(2.0, 600.0);
        let (pps, scroll) = self.tl_glide.unwrap_or((self.pps, self.scroll));
        if (pps, scroll) != (fit, 0.0) {
            self.zoom_back = Some(pps);
            self.show_timeline_at(fit, 0.0);
        } else if let Some(back) = self.zoom_back.take() {
            let at = self.timeline_mon.playhead as f64 / SEC as f64;
            self.show_timeline_at(back, (at - self.tl_width as f64 / 2.0 / back).max(0.0));
        }
    }

    /// Zoom the timeline by `k`. The playhead stays where it is on screen; out of view, it comes to the middle.
    pub fn zoom_timeline(&mut self, k: f64) {
        let (pps, scroll) = self.tl_glide.unwrap_or((self.pps, self.scroll));
        let (new, at) = ((pps * k).clamp(2.0, 600.0), self.timeline_mon.playhead as f64 / SEC as f64);
        let x = Some((at - scroll) * pps).filter(|x| (0.0..=self.tl_width as f64).contains(x)).unwrap_or(self.tl_width as f64 / 2.0);
        self.show_timeline_at(new, (at - x / new).max(0.0));
    }

    /// Zoom and scroll the Edit timeline, gliding there unless animations are off.
    fn show_timeline_at(&mut self, pps: f64, scroll: f64) {
        if self.prefs.animations {
            self.tl_glide = Some((pps, scroll));
        } else {
            (self.pps, self.scroll, self.tl_glide) = (pps, scroll, None);
        }
    }

    /// One frame of that glide.
    fn glide_timeline(&mut self, ctx: &egui::Context) {
        let Some((pps, scroll)) = self.tl_glide else { return };
        let k = 1.0 - (-18.0 * ctx.input(|i| i.stable_dt) as f64).exp();
        self.pps *= (pps / self.pps).powf(k);
        self.scroll += (scroll - self.scroll) * k;
        // Within half a pixel over the whole width: there.
        if (pps / self.pps - 1.0).abs() < 0.0003 && ((scroll - self.scroll) * pps).abs() < 0.5 {
            (self.pps, self.scroll, self.tl_glide) = (pps, scroll, None);
        }
        ctx.request_repaint();
    }

    /// Cut the selected clips at `t`, or if none of them is there, every track with Auto Select on.
    pub fn split_at(&mut self, t: i64) {
        let fps = self.fps();
        let before = self.timeline.clone();
        let mut refs: Vec<ClipRef> = self.selection.iter().flat_map(|&r| self.timeline.with_links(r)).collect();
        refs.sort_by_key(|r| (r.kind == Kind::Audio, r.track, r.start));
        refs.dedup();
        if self.timeline.split_clips(refs, fps.snap(t)) || self.timeline.split_all(fps.snap(t)) {
            self.status = format!("Split at {}", fps.timecode(t));
        }
        self.commit(before);
    }

    /// Delete the selected clips (and their linked clips), leaving a gap or closing it.
    pub fn delete_selected(&mut self, ripple: bool) {
        if self.delete_cut() || self.delete_volume_key() {
            return;
        }
        let before = self.timeline.clone();
        if let Some((kind, track, a, b)) = self.gap() {
            self.timeline.close_gap(kind, track, a, b);
            return self.commit(before);
        }
        if let Some((a, b)) = self.marked_range() {
            self.timeline.remove_range(a, b, ripple);
            (self.timeline.mark_in, self.timeline.mark_out) = (None, None); // so doing it again can't take what's there now
            self.status = "Removed In to Out".into();
            return self.commit(before);
        }
        let selection = std::mem::take(&mut self.selection);
        if ripple {
            self.timeline.ripple_delete(&selection);
        } else {
            self.timeline.remove(&selection);
        }
        self.commit(before);
    }

    /// In to Out on the timeline, which Delete, Cut and Copy work on while nothing is selected.
    pub fn marked_range(&self) -> Option<(i64, i64)> {
        self.timeline.mark_in.zip(self.timeline.mark_out).filter(|&(a, b)| a < b && self.selection.is_empty() && self.cut_sel.is_none() && self.gap().is_none() && self.edit_point().is_none())
    }

    /// Nothing but clips is picked any more.
    fn let_go(&mut self) {
        (self.cut_sel, self.vol_key, self.gap_sel, self.edit_point) = (None, None, None, None);
    }

    /// The selected gap, while it's still there and nothing else is selected.
    pub fn gap(&self) -> Option<(Kind, usize, i64, i64)> {
        self.gap_sel.filter(|&(kind, track, a, b)| self.selection.is_empty() && self.cut_sel.is_none() && self.timeline.gap_at(kind, track, a) == Some((a, b)))
    }

    pub fn append_clip(&mut self, media: usize) {
        let (duration, at) = (self.media[media].info.clip_len(), self.timeline.duration());
        let [v, a] = self.destinations();
        self.place_media(media, 0, duration, at, false, v, a);
    }

    /// Where edits from the source viewer and the pool go: `dest`, or the lowest unlocked track where that one is locked
    /// or gone.
    pub fn destinations(&self) -> [Option<usize>; 2] {
        [(self.dest[0], &self.timeline.video), (self.dest[1], &self.timeline.audio)].map(|(d, tracks)| {
            let open = |i: &usize| tracks.get(*i).is_some_and(|t| !t.locked && t.subtitle.is_none());
            d.and_then(|d| Some(d).filter(open).or_else(|| (0..tracks.len()).find(open)))
        })
    }

    /// Lay `src_in..src_out` of a pool item at `at`: picture on video track `v`, sound on audio track `a`, linked.
    /// Overwrites what's there, or with `insert` pushes everything after `at` along first.
    #[allow(clippy::too_many_arguments)]
    pub fn place_media(&mut self, media: usize, src_in: i64, src_out: i64, at: i64, insert: bool, v: Option<usize>, a: Option<usize>) -> bool {
        self.place_clip(Clip { media, start: at, src_in, src_out, ..Clip::default() }, insert, v, a)
    }

    fn place_clip(&mut self, clip: Clip, insert: bool, v: Option<usize>, a: Option<usize>) -> bool {
        let (media, at, end) = (clip.media, clip.start, clip.end());
        let info = &self.media[media].info;
        let (v, a) = (v.filter(|_| info.has_video()), a.filter(|_| info.has_audio));
        if v.is_none() && a.is_none() {
            self.status = format!("No track to put {} on: click a track's number to send edits there", self.media[media].name);
            return false;
        }
        if end <= at {
            self.status = format!("{} has no known duration", self.media[media].name);
            return false;
        }
        let locked = |k: Kind, i: usize| self.timeline.tracks(k).get(i).is_some_and(|t| t.locked);
        if v.is_some_and(|v| locked(Kind::Video, v)) || a.is_some_and(|a| locked(Kind::Audio, a)) {
            self.status = "That track is locked".into();
            return false;
        }
        if self.media[media].info.has_video() && v.is_some_and(|v| self.timeline.is_subtitles(Kind::Video, v)) {
            self.status = "That track is for subtitles; drop it on another, or above it for a new one".into();
            return false;
        }
        let before = self.timeline.clone();
        let on: Vec<(Kind, usize)> = v.map(|v| (Kind::Video, v)).into_iter().chain(a.map(|a| (Kind::Audio, a))).collect();
        if insert {
            self.timeline.insert_space(at, end - at, &on);
        }
        let link = if on.len() > 1 { self.timeline.new_link() } else { 0 };
        let clip = Clip { link, ..clip };
        self.timeline.solo.0 = false;
        let placed: Vec<ClipRef> = on.into_iter().map(|(k, i)| self.timeline.place(k, i, clip.clone())).collect();
        self.selection = placed[..1].to_vec();
        self.timeline.relink_cut(at, end);
        self.commit(before);
        true
    }

    /// What some edits fill: In to Out, else the clip at the playhead on a destination track, else with `gaps` the gap.
    fn edit_target(&self, gaps: bool) -> Option<(i64, i64)> {
        let (tl, t, [v, a]) = (&self.timeline, self.timeline_mon.playhead, self.destinations());
        let on: Vec<(Kind, usize)> = v.map(|v| (Kind::Video, v)).into_iter().chain(a.map(|a| (Kind::Audio, a))).collect();
        let marked = tl.mark_in.zip(tl.mark_out).filter(|(a, b)| a < b);
        let clip = || on.iter().find_map(|&(k, i)| tl.get(tl.at(k, i, t)?)).map(|c| (c.start, c.end()));
        marked.or_else(clip).or_else(|| on.iter().filter(|_| gaps).find_map(|&(k, i)| tl.gap_at(k, i, t)))
    }

    /// Three-point edit: the source viewer's in..out (or whole clip) onto the destination tracks, at the timeline's in
    /// mark (or playhead).
    pub fn source_edit(&mut self, how: SourceEdit) {
        let Some(path) = self.source.clone() else {
            return self.status = "Open a clip in the source viewer first".into();
        };
        let Some(media) = self.media.iter().position(|m| m.path == path) else {
            return self.status = "Add the clip to the media pool first".into();
        };
        let [mut v, mut a] = self.destinations();
        let info = &self.media[media].info;
        let (dur, len, still) = (info.duration, info.clip_len(), info.still);
        let filling = matches!(how, SourceEdit::Replace | SourceEdit::RippleOverwrite | SourceEdit::FitToFill);
        let tl = if filling || how == SourceEdit::Append { (None, None) } else { (self.timeline.mark_in, self.timeline.mark_out) };
        let (src_in, src_out, at) = three_point(self.source_marks, tl, self.edit_time(), len, dur);
        if src_out <= src_in {
            return self.status = "The source marks leave nothing to edit".into();
        }
        let mut clip = Clip { media, start: at, src_in, src_out, ..Clip::default() };
        let target = self.edit_target(how == SourceEdit::FitToFill);
        let (from, to) = match target {
            None if filling => return self.status = "Mark In and Out, or put the playhead on a clip on a destination track".into(),
            t => t.unwrap_or_default(),
        };
        match how {
            SourceEdit::Insert | SourceEdit::Overwrite => {}
            SourceEdit::Append => clip.start = self.timeline.duration(),
            SourceEdit::OnTop => {
                let free = |kind, on: Option<usize>| on.map(|_| self.timeline.free_track(kind, at, clip.end()));
                (v, a) = match (free(Kind::Video, v), free(Kind::Audio, a)) {
                    (Some(None), _) | (_, Some(None)) => return self.status = "There's no free track for it".into(),
                    (v, a) => (v.flatten(), a.flatten()),
                };
                // A new one, not the subtitle track that has its number.
                v = v.map(|v| if self.timeline.is_subtitles(Kind::Video, v) { self.timeline.video.len() } else { v });
            }
            SourceEdit::Replace => {
                let first = self.source_mon.playhead - (self.edit_time() - from);
                // Frames of another rate: that's the file's first one.
                let first = if (-self.source_fps().time_of(1)..0).contains(&first) { 0 } else { first };
                clip = Clip { start: from, src_in: if still { 0 } else { first }, ..clip };
                clip.src_out = clip.src_in + to - from;
                if clip.src_in < 0 || clip.src_out > dur {
                    return self.status = "The source is too short around its playhead to replace all of that".into();
                }
            }
            SourceEdit::RippleOverwrite => clip.start = from,
            SourceEdit::FitToFill => {
                let speed = if still { 1.0 } else { (src_out - src_in) as f64 / (to - from) as f64 };
                if !(0.1..=8.0).contains(&speed) {
                    return self.status = format!("That would need {:.0}% speed; clips play at 10% to 800%", speed * 100.0);
                }
                let first = (src_in as f64 / speed) as i64;
                clip = Clip { start: from, src_in: first, src_out: first + to - from, ..clip };
                if speed != 1.0 {
                    clip.rate = crate::timeline::Rate { speed, ..Default::default() };
                }
            }
        }
        let end = clip.end();
        let mut done = false;
        self.one_step(|app| {
            let info = &app.media[media].info;
            // Only where there's something to put instead.
            let (v2, a2) = (v.filter(|_| info.has_video()), a.filter(|_| info.has_audio));
            let on: Vec<(Kind, usize)> = v2.map(|v| (Kind::Video, v)).into_iter().chain(a2.map(|a| (Kind::Audio, a))).collect();
            if how == SourceEdit::RippleOverwrite && !on.is_empty() {
                app.timeline.resize_range(from, to, end - from, &on);
            }
            done = app.place_clip(clip, how == SourceEdit::Insert, v, a);
            if done {
                (app.timeline.mark_in, app.timeline.mark_out) = (None, None);
            }
        });
        if done {
            if how != SourceEdit::Replace {
                let audio = self.audio.clone();
                self.timeline_mon.seek(&audio, end);
            }
            self.source_focus = false;
        }
    }

    /// The playhead where edits go: on a frame, or on the edge of a clip it's exactly at (a file's length needn't be whole
    /// frames). While it plays, the playhead is anywhere in between.
    fn edit_time(&self) -> i64 {
        let t = self.timeline_mon.playhead;
        let edge = self.timeline.video.iter().chain(&self.timeline.audio).flat_map(|tr| &tr.clips).any(|c| c.start == t || c.end() == t);
        if edge { t } else { self.fps().snap(t) }
    }

    pub fn source_active(&self) -> bool {
        self.page == Page::Media || (self.page == Page::Edit && self.source_focus && self.source.is_some())
    }

    /// The active viewer's In and Out.
    pub fn marks(&self) -> (Option<i64>, Option<i64>) {
        if self.source_active() { self.source_marks } else { (self.timeline.mark_in, self.timeline.mark_out) }
    }

    pub fn put_marks(&mut self, marks: (Option<i64>, Option<i64>)) {
        if self.source_active() {
            self.source_marks = marks;
        } else {
            let before = self.timeline.clone();
            (self.timeline.mark_in, self.timeline.mark_out) = marks;
            self.commit(before);
        }
    }

    /// Mark in or out on the active viewer. Out is exclusive: it includes the frame under the playhead.
    pub fn set_mark(&mut self, out: bool) {
        let (i, o) = self.marks();
        let (mon, _, fps) = self.active_monitor();
        let (now, next) = (fps.snap(mon.playhead), fps.time_of(fps.frame_of(mon.playhead) + 1));
        let now = if self.source_active() { now } else { self.edit_time() };
        self.put_marks(if out { (i.filter(|&i| i < next), Some(next)) } else { (Some(now), o.filter(|&o| o > now)) });
    }

    /// Mark the clip at the playhead on the lowest track with Auto Select on, or the gap there. In the source viewer:
    /// all of the clip.
    pub fn mark_clip(&mut self) {
        if self.source_active() {
            return self.source_marks = (Some(0), self.source_info().map(|i| i.clip_len()));
        }
        let (tl, t) = (&self.timeline, self.timeline_mon.playhead);
        let tracks = tl.auto_tracks();
        let clip = tracks.iter().find_map(|&(k, i)| tl.at(k, i, t)).and_then(|r| tl.get(r)).map(|c| (c.start, c.end()));
        match clip.or_else(|| tracks.iter().find_map(|&(k, i)| tl.gap_at(k, i, t))) {
            Some((a, b)) => self.put_marks((Some(a), Some(b))),
            None => self.status = "No clip or gap at the playhead".into(),
        }
    }

    /// Mark from the start of the first selected clip to the end of the last.
    pub fn mark_selection(&mut self) {
        let clips = || self.selection.iter().filter_map(|&r| self.timeline.get(r));
        let marks = (clips().map(|c| c.start).min(), clips().map(|c| c.end()).max());
        if marks.0.is_some() {
            self.source_focus = false;
            self.put_marks(marks);
        }
    }

    /// Move the selected clips a track up or down on screen: pictures if there are any (their sound stays), else sound.
    pub fn move_tracks(&mut self, up: bool) {
        let video = self.selection.iter().any(|r| r.kind == Kind::Video);
        let d = if up == video { 1 } else { -1 };
        let before = self.timeline.clone();
        self.selection = self.timeline.move_clips(&self.selection, 0, if video { d } else { 0 }, if video { 0 } else { d });
        self.commit(before);
    }

    /// Select the clips from the playhead on, on the selected clip's track, else that of the clip at the playhead.
    pub fn select_forward_track(&mut self) {
        let t = self.timeline_mon.playhead;
        let on = self.selection.first().copied().or_else(|| self.timeline.clip_at(t)).map(|r| (r.kind, r.track));
        let Some(on) = on.or_else(|| self.timeline.auto_tracks().first().copied()) else { return };
        self.timeline.solo.0 = false;
        self.let_go();
        self.selection = self.timeline.tracks(on.0)[on.1].clips.iter().filter(|c| c.start >= t).map(|c| ClipRef { kind: on.0, track: on.1, start: c.start }).collect();
        self.selection.retain(|r| !self.timeline.tracks(r.kind)[r.track].locked);
    }

    /// The marker at the playhead.
    pub fn marker_here(&self) -> Option<usize> {
        let t = self.fps().snap(self.timeline_mon.playhead);
        self.timeline.markers.iter().position(|m| m.t == t)
    }

    /// Mark the playhead; `edit` opens the marker's settings. If there's one already, that's what they open for.
    pub fn add_marker(&mut self, edit: bool) {
        let here = self.marker_here();
        let i = here.unwrap_or_else(|| {
            let before = self.timeline.clone();
            let i = self.timeline.add_marker(self.fps().snap(self.timeline_mon.playhead));
            self.commit(before);
            i
        });
        if edit || here.is_some() {
            self.edit_marker(i);
        }
    }

    pub fn edit_marker(&mut self, index: usize) {
        self.dialog = self.timeline.markers.get(index).map(|m| Dialog::EditMarker { index, m: m.clone() });
    }

    /// Move the timeline playhead to the previous or next clip edge.
    pub fn jump_edit(&mut self, forward: bool) {
        let (points, at) = (self.timeline.edit_points(), self.timeline_mon.playhead);
        let to = if forward { points.into_iter().find(|&p| p > at) } else { points.into_iter().rev().find(|&p| p < at) };
        if let Some(t) = to {
            let audio = self.audio.clone();
            self.timeline_mon.seek(&audio, t);
        }
    }

    pub fn add_track(&mut self, kind: Kind) {
        let before = self.timeline.clone();
        if self.timeline.tracks(kind).len() < 16 {
            self.timeline.add_track(kind);
        }
        self.commit(before);
    }

    /// Give the selected clips one shared link, or unlink them (and whatever they were linked to).
    pub fn link_selected(&mut self, link: bool) {
        let before = self.timeline.clone();
        let (id, refs) = if link {
            (self.timeline.new_link(), self.selection.iter().copied().filter(|r| !self.timeline.tracks(r.kind)[r.track].locked).collect::<Vec<_>>())
        } else {
            (0, self.selection.iter().flat_map(|&r| self.timeline.with_links(r)).collect())
        };
        for r in refs {
            if let Some(c) = self.timeline.get_mut(r) {
                c.link = id;
            }
        }
        self.commit(before);
    }

    // ---- per-frame plumbing -------------------------------------------------------------------

    fn handle_messages(&mut self, ctx: &egui::Context) {
        // What changes clips waits for a drag to end: the drag works from the clips as they were.
        // An open marker window goes by the marker's number.
        let busy = self.drag.is_some() || self.look_before.is_some() || matches!(self.dialog, Some(Dialog::EditMarker { .. }));
        if !busy {
            std::mem::take(&mut self.msgs_held).into_iter().for_each(|m| self.tx.send(m).unwrap_or(()));
        }
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Loudness { .. } | Msg::Beats(..) | Msg::LinedUp { .. } | Msg::Scenes(..) | Msg::Graded(..) if busy => self.msgs_held.push(msg),
                Msg::Probed(path, Ok((info, frame))) => {
                    let px = frame.map(|f| Thumb { width: f.width, height: f.height, rgba: f.rgba });
                    let thumb = px.as_ref().map(|t| {
                        let img = egui::ColorImage::from_rgba_premultiplied([t.width, t.height], &t.rgba);
                        ctx.load_texture(path.display().to_string(), img, TextureOptions::LINEAR)
                    });
                    let mut resized = false;
                    for m in self.media.iter_mut().filter(|m| m.path == path) {
                        m.thumb = thumb.clone();
                        m.thumb_px = px.as_ref().map(|t| Thumb { width: t.width, height: t.height, rgba: t.rgba.clone() });
                        if std::mem::take(&mut m.offline) {
                            self.waves.remove(&path);
                            self.source_mon.again();
                            self.timeline_mon.again();
                        }
                        // Builds before 1.0 kept a sideways file's size, or one with stretched pixels, as it lies in the file.
                        let size = (info.width, info.height);
                        resized |= std::mem::replace(&mut m.info.width, size.0) != size.0 || std::mem::replace(&mut m.info.height, size.1) != size.1;
                    }
                    if resized {
                        self.refresh_nests();
                    }
                    self.desk.forget(); // graded from the picture before this one
                    if self.relinking.remove(&path) {
                        self.relinked(&path, &info);
                    }
                    self.probes.insert(path, Probe::Ok { info, thumb, px });
                }
                // A compound clip isn't a file that comes back: forget it, so it's tried again later.
                Msg::Probed(path, Err(_)) if crate::nest::id(&path).is_some() => {
                    self.probes.remove(&path);
                }
                Msg::Probed(path, Err(e)) => {
                    for m in self.media.iter_mut().filter(|m| m.path == path) {
                        m.offline = true;
                    }
                    // Still `relinking`: its length is taken over once it can be read.
                    self.probes.insert(path, Probe::Failed(e));
                }
                Msg::Track(from, m) => self.on_track(from, m),
                Msg::Wave(p, w) => {
                    self.waves.insert(p, Arc::new(w));
                }
                Msg::Relinked(found, missing) => {
                    self.apply_relink(found);
                    if missing > 0 {
                        self.status += &format!("; {missing} not found, or several files fit: use Replace File for those");
                    }
                }
                Msg::Back(found) => self.files_back(found),
                Msg::Beats(tl, found) => self.on_beats(tl, found),
                Msg::LinedUp { tl, still, found } => self.on_lined_up(tl, still, found),
                Msg::Graded(tl, found, failed) => self.on_graded(tl, found, failed),
                Msg::Note(s) => self.status = s,
                Msg::Ai(c) => self.ai_calls.push_back(c),
                Msg::Scenes(tl, found) => self.on_scenes(tl, found),
                Msg::Transcribed { tl, words, stop } => self.on_transcribed(tl, words, &stop),
                Msg::Skimmed(path, f) => self.skimmed(path, f, ctx),
                Msg::Loudness { tl, found, how } if tl == self.current_tl => self.normalize_to(found, how),
                Msg::Loudness { .. } => self.status = "Another timeline is open now: no levels were changed".into(),
                Msg::Rendered(r) => {
                    self.render_finished(r, ctx);
                }
            }
        }
        self.look_for_missing(ctx);
        self.drain_imports();
        self.ai_step(ctx);
    }

    /// The monitor the transport keys drive on this page.
    fn active_monitor(&mut self) -> (&mut Monitor, Program, Fps) {
        if self.source_active() {
            let (p, fps) = (self.source_program(), self.source_fps());
            (&mut self.source_mon, p, fps)
        } else {
            let (p, fps) = (self.timeline_program(), self.fps());
            (&mut self.timeline_mon, p, fps)
        }
    }

    fn handle_keys(&mut self, ctx: &egui::Context) {
        if self.keymap_ed.capturing.is_some() {
            return; // the Keyboard settings page is waiting for a key
        }
        let typing = ctx.egui_wants_keyboard_input();
        let page = self.page;
        let ids = self.keymap.pressed(ctx, |id| {
            (keymap::GLOBAL.contains(&id) || !typing) && keymap::pages(id).is_none_or(|p| p.contains(&page))
        });
        for id in ids {
            self.run_action(&id, ctx);
        }
    }

    /// Do what a keyboard action does.
    fn run_action(&mut self, id: &str, ctx: &egui::Context) {
        let audio = self.audio.clone();
        match id {
            "save" => {
                self.save_project();
            }
            "settings" => self.open_settings(settings::Page::Project),
            "import" => self.pick_import(),
            "export_still" => self.export_still(ctx),
            // A drag ends as a step of its own, made from how things were when it began.
            "undo" | "redo" if self.look_before.is_some() || self.drag.as_ref().is_some_and(|d| !matches!(d, edit::Drag::Scrub { .. } | edit::Drag::Select { .. })) => {}
            "undo" => self.undo(),
            "redo" => self.redo(),
            "split" => self.split_at(self.timeline_mon.playhead),
            "loop" => {
                let (mon, ..) = self.active_monitor();
                mon.looping = !mon.looping;
            }
            "clear_marks" => self.put_marks((None, None)),
            "clear_in" => self.put_marks((None, self.marks().1)),
            "clear_out" => self.put_marks((self.marks().0, None)),
            "mark_in" => self.set_mark(false),
            "mark_out" => self.set_mark(true),
            "mark_clip" => self.mark_clip(),
            "mark_selection" => self.mark_selection(),
            "goto_in" | "goto_out" | "play_in_out" | "play_around" => {
                let (a, b) = self.marks();
                let (mon, program, fps) = self.active_monitor();
                // Out is the end of the last frame marked: that frame is the one to show.
                let last = fps.time_of((fps.frame_of(b.unwrap_or(program.duration())) - 1).max(0));
                match (id, a, b) {
                    ("goto_in", Some(a), _) => mon.seek(&audio, a),
                    ("goto_out", _, Some(_)) => mon.seek(&audio, last),
                    ("play_in_out", ..) => mon.play_range(&audio, program.clone(), a.unwrap_or(0), b.unwrap_or(program.duration()), last),
                    ("play_around", ..) => {
                        let at = mon.playhead;
                        mon.play_range(&audio, program, at - 2 * SEC, at + 2 * SEC, at);
                    }
                    _ => {}
                }
            }
            "play" | "prev_frame" | "next_frame" | "prev_second" | "next_second" | "start" | "end" => {
                let (mon, program, fps) = self.active_monitor();
                match id {
                    "play" => mon.toggle(&audio, program, fps),
                    "prev_frame" => mon.step(&audio, -1, fps),
                    "next_frame" => mon.step(&audio, 1, fps),
                    "prev_second" => mon.step(&audio, -fps.whole(), fps),
                    "next_second" => mon.step(&audio, fps.whole(), fps),
                    "start" => mon.seek(&audio, 0),
                    _ => mon.seek(&audio, program.duration()),
                }
            }
            _ if SOURCE_EDITS.iter().any(|e| e.0 == id) => SOURCE_EDITS.iter().filter(|e| e.0 == id).for_each(|e| self.source_edit(e.2)),
            "delete" | "ripple_delete" if self.pool_focus == Some(self.page) && (self.selection.is_empty() || matches!(self.page, Page::Compose | Page::Color)) => {
                let picked = self.pool_selected();
                if !picked.is_empty() {
                    self.dialog = Some(Dialog::RemoveMedia(picked));
                }
            }
            _ if self.color_action(id, ctx) => {}
            "delete" | "ripple_delete" => match self.page {
                Page::Edit | Page::Sound => self.delete_selected(id == "ripple_delete"),
                Page::Compose if self.key_focus => self.delete_selected_keys(),
                Page::Compose => self.delete_node(),
                Page::Media => {
                    if !self.pool_selected().is_empty() {
                        self.dialog = Some(Dialog::RemoveMedia(self.pool_selected()));
                    }
                }
                _ => {}
            },
            "close_gaps" => {
                let before = self.timeline.clone();
                self.status = match self.timeline.close_gaps() {
                    0 => "No gap is empty on every track with Auto Select on".into(),
                    n => format!("Closed {n} gap(s)"),
                };
                self.commit(before);
            }
            "prev_gap" | "next_gap" => {
                if let Some(t) = self.timeline.next_gap(self.timeline_mon.playhead, id == "next_gap") {
                    self.timeline_mon.seek(&audio, t);
                }
            }
            "marker" | "marker_new" => self.add_marker(id == "marker_new"),
            "marker_edit" | "marker_delete" => match self.marker_here() {
                Some(i) if id == "marker_edit" => self.edit_marker(i),
                Some(i) => {
                    let before = self.timeline.clone();
                    self.timeline.markers.remove(i);
                    self.commit(before);
                }
                None => self.status = "There's no marker at the playhead".into(),
            },
            "prev_edit" | "next_edit" if self.page == Page::Color => self.jump_clip(id == "next_edit"),
            "prev_edit" => self.jump_edit(false),
            "next_edit" => self.jump_edit(true),
            "key_smooth" => self.ease_selected_keys(crate::anim::Interp::Smooth),
            "key_linear" => self.ease_selected_keys(crate::anim::Interp::Linear),
            "prev_key" | "next_key" => self.jump_key(id == "next_key"),
            "snapping" => self.prefs.snapping = !self.prefs.snapping,
            "blade_tool" => self.tool = Tool::Blade,
            "select_tool" => self.tool = Tool::Select,
            "select_all" if self.pool_focus == Some(self.page) || self.page == Page::Media => {
                self.selection.clear();
                self.pool_sel = self.pool_items();
                self.selected_media = self.pool_sel.last().copied();
            }
            "deselect" if self.pool_focus == Some(self.page) || self.page == Page::Media => {
                self.pool_sel.clear();
                self.selected_media = None;
            }
            "deselect" if self.page == Page::Compose => {
                self.comp_sel = None;
                self.comp_multi.clear();
            }
            "select_all" | "select_forward" | "select_backward" | "select_at" | "deselect" => {
                self.timeline.solo.0 = false;
                self.pool_focus = None; // what's picked next is on the timeline
                self.let_go();
                let t = self.timeline_mon.playhead;
                self.selection = match id {
                    "select_all" => (self.timeline.auto_tracks().into_iter())
                        .flat_map(|(kind, track)| self.timeline.tracks(kind)[track].clips.iter().map(move |c| ClipRef { kind, track, start: c.start }))
                        .collect(),
                    "select_at" => self.timeline.clip_at(t).into_iter().collect(),
                    "deselect" => Vec::new(),
                    _ => self.timeline.select_from(t, id == "select_forward"),
                };
                if id == "select_at" && self.selection.is_empty() {
                    self.gap_sel = self.timeline.auto_tracks().into_iter().find_map(|(k, i)| self.timeline.gap_at(k, i, t).map(|(a, b)| (k, i, a, b)));
                }
            }
            "select_forward_track" => self.select_forward_track(),
            "clip_first" | "clip_last" => {
                let (t, fps) = (self.timeline_mon.playhead, self.fps());
                let here = self.selection.iter().filter_map(|&r| self.timeline.get(r)).find(|c| c.start <= t && t < c.end());
                if let Some(c) = here.or_else(|| self.timeline.get(self.timeline.clip_at(t)?)) {
                    let to = if id == "clip_first" { c.start } else { fps.time_of((fps.frame_of(c.end()) - 1).max(0)) };
                    self.timeline_mon.seek(&audio, to);
                }
            }
            "toggle_clip" => self.toggle_clips(),
            "copy" if self.page == Page::Compose => self.copy_nodes(ctx),
            "cut" if self.page == Page::Compose => {
                self.copy_nodes(ctx);
                self.delete_node();
            }
            "paste" if self.page == Page::Compose => self.paste_nodes(None),
            "copy" => self.copy_clips(ctx),
            "add_transition" => self.add_transition(&[Kind::Video, Kind::Audio]),
            "add_transition_video" => self.add_transition(&[Kind::Video]),
            "add_transition_audio" => self.add_transition(&[Kind::Audio]),
            "cut" | "ripple_cut" => {
                if !self.selection.is_empty() || self.marked_range().is_some() {
                    self.vol_key = None; // the clip is what's cut
                    self.copy_clips(ctx);
                    self.delete_selected(id == "ripple_cut");
                }
            }
            "paste_attributes" => self.ask_attributes(),
            "copy_comp" => self.copy_comp(&self.comp_clips()),
            "paste_comp" => self.paste_comp(&self.comp_clips()),
            "clip_duration" => {
                if self.selection.is_empty() {
                    self.status = "Select the clips to change first".into();
                } else {
                    self.dialog = Some(Dialog::ClipDuration(String::new()));
                }
            }
            "extend_edit" => self.extend_edit(),
            "select_edit" | "edit_side" => self.pick_edit(id == "edit_side"),
            "goto_time" => self.time_entry = Some((self.source_active(), String::new())),
            "trim_start" | "trim_end" => self.trim_to_playhead(id == "trim_start"),
            "nudge_left" => self.nudge(-1),
            "nudge_right" => self.nudge(1),
            "nudge_left_5" => self.nudge(-5),
            "nudge_right_5" => self.nudge(5),
            "transcribe" => self.open_transcribe(),
            "new_compound" => self.new_compound(),
            "open_compound" => self.open_compound(),
            "decompose" => self.decompose(),
            "join" => {
                let (before, t) = (self.timeline.clone(), self.timeline_mon.playhead);
                // With nothing selected: the cuts at the playhead.
                let here = || {
                    let on = |(kind, track): (Kind, usize)| self.timeline.tracks(kind)[track].clips.iter().filter(|c| c.start == t || c.end() == t).map(move |c| ClipRef { kind, track, start: c.start }).collect::<Vec<_>>();
                    self.timeline.auto_tracks().into_iter().flat_map(on).collect()
                };
                let refs = if self.selection.is_empty() { here() } else { self.selection.clone() };
                self.status = match self.timeline.join(&refs) {
                    0 => "Nothing to join: only cuts inside one clip, with the same settings on both sides, can be undone".into(),
                    n => format!("Joined {n} cut(s)"),
                };
                self.commit(before);
            }
            "swap_left" | "swap_right" if !self.selection.is_empty() => {
                let before = self.timeline.clone();
                match self.timeline.swap(&self.selection, id == "swap_right") {
                    Some(r) => self.selection = r,
                    None => self.status = "Clips swap with one that touches them on that side".into(),
                }
                self.commit(before);
            }
            "dest_up" | "dest_down" => {
                let now = self.destinations()[0];
                // The next one that takes edits; there may be none that way.
                let open = |i: &usize| !self.timeline.video[*i].locked && self.timeline.video[*i].subtitle.is_none();
                let to = match now {
                    Some(v) if id == "dest_up" => (v + 1..self.timeline.video.len()).find(open),
                    Some(v) => (0..v).rev().find(open),
                    None => (0..self.timeline.video.len()).find(open),
                };
                self.dest[0] = to.or(now);
            }
            "move_up" | "move_down" => self.move_tracks(id == "move_up"),
            "trim_tool" => self.tool = Tool::Trim,
            "shuttle_back" | "shuttle_forward" => {
                let (mon, program, _) = self.active_monitor();
                mon.shuttle(&audio, program, if id == "shuttle_back" { -1 } else { 1 });
            }
            "shuttle_stop" => self.active_monitor().0.pause(&audio),
            "paste" | "paste_insert" => self.paste_clips(id == "paste_insert"),
            "swap_inputs" => self.swap_inputs(),
            "view_left" | "view_right" => {
                if let Some(n) = self.comp_sel {
                    self.view_node(n, id == "view_right");
                }
            }
            "bypass_node" => self.bypass_nodes(),
            "rename_node" => {
                let name = self.look_clip().and_then(|r| Some((self.comp_sel?, self.comp_of(r).node(self.comp_sel?)?.name.clone())));
                self.panels.comp_nodes |= name.is_some(); // it's typed on the tile
                self.node_rename = name;
            }
            "select_nodes" => {
                if let Some(r) = self.look_clip() {
                    self.comp_multi = self.comp_of(r).nodes.iter().map(|n| n.id).collect();
                    self.comp_sel = self.comp_multi.first().copied();
                }
            }
            "add_node" | "find_node" => match self.look_clip() {
                None => self.status = "Move the playhead over a clip to add a node".into(),
                Some(_) => {
                    self.panels.comp_nodes = true;
                    self.node_menu = Some(ctx.pointer_hover_pos().unwrap_or(ctx.content_rect().center()));
                }
            },
            "match_frame" => self.match_frame(),
            "freeze" => self.freeze_clips(&self.selection.clone()),
            "transform_box" => self.panels.transform = !self.panels.transform,
            "zoom_fit" if self.page == Page::Compose => self.comp_zoom = 0.0,
            "zoom_in" => self.zoom_timeline(1.4),
            "zoom_out" => self.zoom_timeline(1.0 / 1.4),
            "zoom_fit" => match self.page {
                Page::Media => self.source_mon.zoom = None,
                Page::Color => self.timeline_mon.zoom = None,
                _ => self.zoom_to_fit(),
            },
            "poster" => self.poster_key(true),
            "clear_poster" => self.poster_key(false),
            "cinema" => self.set_cinema(!self.cinema, ctx),
            "prev_marker" | "next_marker" => {
                if let Some(t) = self.timeline.next_marker(self.timeline_mon.playhead, id == "next_marker") {
                    self.timeline_mon.seek(&audio, t);
                }
            }
            _ => {
                if let Some((p, _)) = PAGES.iter().find(|p| id.strip_prefix("page.").is_some_and(|n| n.eq_ignore_ascii_case(p.1))) {
                    self.page = *p;
                }
            }
        }
    }

    /// Switch the selected clips (and their links) off, or back on if they're all off.
    pub fn toggle_clips(&mut self) {
        let refs: Vec<ClipRef> = self.selection.iter().flat_map(|&r| self.timeline.with_links(r)).collect();
        if refs.is_empty() {
            return;
        }
        let off = !refs.iter().all(|&r| self.timeline.get(r).is_some_and(|c| c.disabled));
        let before = self.timeline.clone();
        for r in refs {
            if let Some(c) = self.timeline.get_mut(r) {
                c.disabled = off;
            }
        }
        self.commit(before);
    }

    // ---- shared chrome ------------------------------------------------------------------------

    fn menu_ui(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        egui::MenuBar::new().ui(ui, |ui| {
            ui.menu_button("File", |ui| {
                if ui.button("New Project…").clicked() {
                    self.dialog = Some(Dialog::NewProject(self.library.unique_name("Untitled Project")));
                }
                if ui.button("Project Manager…").clicked() {
                    self.close_project(&ctx);
                }
                if ui.add(egui::Button::new("Save Project").shortcut_text(self.keymap.label("save"))).clicked() {
                    self.save_project();
                }
                if ui.button("Project Backups…").on_hover_text("Earlier states of this project; one opens as a project of its own").clicked()
                    && let Some(id) = self.open.clone()
                {
                    self.show_backups(&id);
                }
                ui.separator();
                if ui.add(egui::Button::new("Import Media…").shortcut_text(self.keymap.label("import"))).clicked() {
                    self.pick_import();
                }
                if ui.button("Import Subtitles…").on_hover_text("An .srt file, onto a subtitle track of its own").clicked() {
                    self.pick_subtitles();
                }
                ui.menu_button("Export", |ui| {
                    if ui.add(egui::Button::new("Current Frame as Still…").shortcut_text(self.keymap.label("export_still"))).on_hover_text("The picture in the viewer in use, at full size: PNG, JPEG or TIFF").clicked() {
                        self.export_still(&ctx);
                    }
                    if ui.add_enabled(self.has_captions(), egui::Button::new("Subtitles…")).on_hover_text("This timeline's subtitles as an .srt file").clicked() {
                        self.export_subtitles();
                    }
                    ui.menu_button("Cut List (EDL)", |ui| {
                        let mut pick = None;
                        for (i, t) in self.timeline.video.iter().enumerate().filter(|(_, t)| t.subtitle.is_none() && !t.clips.is_empty()) {
                            let name = if t.name.is_empty() { format!("V{}…", i + 1) } else { format!("V{}  {}…", i + 1, t.name) };
                            if ui.button(name).on_hover_text("This track's cuts, dissolves and speeds for another program. No effects, grades or sound").clicked() {
                                pick = Some(i);
                            }
                        }
                        if self.timeline.video.iter().all(|t| t.subtitle.is_some() || t.clips.is_empty()) {
                            ui.weak("No picture clips yet");
                        }
                        pick.into_iter().for_each(|i| self.export_edl(i));
                    });
                });
                ui.separator();
                if ui.button("Project Settings…").clicked() {
                    self.open_settings(settings::Page::Project);
                }
                if ui.add(egui::Button::new("Settings…").shortcut_text(self.keymap.label("settings"))).clicked() {
                    self.open_settings(settings::Page::General);
                }
                ui.separator();
                if ui.button("Quit").clicked() {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });
            ui.menu_button("Edit", |ui| {
                let item = |ui: &mut egui::Ui, on: bool, text: &str, keys: &str| ui.add_enabled(on, egui::Button::new(text).shortcut_text(keys)).clicked();
                if item(ui, !self.undo.is_empty(), "Undo", &self.keymap.label("undo")) {
                    self.undo();
                }
                if item(ui, !self.redo.is_empty(), "Redo", &self.keymap.label("redo")) {
                    self.redo();
                }
                ui.separator();
                // What the shortcuts act on: nodes on Compose and Color, the pool on Media, else the timeline.
                let page = self.page;
                let nodes = page == Page::Compose;
                let here = |id: &str| keymap::pages(id).is_none_or(|p| p.contains(&page));
                let (selected, more) = match page {
                    Page::Compose => (!self.comp_multi.is_empty(), false),
                    Page::Color => (self.look_clip().is_some(), false),
                    Page::Media => (!self.pool_selected().is_empty(), false),
                    _ => (!self.selection.is_empty() || self.cut_sel.is_some() || self.marked_range().is_some(), self.gap().is_some()),
                };
                for (id, text) in [("delete", "Delete"), ("ripple_delete", "Ripple Delete")] {
                    if item(ui, here(id) && (selected || more), text, &self.keymap.label(id)) {
                        self.run_action(id, &ctx);
                    }
                }
                if item(ui, true, "Delete Gaps", &self.keymap.label("close_gaps")) {
                    self.run_action("close_gaps", &ctx);
                }
                ui.separator();
                let source = self.source.is_some();
                for (id, text, how) in SOURCE_EDITS {
                    if item(ui, source, text, &self.keymap.label(id)) {
                        self.source_edit(how);
                    }
                }
                ui.separator();
                let copied = match page {
                    Page::Compose => !self.node_board.0.is_empty(),
                    Page::Color => self.desk.node.is_some(),
                    _ => !self.clip_board.is_empty(),
                };
                for (id, on, text) in [
                    ("cut", selected, "Cut"),
                    ("ripple_cut", selected, "Ripple Cut"),
                    ("copy", selected, "Copy"),
                    ("paste", copied, "Paste"),
                    ("paste_insert", copied, "Paste Insert"),
                ] {
                    if item(ui, here(id) && on, text, &self.keymap.label(id)) {
                        self.run_action(id, &ctx);
                    }
                }
                if item(ui, here("paste_attributes") && selected && copied, "Paste Attributes…", &self.keymap.label("paste_attributes")) {
                    self.ask_attributes();
                }
                let refs = self.comp_clips();
                for (id, text, on) in [("copy_comp", "Copy Composition", refs.iter().any(|&r| self.has_comp(r))), ("paste_comp", "Paste Composition", self.comp_board.is_some() && !refs.is_empty())] {
                    if item(ui, here(id) && on, text, &self.keymap.label(id)) {
                        self.run_action(id, &ctx);
                    }
                }
                ui.separator();
                for (id, text) in [("swap_left", "Swap Clips Towards Left"), ("swap_right", "Swap Clips Towards Right")] {
                    if item(ui, !self.selection.is_empty(), text, &self.keymap.label(id)) {
                        self.run_action(id, &ctx);
                    }
                }
                ui.separator();
                for (id, text) in [(if nodes { "select_nodes" } else { "select_all" }, "Select All"), ("deselect", "Deselect All"), ("select_forward_track", "Select Clips Forward on This Track"), ("select_forward", "Select Clips Forward on All Tracks"), ("select_backward", "Select Clips Backward on All Tracks")] {
                    if item(ui, true, text, &self.keymap.label(id)) {
                        self.run_action(id, &ctx);
                    }
                }
            });
            ui.menu_button("Timeline", |ui| {
                ui.menu_button("Timelines", |ui| self.timelines_menu(ui));
                let text = format!("{}{}", self.transcribe_label(), if self.listening.is_some() { "" } else { "…" });
                if ui.add(egui::Button::new(text).shortcut_text(self.keymap.label("transcribe"))).on_hover_text("Captions made from what's said, in English").clicked() {
                    self.open_transcribe();
                }
                ui.separator();
                if ui.add(egui::Button::new("Split Clips at Playhead").shortcut_text(self.keymap.label("split"))).clicked() {
                    self.split_at(self.timeline_mon.playhead);
                }
                if ui.add(egui::Button::new("Join Clips").shortcut_text(self.keymap.label("join"))).on_hover_text("Take back cuts that change nothing (shown dashed): between the selected clips, or at the playhead").clicked() {
                    self.run_action("join", &ctx);
                }
                self.compound_menu(ui);
                for (id, text, tip) in [("trim_start", "Trim Start to Playhead", "Clips after it close up"), ("trim_end", "Trim End to Playhead", "Clips after it close up"), ("extend_edit", "Extend Edit to Playhead", "The nearest cut or clip end moves to the playhead; nothing else moves"), ("select_edit", "Select Nearest Edit Point", "Then the nudge keys and Extend Edit trim it. With the Trim tool one side alone moves what follows along"), ("edit_side", "Change Edit Point's Side", "Both sides, only the clip before it, only the clip after it"), ("clip_duration", "Change Clip Duration…", "Type how long the selected clips should last")] {
                    if ui.add(egui::Button::new(text).shortcut_text(self.keymap.label(id))).on_hover_text(tip).clicked() {
                        self.run_action(id, &ctx);
                    }
                }
                ui.separator();
                for (id, text) in [("add_transition", "Add Transition"), ("add_transition_video", "Add Video Transition Only"), ("add_transition_audio", "Add Audio Transition Only")] {
                    if ui.add(egui::Button::new(text).shortcut_text(self.keymap.label(id))).on_hover_text("At both ends of the selected clips, or at the edit nearest the playhead").clicked() {
                        self.run_action(id, &ctx);
                    }
                }
                ui.separator();
                let selected = !self.selection.is_empty();
                if ui.add_enabled(self.selection.len() > 1, egui::Button::new("Link Clips")).clicked() {
                    self.link_selected(true);
                }
                if ui.add_enabled(selected, egui::Button::new("Unlink Clips")).clicked() {
                    self.link_selected(false);
                }
                ui.separator();
                if ui.button("Add Video Track").clicked() {
                    self.add_track(Kind::Video);
                }
                if ui.button("Add Audio Track").clicked() {
                    self.add_track(Kind::Audio);
                }
                ui.separator();
                ui.checkbox(&mut self.prefs.snapping, format!("Snapping ({})", self.keymap.label("snapping")));
                ui.checkbox(&mut self.prefs.follow_selection, "Selection Follows Playhead").on_hover_text("Moving the playhead selects the clip under it");
                let mut ripple = self.timeline.ripple_markers;
                if ui.checkbox(&mut ripple, "Ripple Timeline Markers").on_hover_text("Markers move along when an edit moves the clips after it").changed() {
                    let before = self.timeline.clone();
                    self.timeline.ripple_markers = ripple;
                    self.commit(before);
                }
                ui.radio_value(&mut self.tool, Tool::Select, format!("Selection Mode ({})", self.keymap.label("select_tool")));
                ui.radio_value(&mut self.tool, Tool::Blade, format!("Blade Edit Mode ({})", self.keymap.label("blade_tool")));
                ui.radio_value(&mut self.tool, Tool::Trim, format!("Trim Edit Mode ({})", self.keymap.label("trim_tool")));
            });
            ui.menu_button("Mark", |ui| {
                let item = |ui: &mut egui::Ui, text: &str, keys: &str| ui.add(egui::Button::new(text).shortcut_text(keys)).clicked();
                if item(ui, "Mark In", &self.keymap.label("mark_in")) {
                    self.set_mark(false);
                }
                if item(ui, "Mark Out", &self.keymap.label("mark_out")) {
                    self.set_mark(true);
                }
                for (id, text) in [("mark_clip", "Mark Clip"), ("mark_selection", "Mark Selection"), ("goto_in", "Go to In"), ("goto_out", "Go to Out"), ("goto_time", "Go to Timecode…"), ("clear_in", "Clear In"), ("clear_out", "Clear Out"), ("clear_marks", "Clear In and Out")] {
                    if item(ui, text, &self.keymap.label(id)) {
                        self.run_action(id, &ctx);
                    }
                }
                ui.separator();
                for (id, text) in [("marker", "Add Marker"), ("marker_new", "Add Marker and Edit It…"), ("marker_edit", "Edit Marker…"), ("marker_delete", "Delete Marker"), ("prev_marker", "Previous Marker"), ("next_marker", "Next Marker")] {
                    if item(ui, text, &self.keymap.label(id)) {
                        self.run_action(id, &ctx);
                    }
                }
                if ui.add_enabled(!self.timeline.markers.is_empty(), egui::Button::new("Delete All Markers")).clicked() {
                    let before = self.timeline.clone();
                    self.timeline.markers.clear();
                    self.commit(before);
                }
                ui.add_enabled_ui(!self.timeline.markers.is_empty(), |ui| {
                    ui.menu_button("Markers", |ui| {
                        let fps = self.fps();
                        for i in 0..self.timeline.markers.len() {
                            let m = &self.timeline.markers[i];
                            let text = format!("{}   {}", fps.timecode(m.t), m.name);
                            if ui.button(text).on_hover_text("Go there (double-click a marker on the ruler to edit it)").clicked() {
                                let audio = self.audio.clone();
                                self.timeline_mon.seek(&audio, self.timeline.markers[i].t);
                            }
                        }
                    });
                });
                ui.separator();
                if item(ui, "Match Frame", &self.keymap.label("match_frame")) {
                    self.match_frame();
                }
                if item(ui, "Previous Edit", &self.keymap.label("prev_edit")) {
                    self.jump_edit(false);
                }
                if item(ui, "Next Edit", &self.keymap.label("next_edit")) {
                    self.jump_edit(true);
                }
                for (id, text) in [("prev_gap", "Previous Gap"), ("next_gap", "Next Gap")] {
                    if item(ui, text, &self.keymap.label(id)) {
                        self.run_action(id, &ctx);
                    }
                }
                if item(ui, "Previous Keyframe", &self.keymap.label("prev_key")) {
                    self.jump_key(false);
                }
                if item(ui, "Next Keyframe", &self.keymap.label("next_key")) {
                    self.jump_key(true);
                }
            });
            if self.page == Page::Color {
                ui.menu_button("Color", |ui| self.color_menu(ui));
            }
            ui.menu_button("Playback", |ui| {
                let audio = self.audio.clone();
                let km = self.keymap.clone();
                let (mon, program, fps) = self.active_monitor();
                let dur = program.duration();
                if ui.add(egui::Button::new(if mon.is_playing() { "Pause" } else { "Play" }).shortcut_text(km.label("play"))).clicked() {
                    mon.toggle(&audio, program, fps);
                }
                if ui.add(egui::Button::new("Go to Start").shortcut_text(km.label("start"))).clicked() {
                    mon.seek(&audio, 0);
                }
                if ui.add(egui::Button::new("Go to End").shortcut_text(km.label("end"))).clicked() {
                    mon.seek(&audio, dur);
                }
                if ui.add(egui::Button::new("Previous Frame").shortcut_text(km.label("prev_frame"))).clicked() {
                    mon.step(&audio, -1, fps);
                }
                if ui.add(egui::Button::new("Next Frame").shortcut_text(km.label("next_frame"))).clicked() {
                    mon.step(&audio, 1, fps);
                }
                ui.checkbox(&mut mon.looping, format!("Loop ({})", km.label("loop")));
                for (id, text) in [("play_around", "Play Around Playhead"), ("play_in_out", "Play In to Out")] {
                    if ui.add(egui::Button::new(text).shortcut_text(km.label(id))).clicked() {
                        self.run_action(id, &ctx);
                    }
                }
                ui.separator();
                ui.menu_button("Playback Resolution", |ui| widgets::resolutions(ui, &mut self.prefs.playback));
                if ui.button("Render Cache Settings…").clicked() {
                    self.open_settings(settings::Page::Playback);
                }
                if ui.button("Clear Render Cache").clicked() {
                    CACHE.clear();
                    self.renderer.kick();
                }
            });
            ui.menu_button("Workspace", |ui| {
                for (page, name) in PAGES {
                    if ui.add(egui::Button::new(name).selected(self.page == page).shortcut_text(self.keymap.label(&format!("page.{}", name.to_lowercase())))).clicked() {
                        self.page = page;
                    }
                }
                ui.separator();
                if ui.add(egui::Button::new("Full-Screen Viewer").shortcut_text(self.keymap.label("cinema"))).clicked() {
                    self.set_cinema(true, &ctx);
                }
                ui.checkbox(&mut self.prefs.safe_areas, "Safe Areas");
                ui.separator();
                if ui.button("Layout…").clicked() {
                    self.open_settings(settings::Page::General);
                }
                if ui.button("Keyboard Customization…").clicked() {
                    self.open_settings(settings::Page::Keyboard);
                }
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(RichText::new(&self.status).weak());
            });
        });
    }

    /// Panel toggles for this page on both sides, project name in the middle.
    fn header_ui(&mut self, ui: &mut egui::Ui) {
        use widgets::panel_toggle as toggle;
        let rect = ui.max_rect();
        let font = egui::FontId::proportional(14.0);
        let name = ui.painter().layout_no_wrap(self.project_name.clone(), font, Color32::from_gray(238));
        let (half, y) = (name.size().x / 2.0, rect.center().y);
        ui.painter().galley(rect.center() - name.size() / 2.0, name, Color32::WHITE);
        if self.edited() {
            ui.painter().vline(rect.center().x + half + 12.0, y - 7.0..=y + 7.0, egui::Stroke::new(1.0, Color32::from_gray(62)));
            ui.painter().text(egui::pos2(rect.center().x + half + 22.0, y), egui::Align2::LEFT_CENTER, "Edited", egui::FontId::proportional(12.5), Color32::from_gray(125));
        }
        ui.horizontal_centered(|ui| {
            let flip = |ui: &mut egui::Ui, icon: &str, label: &str, on: &mut bool| {
                if toggle(ui, icon, label, *on) {
                    *on = !*on;
                }
            };
            let p = &mut self.panels;
            match self.page {
                Page::Media => flip(ui, "storage", "Media Storage", &mut self.show_storage),
                Page::Edit | Page::Sound => {
                    flip(ui, "pool", "Media Pool", if self.page == Page::Edit { &mut self.show_pool } else { &mut p.sound_pool });
                    flip(ui, "fx", "Effects", &mut self.effects.on);
                    if self.page == Page::Edit {
                        flip(ui, "queue", "Index", &mut p.index);
                    }
                }
                Page::Compose => {
                    flip(ui, "pool", "Media Pool", &mut p.comp_pool);
                    flip(ui, "clips", "Clips", &mut p.comp_strip);
                    flip(ui, "nodes", "Nodes", &mut p.comp_nodes);
                }
                Page::Color => {
                    for (i, icon, name) in [(0, "gallery", "Gallery"), (1, "lut", "LUTs"), (2, "pool", "Media Pool")] {
                        if toggle(ui, icon, name, p.gallery == Some(i)) {
                            p.gallery = (p.gallery != Some(i)).then_some(i);
                        }
                    }
                    flip(ui, "clips", "Clips", &mut p.strip);
                }
                Page::Deliver => {
                    flip(ui, "render", "Render Settings", &mut p.render);
                    flip(ui, "clips", "Clips", &mut p.strip);
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let p = &mut self.panels;
                match self.page {
                    Page::Media => {
                        flip(ui, "tag", "Metadata", &mut self.show_metadata);
                        flip(ui, "sound", "Audio", &mut self.show_meters);
                    }
                    Page::Edit => {
                        flip(ui, "inspector", "Inspector", &mut self.show_inspector);
                        flip(ui, "tag", "Metadata", &mut p.metadata);
                        flip(ui, "mixer", "Mixer", &mut p.mixer[0]);
                        self.quick_export_ui(ui);
                    }
                    Page::Compose => {
                        flip(ui, "inspector", "Inspector", &mut p.comp_inspector);
                        flip(ui, "keys", "Keyframes", &mut self.show_keys);
                        flip(ui, "spline", "Spline", &mut self.show_spline);
                    }
                    Page::Color => {
                        flip(ui, "fx", "Effects", &mut p.color_fx);
                        flip(ui, "nodes", "Nodes", &mut p.color_nodes);
                        flip(ui, "timeline", "Timeline", &mut p.color_timeline);
                        self.quick_export_ui(ui);
                    }
                    Page::Sound => {
                        flip(ui, "inspector", "Inspector", &mut p.sound_inspector);
                        flip(ui, "sound", "Meters", &mut p.sound_meters);
                        flip(ui, "mixer", "Mixer", &mut p.mixer[1]);
                    }
                    Page::Deliver => flip(ui, "queue", "Render Queue", &mut p.queue),
                }
            });
        });
    }

    /// The bar along the bottom: the app's name, the pages, then the project manager and settings.
    fn pages_ui(&mut self, ui: &mut egui::Ui) {
        use egui::{Align2, FontId, Rect, Sense, pos2};
        let rect = ui.max_rect();
        let p = ui.painter().clone();
        manager::logo(&p, pos2(rect.left() + 46.0, rect.center().y), 6.0);
        p.text(pos2(rect.left() + 62.0, rect.center().y), Align2::LEFT_CENTER, "RustCut", FontId::proportional(13.0), Color32::from_gray(225));
        let w = 98.0f32.min((rect.width() - 460.0) / PAGES.len() as f32);
        let x0 = rect.center().x - w * PAGES.len() as f32 / 2.0;
        for (i, ((page, label), icon)) in PAGES.iter().zip(["pool", "timeline", "nodes", "colour", "sound", "render"]).enumerate() {
            let r = Rect::from_min_size(pos2(x0 + i as f32 * w, rect.top()), vec2(w, rect.height()));
            let resp = ui.interact(r, ui.scope_id().with(label), Sense::click());
            let on = self.page == *page;
            if on {
                p.rect_filled(r, 0.0, Color32::from_rgb(4, 4, 6));
            }
            let fade = widgets::hover_fade(ui, &resp, Color32::from_gray(130), Color32::from_gray(200));
            let c = if on { Color32::from_gray(240) } else { fade };
            widgets::paint_icon(&p, icon, pos2(r.center().x, r.top() + 16.0), 7.0, if on { ACCENT } else { c });
            p.text(pos2(r.center().x, r.bottom() - 11.0), Align2::CENTER_CENTER, *label, FontId::proportional(12.0), c);
            if resp.clicked() {
                self.page = *page;
            }
        }
        let ctx = ui.ctx().clone();
        // The line under the open page glides from the last one.
        let i = PAGES.iter().position(|(page, _)| *page == self.page).unwrap_or(0);
        let x = x0 + w * ctx.animate_value_with_time(ui.scope_id().with("page-line"), i as f32, ctx.global_style().animation_time);
        p.hline(x..=x + w, rect.bottom() - 1.0, egui::Stroke::new(2.0, ACCENT));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.add_space(8.0);
            if widgets::tool_button(ui, "⚙", self.settings_page.is_some(), "Settings (Ctrl+,)").clicked() {
                match self.settings_page {
                    Some(_) => self.settings_page = None,
                    None => self.open_settings(settings::Page::Project),
                }
            }
            ui.add_space(14.0);
            if widgets::tool_button(ui, "home", false, "Save and open the project manager").clicked() {
                self.close_project(&ctx);
            }
        });
    }

    fn dialog_ui(&mut self, ctx: &egui::Context) {
        let Some(mut dialog) = self.dialog.take() else { return };
        let mut done = false;
        let margin = if matches!(dialog, Dialog::Welcome | Dialog::News) { 30.0 } else { 16.0 };
        let modal = egui::Modal::new(egui::Id::unique("dialog")).frame(egui::Frame::new().inner_margin(margin)).show(ctx, |ui| {
            let back = ui.painter().add(egui::Shape::Noop); // the window itself, once its size is known
            ui.set_width(340.0);
            // On a button that was reached with Tab, Enter presses that one.
            let on_button = ui.memory(|m| m.focused().is_some()) && !ui.ctx().text_edit_focused();
            let enter = !on_button && ui.input(|i| i.key_pressed(Key::Enter));
            let buttons = |ui: &mut egui::Ui, ok: &str| -> (bool, bool) {
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let ok = ui.button(ok).clicked();
                        (ok, ui.button("Cancel").clicked())
                    })
                    .inner
                })
                .inner
            };
            match &mut dialog {
                Dialog::Welcome => {
                    ui.set_width(600.0);
                    ui.vertical_centered(|ui| {
                        let logo = ui.allocate_exact_size(vec2(60.0, 40.0), egui::Sense::hover()).0;
                        manager::logo(ui.painter(), logo.center(), 17.0);
                        ui.label(RichText::new("Welcome to RustCut").size(30.0).color(Color32::from_gray(245)));
                        ui.add_space(2.0);
                        ui.label(RichText::new("FFmpeg installs by itself. The others are up to you, now or later in the settings.").size(13.5).weak());
                    });
                    ui.add_space(12.0);
                    // All of it in sight, or scrolled in a small window.
                    let room = (ctx.content_rect().height() - 270.0).max(100.0);
                    egui::ScrollArea::vertical().max_height(room).show(ui, |ui| self.downloads_ui(ui));
                    ui.add_space(22.0);
                    ui.vertical_centered(|ui| done |= widgets::round_button(ui, "Start Editing", true).clicked());
                }
                Dialog::News => {
                    ui.set_width(600.0);
                    ui.vertical_centered(|ui| {
                        ui.label(RichText::new("New in RustCut").size(30.0).color(Color32::from_gray(245)));
                        ui.add_space(2.0);
                        ui.label(RichText::new("It needs a download. Get it now, or later in the settings.").size(13.5).weak());
                    });
                    self.enhance_item(ui);
                    if !crate::smart::SPEECH.installed() {
                        self.speech_item(ui);
                    }
                    ui.add_space(22.0);
                    ui.vertical_centered(|ui| done |= widgets::round_button(ui, "Start Editing", true).clicked());
                }
                Dialog::Transcribe(from) => done |= self.transcribe_ui(ui, from),
                Dialog::Update => {
                    ui.set_width(460.0);
                    ui.heading("Update available");
                    self.update_ui(ui);
                    if !matches!(*crate::update::STEP.lock().unwrap(), crate::update::Step::Loading(..) | crate::update::Step::Ready(..)) {
                        ui.with_layout(Layout::right_to_left(Align::Min), |ui| done |= ui.button("Not Now").on_hover_text("Settings ▸ General has it too").clicked());
                    }
                }
                Dialog::NewProject(name) => {
                    ui.heading("New Project");
                    ui.label("Project name");
                    ui.text_edit_singleline(name).request_focus();
                    let (ok, cancel) = buttons(ui, "Create");
                    if ok || enter {
                        let name = name.clone();
                        self.new_project(&name, ctx);
                        done = true;
                    }
                    done |= cancel;
                }
                Dialog::RenameProject { id, name } => {
                    ui.heading("Rename Project");
                    ui.text_edit_singleline(name).request_focus();
                    let (ok, cancel) = buttons(ui, "Rename");
                    if ok || enter {
                        match self.library.rename(id, name) {
                            Ok(_) => self.refresh_projects(ctx),
                            Err(e) => self.status = format!("Couldn't rename: {e}"),
                        }
                        done = true;
                    }
                    done |= cancel;
                }
                Dialog::DeleteProject { id, name } => {
                    ui.heading("Delete Project");
                    ui.label(format!("Delete \"{name}\"? This can't be undone. Media files on disk are not touched."));
                    let (ok, cancel) = buttons(ui, "Delete");
                    if ok {
                        if let Err(e) = self.library.delete(id) {
                            self.status = format!("Couldn't delete: {e}");
                        }
                        self.manager.selected = None;
                        self.refresh_projects(ctx);
                        done = true;
                    }
                    done |= cancel;
                }
                Dialog::DeleteTimeline(i) => {
                    ui.heading("Delete Timeline");
                    ui.label(format!("Delete \"{}\"? This can't be undone. The clips stay in the media pool.", self.timelines.get(*i).map_or("", |t| &t.name)));
                    let (ok, cancel) = buttons(ui, "Delete");
                    if ok || enter {
                        self.delete_timeline(*i);
                    }
                    done = ok || enter || cancel;
                }
                Dialog::RenameBin { index, name } => {
                    ui.heading("Rename Bin");
                    ui.text_edit_singleline(name).request_focus();
                    let (ok, cancel) = buttons(ui, "Rename");
                    if (ok || enter) && !name.trim().is_empty() {
                        self.bins[*index] = name.trim().to_owned();
                        done = true;
                    }
                    done |= cancel;
                }
                Dialog::SmartBin { index, bin } => {
                    ui.set_width(480.0);
                    ui.heading("Smart Bin");
                    widgets::smart_bin_ui(ui, bin);
                    let (ok, cancel) = buttons(ui, "OK");
                    if (ok || enter) && !bin.name.trim().is_empty() {
                        let i = index.filter(|&i| i < self.smart_bins.len()).unwrap_or_else(|| {
                            self.smart_bins.push(Default::default());
                            self.smart_bins.len() - 1
                        });
                        self.smart_bins[i] = bin.clone();
                        self.smart_bin = Some(i);
                        done = true;
                    }
                    done |= cancel;
                }
                Dialog::EditMarker { index, m: new } => {
                    let fps = self.fps();
                    ui.heading("Marker");
                    settings::row(ui, "Name", "", |ui| ui.text_edit_singleline(&mut new.name));
                    settings::row(ui, "Note", "", |ui| ui.text_edit_multiline(&mut new.note));
                    settings::row(ui, "Color", "", |ui| edit::color_picker(ui, &mut new.color));
                    settings::row(ui, "Duration", "How long a stretch it marks, in frames. Alt+drag a marker on the ruler does it too", |ui| {
                        let mut frames = fps.frame_of(new.len);
                        if ui.add(egui::DragValue::new(&mut frames).range(0..=i64::MAX).suffix(" fr")).changed() {
                            new.len = fps.time_of(frames);
                        }
                        ui.weak(fps.timecode(new.len));
                    });
                    let (ok, cancel) = buttons(ui, "OK");
                    if ok && *index < self.timeline.markers.len() {
                        let before = self.timeline.clone();
                        self.timeline.markers[*index] = crate::timeline::Marker { name: new.name.trim().to_owned(), ..new.clone() };
                        self.commit(before);
                        done = true;
                    }
                    if ui.button("Delete Marker").clicked() && *index < self.timeline.markers.len() {
                        let before = self.timeline.clone();
                        self.timeline.markers.remove(*index);
                        self.commit(before);
                        done = true;
                    }
                    done |= cancel;
                }
                Dialog::NameTimeline { index, name, media, format } => {
                    let (head, press) = match (*index, format.is_some()) {
                        (None, _) => ("New Timeline", "Create"),
                        (_, true) => ("Timeline Settings", "OK"),
                        _ => ("Rename Timeline", "Rename"),
                    };
                    ui.heading(head);
                    // The numbers below it can be typed too.
                    let ask = |ui: &mut egui::Ui, name: &mut String| {
                        let field = ui.text_edit_singleline(name);
                        if ui.memory(|m| m.focused().is_none()) {
                            field.request_focus();
                        }
                    };
                    if let Some(f) = format {
                        ui.set_width(480.0);
                        settings::row(ui, "Name", "", |ui| ask(ui, name));
                        let first = match (*index, &media[..]) {
                            (Some(i), _) if i < self.timelines.len() => self.first_picture(self.content(i)),
                            (_, [m, ..]) => self.media.get(*m).map(|m| m.info.clone()).filter(|i| i.has_video()),
                            _ => self.first_picture(&Timeline::default()),
                        };
                        settings::format_rows(ui, &mut f.0, &mut f.1, first.as_ref(), &mut self.custom_format);
                    } else {
                        ask(ui, name);
                    }
                    let (ok, cancel) = buttons(ui, press);
                    let n = name.trim().to_owned();
                    if (ok || enter) && !n.is_empty() {
                        match *index {
                            Some(i) if i < self.timelines.len() => {
                                let free = !self.timelines.iter().enumerate().any(|(j, t)| j != i && t.name.eq_ignore_ascii_case(&n));
                                self.timelines[i].name = if free { n } else { self.unique_timeline_name(&n) };
                                if let Some(f) = *format {
                                    self.set_format(i, f);
                                }
                                self.refresh_nests(); // its clips go by that name
                            }
                            Some(_) => {}
                            None => {
                                self.new_timeline(&n);
                                if let Some(f) = *format {
                                    (self.timeline.format, self.timeline.fill) = f;
                                }
                                media.iter().for_each(|&i| self.append_clip(i));
                                self.undo.clear(); // it starts with them
                                self.selection.clear();
                            }
                        }
                        done = true;
                    }
                    done |= cancel;
                }
                Dialog::RemoveMedia(which) => {
                    let uses: usize = which.iter().map(|&i| self.uses(i)).sum();
                    ui.heading("Remove from Media Pool");
                    ui.label(match which[..] {
                        [i] => format!("Remove \"{}\" from the media pool?", self.media.get(i).map_or("", |m| &m.name)),
                        _ => format!("Remove {} clips from the media pool?", which.len()),
                    });
                    if uses > 0 {
                        ui.label(RichText::new(format!("{uses} timeline clip(s) use it and will be removed too.")).color(ACCENT));
                    }
                    ui.weak("Files on disk are not touched. This can't be undone.");
                    let (ok, cancel) = buttons(ui, "Remove");
                    if ok || enter {
                        // From the last one back, so the rest keep their places.
                        which.sort_unstable();
                        which.retain(|&i| i < self.media.len());
                        for &i in which.iter().rev() {
                            self.remove_media(i);
                        }
                        done = true;
                    }
                    done |= cancel;
                }
                Dialog::Normalize(refs) => {
                    ui.heading("Normalize Audio Levels");
                    self.prefs.normalize.ui(ui, refs.len());
                    let (ok, cancel) = buttons(ui, "Normalize");
                    if ok || enter {
                        let how = self.prefs.normalize;
                        self.normalize_audio(refs, how, ctx);
                        done = true;
                    }
                    done |= cancel;
                }
                Dialog::Silence(refs) => {
                    ui.heading("Remove Silence");
                    self.silence_ui(ui, refs);
                    let (ok, cancel) = buttons(ui, "Remove");
                    if ok || enter {
                        self.remove_silence(refs);
                        done = true;
                    }
                    done |= cancel;
                }
                Dialog::PasteAttributes => {
                    ui.heading("Paste Attributes");
                    self.attributes_ui(ui);
                    let (ok, cancel) = buttons(ui, "Paste");
                    if ok || enter {
                        self.paste_attributes(self.prefs.paste);
                        done = true;
                    }
                    done |= cancel;
                }
                Dialog::ClipDuration(text) => {
                    ui.heading("Change Clip Duration");
                    let good = self.duration_ui(ui, text);
                    let (ok, cancel) = buttons(ui, "Change");
                    if (ok || enter) && good {
                        self.change_duration(text);
                        done = true;
                    }
                    done |= cancel;
                }
                Dialog::Duck(refs, over, seen) => {
                    ui.heading("Duck Under Other Sound");
                    self.duck_ui(ui, refs, over, seen);
                    let (ok, cancel) = buttons(ui, "Duck");
                    if ok || enter {
                        self.duck(refs, *over, ctx);
                        done = true;
                    }
                    done |= cancel;
                }
                Dialog::Backups { id, list } => {
                    let name = self.library.load(id).map(|p| p.name).unwrap_or_default();
                    ui.heading("Project Backups");
                    ui.weak(if list.is_empty() { "None yet: a copy is made every 10 minutes while the project changes." } else { "A backup opens as a project of its own; the present one stays as it is." });
                    ui.add_space(6.0);
                    egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                        for (label, path) in list {
                            settings::row(ui, "", "", |ui| {
                                if ui.button("Open").clicked() {
                                    let new = self.library.import(path).and_then(|new| self.library.rename(&new, &format!("{name} Backup")).map(|_| new));
                                    match new {
                                        Ok(new) => self.open_project(&new, ctx),
                                        Err(e) => self.status = format!("Couldn't open the backup: {e}"),
                                    }
                                    done = true;
                                }
                                ui.label(label.as_str());
                            });
                        }
                    });
                    done |= ui.button("Close").clicked();
                }
                Dialog::Unsaved => {
                    ui.heading("The project isn't saved");
                    ui.label(self.status.as_str());
                    ui.label("Closing now loses the changes since the last save.");
                    let (ok, cancel) = buttons(ui, "Close Without Saving");
                    if ok {
                        self.leave = true;
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                    done = ok || cancel;
                }
                Dialog::RelinkDeeper { dir, missing } => {
                    ui.heading("Relink Clips");
                    ui.label(format!("{} not in \"{}\". Search every folder inside it?", if missing.len() == 1 { "One file is".into() } else { format!("{} files are", missing.len()) }, dir.display()));
                    let (ok, cancel) = buttons(ui, "Search");
                    if ok || enter {
                        self.status = "Searching…".into();
                        let (dir, missing, tx, ctx) = (dir.clone(), missing.clone(), self.tx.clone(), ctx.clone());
                        std::thread::spawn(move || {
                            let found = media::find_files(&dir, &missing, true);
                            let left = missing.len() - found.len().min(missing.len());
                            let _ = tx.send(Msg::Relinked(found, left));
                            ctx.request_repaint();
                        });
                        done = true;
                    }
                    done |= cancel;
                }
            }
            let (rect, r) = (ui.min_rect().expand(margin), 8.0 + margin);
            let shadow = ui.visuals().popup_shadow.as_shape(rect, r).into();
            ui.painter().set(back, egui::Shape::Vec(vec![shadow, widgets::squircle(rect, r, widgets::PANEL, egui::Stroke::new(1.0, Color32::from_gray(62)))]));
        });
        if done {
            // The page underneath, drawn next, would take the same Enter: the project manager opens a project with it.
            ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Enter));
        } else if !modal.should_close() || matches!((&dialog, &*crate::update::STEP.lock().unwrap()), (Dialog::Update, crate::update::Step::Loading(..) | crate::update::Step::Ready(..))) {
            self.dialog = Some(dialog);
        }
    }
}

impl eframe::App for App {
    /// Also runs while the window is minimized, when `ui` doesn't: an AI app may be working in it.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.handle_messages(ctx);
        self.keep_queue(); // a minimized window gets no `ui`
        if self.prefs.live_save {
            self.live_save(ctx);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.handle_messages(&ctx);
        self.keep_queue();
        if let Some((i, at)) = self.go_to.take() {
            self.switch_timeline(i);
            if let Some(t) = at {
                self.timeline_mon.jump(t);
            }
        }
        if ctx.input(|i| i.viewport().close_requested()) && self.edited() && !self.leave && !self.save_project() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.dialog = Some(Dialog::Unsaved);
        }
        self.update_step(&ctx);
        self.dialog_ui(&ctx);
        self.settings_ui(&ctx);
        self.store_prefs(&ctx);
        // Auto-save a changed project now and then (Settings ▸ General).
        // Setting both marks picks In/Out Range on the Deliver page, clearing one the whole timeline.
        let marks = (self.current_tl, self.timeline.mark_in, self.timeline.mark_out);
        if self.marks_seen != marks {
            self.marks_seen = marks;
            self.render_range = marks.1.is_some() && marks.2.is_some();
        }
        if self.prefs.live_save {
            self.live_save(&ctx);
        }
        let every = if self.prefs.live_save { 0 } else { self.prefs.autosave_min as u64 * 60 };
        if self.open.is_some() && every > 0 && self.autosaved.elapsed().as_secs() >= every {
            self.autosaved = std::time::Instant::now();
            if self.edited() && self.render.is_none() {
                if self.save_project() {
                    self.status = format!("Auto-saved {}", self.project_name);
                }
            }
        }
        if every > 0 {
            ctx.request_repaint_after(std::time::Duration::from_secs(every));
        }
        self.timeline_mon.canvas = self.timeline.format.map(|f| [f.width, f.height]);
        self.show_scenes(&ctx);
        self.show_listening(&ctx);

        // A page's panels keep their share of the window when its size changes.
        // shortcut: this forgets widths dragged by hand; scale each panel if people miss them.
        let size = ctx.content_rect().size();
        let full = self.cinema || ctx.input(|i| i.viewport().fullscreen == Some(true));
        if !full && (size - self.window_size).length() > 1.0 {
            self.window_size = size;
            ctx.memory_mut(|m| m.data.remove_by_type::<egui::containers::panel::PanelState>());
        }

        if self.open.is_none() {
            self.manager_ui(ui);
            return;
        }
        if self.dialog.is_none() {
            self.handle_keys(&ctx);
        }
        let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).filter(|p| !p.as_os_str().is_empty()).collect());
        // On the Edit page the timeline takes files let go over it; the pool gets the rest (below).
        // Several files may arrive one frame apart: wait for the last, so they're laid out together.
        if dropped.is_empty() {
            self.file_drop = std::mem::take(&mut self.file_wait);
        }
        self.file_wait.extend(dropped);
        let over = !self.file_wait.is_empty() || !self.file_drop.is_empty() || ctx.input(|i| !i.raw.hovered_files.is_empty());
        self.file_drag = over.then(|| file_pointer(&ctx)).flatten();
        if over {
            ctx.request_repaint(); // Windows doesn't report the pointer moving during such a drag
        }

        // Monitors on screen run; only the active one may play (they share the audio output).
        let audio = self.audio.clone();
        if self.source_active() {
            self.timeline_mon.pause(&audio);
        } else {
            self.source_mon.pause(&audio);
        }
        for mon in [&mut self.timeline_mon, &mut self.source_mon, &mut self.node_mon] {
            (mon.safe, mon.keep_up) = (self.prefs.safe_areas, self.prefs.keep_up);
            if std::mem::replace(&mut mon.small, self.prefs.playback) != self.prefs.playback {
                CACHE.clear(); // its frames have the other size
            }
        }
        self.source_mon.offline = self.source.as_ref().is_some_and(|p| self.media.iter().any(|m| m.offline && &m.path == p));
        self.timeline_mon.offline = self.offline_shown();
        let editing = self.look_before.is_some();
        (self.timeline_mon.quick, self.node_mon.quick) = (editing, editing);
        if matches!(self.page, Page::Media | Page::Edit) {
            let p = self.source_program();
            self.source_mon.tick(&ctx, &audio, p);
        }
        if self.page == Page::Compose {
            // The left viewer shows the node being looked at, at the main viewer's time.
            self.node_mon.canvas = self.timeline_mon.canvas;
            let p = self.node_program();
            // At 0 without a node, so going back to nothing never sounds like a scrub.
            self.node_mon.jump(if self.comp_view.is_some() { self.timeline_mon.playhead } else { 0 });
            self.node_mon.tick(&ctx, &audio, p);
        }
        self.look_at_input(&ctx);
        if self.page != Page::Media {
            let p = self.timeline_program();
            // The background renderer fills the cache whenever the timeline isn't playing.
            let output = if self.right_node().is_some() || self.zoom_clip().is_some() { self.output_program().video } else { p.video.clone() };
            self.renderer.set(output, self.prefs.playback, self.prefs.cache.mode != cache::Mode::Off && !self.timeline_mon.is_playing() && !editing);
            crate::clean::want(crate::clean::wants(&p.audio, self.timeline_mon.playhead), &ctx);
            self.timeline_mon.tick(&ctx, &audio, p);
        }
        let at = self.timeline_mon.playhead;
        if self.edit_point().is_none() {
            self.edit_point = None;
        }
        if self.prefs.follow_selection && self.edit_point.is_none() && matches!(self.page, Page::Edit | Page::Sound) && self.followed != at && matches!(self.drag, None | Some(edit::Drag::Scrub { .. })) {
            self.followed = at;
            let under = self.timeline.clip_at(at);
            if !under.is_some_and(|r| self.selection.contains(&r)) {
                self.selection = under.into_iter().collect();
                self.timeline.solo.0 = false;
            }
        }
        let timeline = &self.timeline;
        // Undo and edits can remove clips; locking a track lets go of what's picked on it.
        let clip = |r: ClipRef| timeline.get(r).filter(|_| !timeline.tracks(r.kind)[r.track].locked);
        self.selection.retain(|&r| clip(r).is_some());
        let there = |(r, end): &effects::CutRef| clip(*r).is_some_and(|c| if *end { c.trans_out.is_some() } else { c.trans_in.is_some() });
        self.cut_sel = self.cut_sel.filter(there);
        if self.selection.is_empty() && self.drag.is_none() {
            self.timeline.solo.0 = false;
        }
        if self.page != Page::Color {
            self.desk.picked.clear(); // clips can move while it's out of sight
        }
        audio.set_gain(if self.muted { 0.0 } else { self.volume * self.volume }); // squared: even to the ear
        let levels = audio.levels();
        for (m, l) in self.meters.iter_mut().zip(levels) {
            *m = l.max(*m * 0.85); // fast attack, smooth fall
        }
        if self.meters.iter().any(|&m| m > 0.001) {
            ctx.request_repaint();
        }
        for mon in [&mut self.timeline_mon, &mut self.source_mon] {
            if let Some(e) = mon.error.take() {
                self.status = e;
                // Perhaps a file went away.
                for m in self.media.iter_mut().filter(|m| !is_made(&m.path)) {
                    m.offline |= !m.path.exists(); // `look_for_missing` notices when it's back
                }
            }
        }

        let bar = egui::Frame::new().fill(widgets::BAR).inner_margin(egui::Margin::symmetric(8, 0));
        if !self.cinema {
            egui::Panel::top("menu").exact_size(26.0).frame(bar).show(ui, |ui| self.menu_ui(ui));
            egui::Panel::top("header").exact_size(36.0).frame(bar).show(ui, |ui| self.header_ui(ui));
            egui::Panel::bottom("pages").exact_size(46.0).frame(bar).show(ui, |ui| self.pages_ui(ui));
        }
        // A page fades in when it's opened.
        for (page, label) in PAGES {
            let shown = ctx.animate_bool(ui.scope_id().with(("page-fade", label)), page == self.page);
            if page == self.page {
                ui.set_opacity(0.3 + 0.7 * shown);
            }
        }
        match self.page {
            _ if self.cinema => self.cinema_ui(ui),
            Page::Media => self.media_page(ui),
            Page::Edit => self.edit_page(ui),
            Page::Compose => self.compose_page(ui),
            Page::Color => self.color_page(ui),
            Page::Sound => self.sound_page(ui),
            Page::Deliver => self.deliver_page(ui),
        }
        let rest = std::mem::take(&mut self.file_drop);
        self.import(rest, Then::Pool);
        if self.look_before.is_some() {
            self.timeline_mon.quick = true;
            self.timeline_mon.refresh(self.timeline_program());
            if self.page == Page::Compose {
                self.node_mon.quick = true;
                self.node_mon.refresh(self.node_program());
            }
            ctx.request_repaint(); // letting go asks for the full picture in the next frame
        }
        // A look edit (slider drag, handle drag, node move) becomes one undo step when the pointer is let go.
        if self.look_before.is_some() && !ctx.input(|i| i.pointer.any_down()) {
            let before = self.look_before.take().unwrap();
            self.commit(before);
        }
    }

    fn on_exit(&mut self) {
        if let Some(job) = &self.track_job {
            job.stop.store(true, Ordering::Relaxed);
        }
        crate::ff::CANCEL.store(true, Ordering::Relaxed);
        crate::update::CANCEL.store(true, Ordering::Relaxed);
        crate::smart::CANCEL.store(true, Ordering::Relaxed);
        crate::nvafx::CANCEL.store(true, Ordering::Relaxed);
        let models = crate::smart::KITS.iter().any(|k| matches!(*k.download().lock().unwrap(), Some(Ok(_))));
        if models || matches!(*crate::nvafx::STEP.lock().unwrap(), crate::nvafx::Step::Loading(_)) || matches!(*crate::ff::STEP.lock().unwrap(), crate::ff::Step::Loading(_)) || matches!(*crate::update::STEP.lock().unwrap(), crate::update::Step::Loading(..)) {
            std::thread::sleep(std::time::Duration::from_millis(300)); // for its downloader to stop
        }
        if let Some((.., stop)) = &self.render {
            stop.store(true, Ordering::Relaxed);
            // Let it remove its half-written file.
            let end = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while let Ok(m) = self.rx.recv_timeout(end.saturating_duration_since(std::time::Instant::now())) {
                if matches!(m, Msg::Rendered(_)) {
                    break;
                }
            }
        }
        self.keep_queue();
        if self.open.is_some() {
            self.save_project(); // never lose work on close
        }
    }
}

fn all_exts() -> Vec<&'static str> {
    [VIDEO_EXTS, AUDIO_EXTS, IMAGE_EXTS].concat()
}

/// Peaks per second in `App::waves`.
pub const WAVE_RATE: i64 = 100;

/// Read a file's waveform on a thread, unless that was done: it's empty until it's there.
fn read_wave(waves: &mut HashMap<PathBuf, Arc<Vec<u8>>>, tx: &Sender<Msg>, path: &Path, ctx: &egui::Context) {
    if waves.contains_key(path) {
        return;
    }
    waves.insert(path.into(), Default::default());
    let (path, tx, ctx) = (path.to_path_buf(), tx.clone(), ctx.clone());
    std::thread::spawn(move || {
        let mut w = peaks(&path);
        if w.is_empty() {
            w.push(0); // unreadable or no sound: empty means it's still being read
        }
        let _ = tx.send(Msg::Wave(path, w));
        ctx.request_repaint();
    });
}

/// The loudest sample of each 1/WAVE_RATE s of a file's sound, scaled to 0..255.
pub fn peaks(path: &std::path::Path) -> Vec<u8> {
    let Ok(mut d) = crate::decode::Decoder::open(path, None, crate::decode::VideoOut::Off, true) else { return Vec::new() };
    let per = (crate::mf::RATE / WAVE_RATE) as usize; // PCM frames per peak
    let (mut out, mut peak, mut n) = (Vec::new(), 0i32, 0usize);
    let len = d.info.duration;
    while let Ok(Some(s)) = d.read(crate::decode::AUDIO) {
        let Ok(mut pcm) = s.pcm() else { continue };
        // Where it's heard: sound may start late, before the file's start (that isn't heard) or have holes.
        let off = s.time.min(len) * crate::mf::RATE / crate::timeline::SEC - (out.len() * per + n) as i64;
        if off > crate::mf::RATE / 100 {
            pcm.splice(0..0, std::iter::repeat_n(0, off as usize * 4));
        } else if off < 0 && out.is_empty() && n == 0 {
            pcm.drain(..(-off as usize * 4).min(pcm.len()));
        }
        for f in pcm.chunks_exact(4) {
            let l = i16::from_le_bytes([f[0], f[1]]) as i32;
            let r = i16::from_le_bytes([f[2], f[3]]) as i32;
            peak = peak.max(l.abs()).max(r.abs());
            n += 1;
            if n == per {
                out.push((peak * 255 / 32768) as u8);
                (peak, n) = (0, 0);
            }
        }
    }
    out
}

fn spawn_prober(tx: Sender<Msg>, ctx: egui::Context) -> Sender<(PathBuf, Option<i64>)> {
    let (req, rx) = channel::<(PathBuf, Option<i64>)>();
    std::thread::spawn(move || {
        let gpu = mf::init_thread().ok().and_then(|_| Gpu::new().ok());
        for (path, poster) in rx {
            let mut result = probe(&path, gpu.as_ref()).map_err(|e| e.message());
            if let (Ok((_, thumb @ Some(_))), Some(f)) = (&mut result, poster.and_then(|t| skim::frame_at(&path, gpu.as_ref(), t))) {
                *thumb = Some(f);
            }
            if tx.send(Msg::Probed(path, result)).is_err() {
                return;
            }
            ctx.request_repaint();
        }
    });
    req
}

fn probe(path: &Path, gpu: Option<&Gpu>) -> windows::core::Result<(Info, Option<Frame>)> {
    let mut d = Decoder::open(path, gpu, VideoOut::Rgb { max_width: 320 }, false)?;
    if d.info.duration > 2 * SEC {
        d.seek(SEC)?; // skip black lead-ins
    }
    let thumb = match d.read(VIDEO)? {
        Some(s) => Some(Frame { width: d.width as usize, height: d.height as usize, rgba: d.to_rgba(&s)?, on_gpu: false }),
        None => None,
    };
    Ok((d.info.clone(), thumb))
}

/// Where the mouse is in the main window. egui isn't told while files are dragged in from Windows, so ask.
fn file_pointer(ctx: &egui::Context) -> Option<egui::Pos2> {
    let Some(inner) = ctx.input(|i| i.viewport().inner_rect) else { return ctx.pointer_latest_pos() };
    let mut p = windows::Win32::Foundation::POINT::default();
    unsafe { windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut p).ok()? };
    Some(egui::pos2(p.x as f32, p.y as f32) / ctx.pixels_per_point() - inner.min.to_vec2())
}

#[cfg(test)]
mod tests {
    use eframe::egui::{self, vec2};

    mod compose;

    #[test]
    fn three_point_edits() {
        use super::three_point;
        let (len, dur) = (500, 1000);
        // No marks: the whole default length at the playhead.
        assert_eq!(three_point((None, None), (None, None), 70, len, dur), (0, 500, 70));
        // Source in/out at the timeline In.
        assert_eq!(three_point((Some(100), Some(300)), (Some(40), None), 70, len, dur), (100, 300, 40));
        // Timeline In and Out set the length from the source In.
        assert_eq!(three_point((Some(100), None), (Some(40), Some(90)), 70, len, dur), (100, 150, 40));
        // ...or end at the source Out (back-timed in the source).
        assert_eq!(three_point((None, Some(300)), (Some(40), Some(90)), 70, len, dur), (250, 300, 40));
        // Timeline Out only: the edit ends there.
        assert_eq!(three_point((Some(100), Some(300)), (None, Some(900)), 70, len, dur), (100, 300, 700));
        // Never past the source's end or before the timeline's start.
        assert_eq!(three_point((Some(900), None), (Some(0), Some(400)), 70, len, dur), (900, 1000, 0));
        assert_eq!(three_point((Some(0), Some(300)), (None, Some(100)), 70, len, dur), (0, 300, 0));
    }

    #[test]
    fn peaks_follow_the_sound() {
        let dir = std::env::temp_dir().join("rustcut-test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("peaks.mp4");
        crate::export::tests::make_clip(&path, 2);
        let w = super::peaks(&path);
        assert!((w.len() as i64 - 2 * super::WAVE_RATE).abs() <= 5, "{} peaks for 2 s", w.len());
        assert!(w[w.len() / 2] > 40, "the test tone is loud: {}", w[w.len() / 2]);
    }

    /// The whole app without a window: draws frames and feeds it pointer and key events.
    #[test]
    fn animations_glide_and_can_be_switched_off() {
        let library = std::env::temp_dir().join("rustcut-test-lib-motion");
        let mut r = Rig::new(&library);
        r.app.page = super::Page::Edit;
        r.step(vec![]);
        r.app.show_timeline_at(300.0, 4.0);
        r.step(vec![]);
        assert!(r.app.pps > 40.0 && r.app.pps < 300.0 && r.app.scroll > 0.0 && r.app.scroll < 4.0, "on its way: {} {}", r.app.pps, r.app.scroll);
        for _ in 0..40 {
            r.step(vec![]);
        }
        assert_eq!((r.app.pps, r.app.scroll, r.app.tl_glide), (300.0, 4.0, None));
        r.app.prefs.animations = false;
        r.step(vec![]);
        r.app.show_timeline_at(100.0, 1.0);
        assert_eq!((r.app.pps, r.app.scroll, r.app.tl_glide), (100.0, 1.0, None));
        assert_eq!(r.ctx.global_style().animation_time, 0.0);
        assert!(!super::settings::Prefs::load(&library).animations, "the choice is kept");
        drop(r); // it keeps its project locked
        std::fs::remove_dir_all(library).unwrap();
    }

    /// How long the window takes to draw itself while a moved clip plays: `cargo test --release playing_window_speed -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn playing_window_speed() {
        use crate::timeline::{ClipRef, Kind};
        let path = crate::ff::tests::make("play-hd60s.mp4", &["-f", "lavfi", "-i", "mandelbrot=size=1920x1080:rate=60", "-f", "lavfi", "-i", "sine=440", "-vf", "noise=alls=8:allf=t", "-t", "5", "-c:v", "libx264", "-preset", "veryfast", "-crf", "20", "-pix_fmt", "yuv420p", "-c:a", "aac"]).unwrap();
        let mut r = Rig::new(&std::env::temp_dir().join("rustcut-test-lib-window"));
        r.app.import(vec![path], super::Then::Append);
        r.app.page = super::Page::Edit;
        while r.app.timeline_mon.frame.is_none() {
            r.step(vec![]);
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        // Thirty clips, as in a project that's under way.
        for i in 1..30 {
            r.app.split_at(i * crate::timeline::SEC / 6);
        }
        let clips: Vec<i64> = r.app.timeline.video[0].clips.iter().map(|c| c.start).collect();
        for start in clips {
            let clip = ClipRef { kind: Kind::Video, track: 0, start };
            let mut c = crate::comp::Comp::new();
            let id = c.inspector();
            c.node_mut(id).unwrap().op = crate::comp::Op::Inspector(crate::comp::ClipFx { xform: crate::comp::Xform { size: 1.1, ..Default::default() }, ..Default::default() });
            r.app.set_comp(clip, c);
        }
        for (name, page) in [("Edit", super::Page::Edit), ("Color", super::Page::Color), ("Compose", super::Page::Compose)] {
            r.app.page = page;
            for _ in 0..5 {
                r.step(vec![]);
            }
            r.app.timeline_mon.jump(0);
            crate::cache::CACHE.clear();
            let (p, fps) = (r.app.timeline_program(), r.app.fps());
            r.app.timeline_mon.play(&r.app.audio, p, fps);
            let (from, mut took, first) = (std::time::Instant::now(), Vec::new(), r.app.timeline_mon.frame_no);
            while from.elapsed().as_secs_f64() < 3.0 {
                let one = std::time::Instant::now();
                r.step(vec![]);
                took.push(one.elapsed().as_secs_f64() * 1000.0);
                std::thread::sleep(std::time::Duration::from_millis(3));
            }
            assert!(r.app.timeline_mon.is_playing());
            took.sort_by(f64::total_cmp);
            println!("{name}: drawn in {:.1} ms, 95% under {:.1}, worst {:.1}; {:.0} pictures a second", took[took.len() / 2], took[took.len() * 95 / 100], took[took.len() - 1], (r.app.timeline_mon.frame_no - first) as f64 / 3.0);
            r.app.timeline_mon.pause(&r.app.audio);
        }
    }

    /// How long an edit takes to show while a control is dragged (run with --release --ignored --nocapture).
    #[test]
    #[ignore]
    fn look_edit_speed() {
        use crate::comp::{Comp, Op};
        use crate::timeline::{ClipRef, Format, Kind, SEC};
        let path = crate::ff::tests::make("look-hd.mp4", &["-f", "lavfi", "-i", "testsrc2=size=1920x1080:rate=30:duration=8", "-c:v", "libx264", "-preset", "veryfast", "-b:v", "20M", "-pix_fmt", "yuv420p"]).unwrap();
        let mut r = Rig::new(&std::env::temp_dir().join("rustcut-test-lib-look"));
        r.app.import(vec![path], super::Then::Append);
        r.app.page = super::Page::Color;
        while r.app.timeline_mon.frame.is_none() {
            r.step(vec![]);
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let clip = ClipRef { kind: Kind::Video, track: 0, start: 0 };
        let vertical = Some(Format { width: 1080, height: 1920, fps: (30, 1) });
        let grade = |i: usize| crate::grade::Grade { saturation: 1.0 + i as f32 / 100.0, contrast: 1.1, ..Default::default() };
        let comp = |op: fn(f32) -> Op, i: usize| {
            let mut c = Comp::new();
            c.add_effect(op(i as f32 / 100.0));
            c
        };
        let shift = |v: f32| Op::Transform(crate::comp::Xform { center: [0.5 + v, 0.5], size: 1.1, ..Default::default() });
        type Edit<'a> = &'a dyn Fn(&mut super::App, usize);
        let cases: [(&str, super::Page, Option<Format>, Edit); 6] = [
            ("Color: saturation", super::Page::Color, None, &|a, i| a.set_grade(clip, grade(i))),
            ("Color: with a title over it", super::Page::Color, vertical, &|a, i| a.set_grade(clip, grade(i))),
            ("Compose: transform", super::Page::Compose, None, &|a, i| a.set_comp(clip, comp(shift, i))),
            ("Compose: with a title over it", super::Page::Compose, vertical, &|a, i| a.set_comp(clip, comp(shift, i))),
            ("Compose: blur", super::Page::Compose, None, &|a, i| a.set_comp(clip, comp(|v| Op::Blur { size: [10.0 + v * 50.0; 2], lock: true }, i))),
            ("Compose: camera shake", super::Page::Compose, None, &|a, i| a.set_comp(clip, comp(|v| Op::Fx(crate::fx::Fx { v: vec![0.02 + v / 100.0, 5.0, 0.6], ..crate::fx::Fx::named("Camera Shake") }), i))),
        ];
        let press = |down| egui::Event::PointerButton { pos: egui::pos2(900.0, 13.0), button: egui::PointerButton::Primary, pressed: down, modifiers: Default::default() };
        for (name, page, format, edit) in cases {
            crate::cache::CACHE.clear();
            (r.app.page, r.app.timeline.format) = (page, format);
            // A title on a second track: the picture is made of layers.
            r.app.timeline.video.truncate(1);
            if format.is_some() {
                let i = super::effects::library().iter().position(|i| i.name == "Lower Third").unwrap();
                r.app.drop_effect(i, None, Some((Kind::Video, 1)), 0);
                assert!(r.app.timeline.video.len() > 1 && r.app.timeline.duration() > 3 * SEC, "{}", r.app.status);
            }
            (r.app.timeline.video[0].clips[0].comp, r.app.timeline.video[0].clips[0].grade) = (None, None);
            r.app.timeline_mon.jump(3 * SEC);
            for _ in 0..80 {
                r.step(vec![]);
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            r.step(vec![egui::Event::PointerMoved(egui::pos2(900.0, 13.0)), press(true)]);
            let (mut shown, mut ui) = (Vec::new(), Vec::new());
            for i in 1..=30 {
                let (from, n) = (std::time::Instant::now(), r.app.timeline_mon.frame_no);
                edit(&mut r.app, i);
                while r.app.timeline_mon.frame_no == n && from.elapsed().as_secs() < 5 {
                    let t = std::time::Instant::now();
                    r.step(vec![]);
                    ui.push(t.elapsed().as_secs_f64() * 1000.0);
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                shown.push(from.elapsed().as_secs_f64() * 1000.0);
                if i == 1 {
                    print!("first {:6.1} · ", shown[0]);
                }
            }
            r.step(vec![press(false)]);
            shown.sort_by(f64::total_cmp);
            ui.sort_by(f64::total_cmp);
            println!("{name:30} edit to picture {:6.1} ms (worst {:6.1}) · interface {:5.1} ms a frame (worst {:5.1})", shown[15], shown[29], ui[ui.len() / 2], ui[ui.len() - 1]);
        }
    }

    use crate::timeline::{ClipRef, Kind};

    pub(super) struct Rig {
        pub(super) app: super::App,
        ctx: egui::Context,
        frame: eframe::Frame,
        time: f64,
        /// Dropped from Windows in the next step.
        files: Vec<egui::DroppedFileHandle>,
    }

    impl Rig {
        pub(super) fn new(library: &std::path::Path) -> Self {
            // One at a time: the library's place is read from the environment.
            static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
            let _one = ONE.lock().unwrap_or_else(|p| p.into_inner());
            let _ = std::fs::remove_dir_all(library);
            unsafe { std::env::set_var("RUSTCUT_LIBRARY", library) };
            let ctx = egui::Context::default();
            let app = super::App::new(&eframe::CreationContext::_new_kittest(ctx.clone()));
            let mut r = Self { app, ctx, frame: eframe::Frame::_new_kittest(), time: 0.0, files: Vec::new() };
            r.app.new_project("Rig", &r.ctx.clone());
            r
        }

        pub(super) fn step(&mut self, events: Vec<egui::Event>) {
            self.time += 0.05;
            let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(1600.0, 900.0))), time: Some(self.time), events, dropped_files: std::mem::take(&mut self.files), ..Default::default() };
            let (app, frame) = (&mut self.app, &mut self.frame);
            self.ctx.clone().run_ui(input, |ui| eframe::App::ui(app, ui, frame)).textures_delta.clear();
        }

        /// The biggest picture on screen: the viewer's.
        fn picture(&mut self) -> egui::Rect {
            let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(1600.0, 900.0))), time: Some(self.time), ..Default::default() };
            let (app, frame) = (&mut self.app, &mut self.frame);
            let mut out = self.ctx.clone().run_ui(input, |ui| eframe::App::ui(app, ui, frame));
            out.textures_delta.clear();
            let pictures = out.shapes.iter().filter(|s| s.shape.texture_id() != egui::TextureId::default()).map(|s| s.shape.visual_bounding_rect());
            pictures.max_by(|a, b| a.area().total_cmp(&b.area())).expect("a picture")
        }

        pub(super) fn ctx(&self) -> &egui::Context {
            &self.ctx
        }

        /// The cursor shown with the pointer at `at`.
        pub(super) fn cursor(&mut self, at: egui::Pos2) -> egui::CursorIcon {
            self.step(vec![egui::Event::PointerMoved(at)]);
            self.time += 0.05;
            let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(1600.0, 900.0))), time: Some(self.time), ..Default::default() };
            let (app, frame) = (&mut self.app, &mut self.frame);
            let mut out = self.ctx.clone().run_ui(input, |ui| eframe::App::ui(app, ui, frame));
            out.textures_delta.clear();
            out.platform_output.cursor_icon
        }

        pub(super) fn drag(&mut self, from: egui::Pos2, to: egui::Pos2) {
            self.drag_with(egui::PointerButton::Primary, from, to);
        }

        pub(super) fn drag_with(&mut self, button: egui::PointerButton, from: egui::Pos2, to: egui::Pos2) {
            let press = |pos, pressed| egui::Event::PointerButton { pos, button, pressed, modifiers: Default::default() };
            self.step(vec![egui::Event::PointerMoved(from)]);
            self.step(vec![press(from, true)]);
            for k in 1..=4 {
                self.step(vec![egui::Event::PointerMoved(from + (to - from) * (k as f32 / 4.0))]);
            }
            self.step(vec![press(to, false)]);
            self.step(vec![]);
        }

        /// The middle of a piece of text on screen.
        pub(super) fn find(&mut self, text: &str) -> egui::Pos2 {
            self.find_all(text).first().copied().unwrap_or_else(|| panic!("{text:?} isn't on screen"))
        }

        pub(super) fn click_text(&mut self, text: &str) {
            let p = self.find(text);
            self.drag(p, p);
        }

        pub(super) fn find_all(&mut self, text: &str) -> Vec<egui::Pos2> {
            self.time += 0.05;
            let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(1600.0, 900.0))), time: Some(self.time), ..Default::default() };
            let (app, frame) = (&mut self.app, &mut self.frame);
            let mut out = self.ctx.clone().run_ui(input, |ui| eframe::App::ui(app, ui, frame));
            out.textures_delta.clear();
            fn look(s: &egui::Shape, text: &str) -> Option<egui::Pos2> {
                match s {
                    egui::Shape::Text(t) if t.galley.text() == text => Some(t.visual_bounding_rect().center()),
                    egui::Shape::Vec(v) => v.iter().find_map(|s| look(s, text)),
                    _ => None,
                }
            }
            out.shapes.iter().filter(|s| s.clip_rect.is_positive()).filter_map(|s| look(&s.shape, text)).collect()
        }
    }

    /// Effects put on the timeline every way there is, played, saved and loaded again.
    #[test]
    fn effects_tab_works_end_to_end() {
        use super::effects::library;
        use crate::timeline::{ClipRef, Kind, SEC};
        let dir = std::env::temp_dir().join("rustcut-test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("rig.mp4");
        crate::export::tests::make_clip(&path, 4);
        let mut r = Rig::new(&dir.join("rig-library"));
        r.app.import(vec![path.clone()], super::Then::Append);
        let t0 = std::time::Instant::now();
        while r.app.timeline.is_empty() {
            assert!(t0.elapsed().as_secs() < 20, "the import never finished: {}", r.app.status);
            r.step(vec![]);
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        r.app.page = super::Page::Edit;
        // The pool and the effects show together, the effects underneath.
        r.app.effects.on = true;
        r.step(vec![]);
        r.step(vec![]);
        let (pool, fx) = (r.find("Bins"), r.find("Transitions"));
        assert!(fx.y > pool.y + 100.0 && (fx.x - pool.x).abs() < 200.0, "{pool:?} {fx:?}");
        r.app.show_pool = false;
        r.app.split_at(2 * SEC);
        r.app.selection.clear();
        r.step(vec![]);
        let item = |name: &str, section: &str| library().iter().position(|i| i.name == name && i.section == section).unwrap();
        let video = |start| ClipRef { kind: Kind::Video, track: 0, start };
        r.app.pps = 150.0;

        let x0 = super::edit::header_w(1600.0);

        // Search, then drag tiles from the tab: a filter onto a clip, a transition onto the cut, a title on V1's right.
        let drag = |r: &mut Rig, name: &str, t: i64, kind: Kind| {
            r.app.effects.show(&name.to_lowercase()); // so the search box's own text isn't found
            r.step(vec![]);
            r.step(vec![]);
            let from = r.find(name);
            // Track headers name the rows, on their top line.
            let row = r.find(if kind == Kind::Video { "V1" } else { "A1" });
            r.drag(from, egui::pos2(x0 + (t as f64 / SEC as f64 * 150.0) as f32, row.y + 10.0));
        };
        drag(&mut r, "Sepia", SEC, Kind::Video);
        let steps = |r: &Rig, start| r.app.comp_of(video(start)).nodes.len();
        assert_eq!(steps(&r, 0), 3, "the filter landed: {}", r.app.status);
        drag(&mut r, "Star Iris", 2 * SEC - SEC / 5, Kind::Video);
        assert_eq!(r.app.timeline.get(video(2 * SEC)).unwrap().trans_in.as_ref().map(|t| t.fx.name.as_str()), Some("Star Iris"), "{}", r.app.status);
        drag(&mut r, "Echo", SEC, Kind::Audio);
        assert!(r.app.timeline.audio[0].clips[0].sound_fx.is_some(), "{}", r.app.status);
        drag(&mut r, "Bold Title", 5 * SEC, Kind::Video);
        assert_eq!(r.app.timeline.video[0].clips.len(), 3, "{}", r.app.status);
        for _ in 0..4 {
            r.app.undo();
        }
        assert_eq!((steps(&r, 0), r.app.timeline.video[0].clips.len()), (2, 2), "each was one undo step");
        for _ in 0..4 {
            r.app.redo();
        }

        // The selected transition: its ends drag, and Delete removes it alone.
        let row = r.find("V1");
        let x = |s: f32| x0 + s * 150.0;
        r.drag(egui::pos2(x(2.0), row.y + 60.0), egui::pos2(x(2.0), row.y + 60.0));
        assert_eq!(r.app.cut_sel, Some((video(2 * SEC), false)));
        r.find("Transition"); // its settings are in the inspector
        r.drag(egui::pos2(x(2.5) - 1.0, row.y + 60.0), egui::pos2(x(2.25), row.y + 60.0));
        // It comes with motion blur, which the inspector can switch off.
        let shutter = |r: &Rig| r.app.timeline.get(video(2 * SEC)).unwrap().trans_in.as_ref().unwrap().fx.shutter;
        assert_eq!(shutter(&r), crate::comp::SHUTTER);
        let blur = r.find("Motion Blur");
        r.drag(blur, blur);
        assert_eq!(shutter(&r), 0);
        r.app.undo();
        assert_eq!(shutter(&r), crate::comp::SHUTTER);
        r.app.cut_sel = Some((video(2 * SEC), false));
        let len = r.app.timeline.get(video(2 * SEC)).unwrap().trans_in.as_ref().unwrap().len;
        assert!((len - SEC / 2).abs() < SEC / 10, "{len}");
        let before = r.app.timeline.clip_count();
        r.app.delete_selected(true);
        assert!(r.app.timeline.get(video(2 * SEC)).unwrap().trans_in.is_none() && r.app.timeline.clip_count() == before);

        // Double-click: at the playhead, a free track above; the standard transition does picture and sound at once.
        r.app.timeline_mon.playhead = SEC;
        r.app.selection.clear();
        r.app.apply_effect(item("Lower Third", "Titles"));
        assert_eq!(r.app.timeline.video[1].clips[0].name, "Lower Third");
        r.app.apply_effect(item("Adjustment Clip", "Effects"));
        assert!(r.app.timeline.video[2].clips[0].adjust);
        r.app.apply_effect(item("Twirl", "Effects"));
        assert_eq!(r.app.timeline.video[2].clips[0].comp.as_ref().unwrap().nodes.len(), 3);
        r.app.selection.clear();
        r.app.timeline_mon.playhead = 2 * SEC;
        let undo = r.app.undo.len();
        let title = r.app.timeline.video.drain(1..).collect::<Vec<_>>();
        r.app.add_transition(&[super::Kind::Video, super::Kind::Audio]);
        assert_eq!(r.app.undo.len(), undo + 1);
        assert!(r.app.timeline.get(video(2 * SEC)).unwrap().trans_in.is_some() && r.app.timeline.audio[0].clips[1].trans_in.is_some());
        r.app.timeline.video.extend(title);

        // Middle-drag pans the timeline (Edit, Deliver) and the Color page's clip strip, and changes nothing.
        let kept = (r.app.timeline.clone(), r.app.timeline_mon.playhead);
        let by = vec2(-300.0, 0.0);
        for page in [super::Page::Edit, super::Page::Deliver] {
            r.app.page = page;
            r.app.scroll = 0.0;
            r.step(vec![]);
            let at = egui::pos2(700.0, r.find("V1").y);
            r.drag_with(egui::PointerButton::Middle, at, at + by);
            assert!((r.app.scroll - 2.0).abs() < 0.01, "{}", r.app.scroll);
            r.drag_with(egui::PointerButton::Middle, at, at - by * 2.0);
            assert_eq!(r.app.scroll, 0.0, "stops at the start");
        }
        for t in 1..40 {
            r.app.split_at(t * SEC / 10);
        }
        r.app.page = super::Page::Color;
        r.step(vec![]);
        let tile = r.find("05");
        r.drag_with(egui::PointerButton::Middle, tile, tile + by);
        let now = r.find("05");
        assert!((now.x - tile.x + 300.0).abs() < 1.0, "{tile:?} {now:?}");
        assert_eq!(r.app.timeline_mon.playhead, kept.1);
        r.app.timeline = kept.0;
        r.app.page = super::Page::Edit;

        // Alt picks half of a linked pair: it moves and deletes alone. A plain click picks both again.
        let kept = r.app.timeline.clone();
        r.app.scroll = 0.0;
        r.step(vec![]);
        let (v1, a1) = (r.find("V1").y, r.find("A1").y);
        let alt = |r: &mut Rig, on: bool| r.step(vec![egui::Event::ModifiersChanged(if on { egui::Modifiers::ALT } else { egui::Modifiers::NONE })]);
        let sound = ClipRef { kind: Kind::Audio, ..video(0) };
        alt(&mut r, true);
        r.drag(egui::pos2(x(1.0), a1), egui::pos2(x(1.0), a1));
        alt(&mut r, false);
        assert_eq!((&r.app.selection[..], r.app.timeline.with_links(sound).len()), (&[sound][..], 1));
        r.app.delete_selected(false);
        assert!(r.app.timeline.get(sound).is_none() && r.app.timeline.get(video(0)).is_some(), "only the sound went");
        r.app.undo();
        alt(&mut r, true);
        r.drag(egui::pos2(x(1.0), v1), egui::pos2(x(1.0), v1));
        alt(&mut r, false);
        r.drag(egui::pos2(x(1.0), v1), egui::pos2(x(1.0) + 750.0, v1));
        assert!(r.app.timeline.get(sound).is_some() && r.app.timeline.get(video(0)).is_none(), "only the picture moved");
        r.app.undo();
        r.drag(egui::pos2(x(1.0), v1), egui::pos2(x(1.0), v1));
        assert_eq!(r.app.timeline.with_links(video(0)).len(), 2);
        r.app.delete_selected(false);
        assert!(r.app.timeline.get(sound).is_none(), "both went");
        r.app.undo();
        assert_eq!(r.app.timeline, kept);

        // Media from the pool: onto a track, or below them all, which makes new ones.
        (r.app.effects.on, r.app.show_pool) = (false, true);
        r.step(vec![]);
        let tile = r.find_all("rig.mp4").into_iter().min_by(|a, b| a.y.total_cmp(&b.y)).unwrap() - vec2(0.0, 30.0);
        r.drag(tile, egui::pos2(x(8.0), a1));
        assert!(r.app.timeline.audio[0].clips.iter().any(|c| (c.start - 8 * SEC).abs() < SEC / 5) && r.app.timeline.audio.len() == 1, "{}", r.app.status);
        r.app.undo();
        let (nv, na) = (r.app.timeline.video.len(), r.app.timeline.audio.len());
        r.drag(tile, egui::pos2(x(1.0), a1 + 40.0));
        assert_eq!((r.app.timeline.video.len(), r.app.timeline.audio.len()), (nv + 1, na + 1), "{}", r.app.status);
        assert_eq!((r.app.timeline.video[nv].clips.len(), r.app.timeline.audio[na].clips.len()), (1, 1));
        r.app.undo();
        assert_eq!(r.app.timeline, kept);

        // Files from Windows, arriving in two frames: one after the other where they were let go.
        #[derive(Debug)]
        struct File(std::path::PathBuf);
        impl egui::DroppedFile for File {
            fn path(&self) -> &std::path::Path {
                &self.0
            }
            fn bytes(&self) -> Result<Vec<u8>, String> {
                Err("not read".into())
            }
        }
        let other = dir.join("rig2.mp4");
        std::fs::copy(&path, &other).unwrap();
        r.step(vec![egui::Event::PointerMoved(egui::pos2(x(1.0), a1 + 40.0))]);
        for f in [&path, &other] {
            r.files = vec![std::sync::Arc::new(File(f.clone()))];
            r.step(vec![]);
        }
        let t0 = std::time::Instant::now();
        while r.app.timeline.audio.get(na).is_none_or(|t| t.clips.len() < 2) {
            assert!(t0.elapsed().as_secs() < 20, "the files never landed: {}", r.app.status);
            r.step(vec![]);
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let clips = &r.app.timeline.audio[na].clips;
        assert!((clips[0].start - SEC).abs() < SEC / 5 && clips[1].start == clips[0].end() && r.app.timeline.video[nv].clips.len() == 2);
        // Anywhere else they only go to the pool.
        let (n, before) = (r.app.media.len(), r.app.timeline.clone());
        r.step(vec![egui::Event::PointerMoved(egui::pos2(800.0, 200.0))]);
        let third = dir.join("rig3.mp4");
        std::fs::copy(&path, &third).unwrap();
        r.files = vec![std::sync::Arc::new(File(third))];
        let t0 = std::time::Instant::now();
        while r.app.media.len() == n {
            assert!(t0.elapsed().as_secs() < 20, "never imported: {}", r.app.status);
            r.step(vec![]);
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(r.app.timeline, before);
        r.app.timeline = kept;

        // The program holds a stack for the layered part, and it renders.
        let p = r.app.timeline_program();
        assert_eq!(p.duration(), r.app.timeline.duration());
        let stacks: Vec<_> = p.video.iter().filter_map(|s| Some((s.stack.clone()?, s.src_out))).collect();
        assert!(stacks.len() >= 3);
        std::thread::spawn(move || {
            crate::mf::init_thread().unwrap();
            let mut reels = crate::player::Reels::new(None, 640);
            for (s, len) in stacks {
                assert!(s.render(&mut reels, len / 2, 320, 180).unwrap().px.iter().any(|p| p[3] > 0.0));
            }
        })
        .join()
        .unwrap();

        // Every page draws with all this, the inspector too; then it all survives a save.
        for clip in [video(0), video(2 * SEC), ClipRef { track: 1, ..video(SEC) }, ClipRef { track: 2, ..video(SEC) }, ClipRef { kind: Kind::Audio, ..video(0) }] {
            r.app.selection = vec![clip];
            r.app.timeline_mon.playhead = clip.start + SEC / 2;
            for page in super::PAGES.map(|p| p.0) {
                r.app.page = page;
                r.step(vec![]);
                r.step(vec![]);
            }
        }
        let (tl, id, ctx) = (r.app.timeline.clone(), r.app.open.clone().unwrap(), r.ctx.clone());
        assert!(r.app.close_project(&ctx));
        r.app.open_project(&id, &ctx);
        assert_eq!(r.app.timeline, tl);
        assert!(r.app.media.iter().all(|m| !m.offline) && !r.app.edited());
    }

    /// The panels around the pages: stills, node buttons, the mixer, the render queue, and a tall picture's layout.
    /// Clip speed, blend modes, freeze frames, Normalize, track effects, hue curves, window tracking, the polygon
    /// mask and rendering clips apart, through the real interface.
    /// The clip equalizer: drag a handle on the graph, change it while it plays, undo, export.
    #[test]
    fn the_equalizer_works_end_to_end() {
        use crate::clean::tests::write_wav;
        use crate::timeline::{ClipRef, Kind, SEC};
        let dir = std::env::temp_dir().join("rustcut-test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("tones.wav");
        // A low tone left, a high one right.
        let tone = |hz: f32| (0..48_000 * 4).map(|i| (i as f32 * hz * std::f32::consts::TAU / 48_000.0).sin() * 0.1).collect::<Vec<_>>();
        write_wav(&path, &tone(60.0), &tone(9000.0));
        let mut r = Rig::new(&dir.join("eq-library"));
        r.app.import(vec![path], super::Then::Append);
        r.app.page = super::Page::Edit;
        let t0 = std::time::Instant::now();
        while r.app.timeline.audio.iter().all(|t| t.clips.is_empty()) {
            assert!(t0.elapsed().as_secs() < 20, "nothing to work on: {}", r.app.status);
            r.step(vec![]);
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        r.app.selection = vec![ClipRef { kind: Kind::Audio, track: 0, start: 0 }];
        (0..3).for_each(|_| r.step(vec![]));
        let level = |r: &Rig| {
            let segs = r.app.timeline_program().audio;
            let pcm = crate::audio::mix(&mut segs.into_iter().map(|s| crate::audio::Source::new(s, SEC)).collect::<Vec<_>>(), &mut Vec::new(), 48_000);
            [0, 2].map(|at| 10.0 * (pcm.chunks_exact(4).skip(9600).map(|f| (i16::from_le_bytes([f[at], f[at + 1]]) as f32).powi(2)).sum::<f32>() / 38_400.0).log10())
        };
        let flat = level(&r);

        // Band 2 (low shelf) is the leftmost handle that's on: down for less bass. The highs stay.
        let undo = r.app.undo.len();
        let (hundred, zero) = (r.find("100"), r.find("0"));
        let from = egui::pos2(hundred.x + 5.0, zero.y);
        r.drag(from, from + vec2(0.0, 40.0));
        let eq = r.app.timeline.audio[0].clips[0].eq.expect("the handle moved");
        assert!(eq.bands[1].gain < -10.0 && eq.bands[1].freq < 160.0 && eq.bands[2].gain == 0.0, "{eq:?}");
        assert_eq!(r.app.undo.len(), undo + 1, "one drag, one step");
        let cut = level(&r);
        assert!(cut[0] < flat[0] - 9.0 && (cut[1] - flat[1]).abs() < 0.3, "{flat:?} -> {cut:?}");

        // Only levels and the equalizer change while it plays; anything else starts the sound again.
        let was = r.app.timeline_program().audio;
        r.app.timeline.audio[0].clips[0].eq.as_mut().unwrap().bands[3].gain = 5.0;
        assert!(was != r.app.timeline_program().audio && crate::audio::same_but_levels(&was, &r.app.timeline_program().audio));
        r.app.timeline.audio[0].clips[0].src_out -= SEC;
        assert!(!crate::audio::same_but_levels(&was, &r.app.timeline_program().audio));
        r.app.undo();
        assert_eq!(r.app.timeline.audio[0].clips[0].eq, None);
    }

    /// The wheel zooms a viewer at the pointer and a middle-drag moves the picture, with everything drawn on it;
    /// Ctrl+F fills the screen and Esc goes back.
    #[test]
    fn viewers_zoom_pan_and_fill_the_screen() {
        use super::Page;
        use crate::timeline::{ClipRef, Kind};
        let dir = std::env::temp_dir().join("rustcut-test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("zoom.mp4");
        crate::export::tests::make_clip(&path, 1);
        let mut r = Rig::new(&dir.join("zoom-library"));
        r.app.import(vec![path], super::Then::Append);
        r.app.page = Page::Compose;
        let t0 = std::time::Instant::now();
        while r.app.timeline_mon.frame.is_none() {
            assert!(t0.elapsed().as_secs() < 20, "nothing to show: {}", r.app.status);
            r.step(vec![]);
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let clip = ClipRef { kind: Kind::Video, track: 0, start: 0 };
        let mut comp = r.app.comp_of(clip);
        let id = comp.add(crate::comp::Op::Polygon(Default::default()), [240.0, 240.0]);
        r.app.set_comp(clip, comp);
        (r.app.comp_sel, r.app.comp_multi) = (Some(id), vec![id]);
        (0..3).for_each(|_| r.step(vec![]));
        let fitted = r.picture();
        let p = fitted.min + fitted.size() * vec2(0.25, 0.4);
        r.step(vec![egui::Event::PointerMoved(p)]);
        r.step(vec![egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta: vec2(0.0, 120.0), phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Unknown, modifiers: Default::default() }]);
        (0..20).for_each(|_| r.step(vec![]));
        let zoomed = r.picture();
        let at = |rect: egui::Rect, p: egui::Pos2| (p - rect.min) / rect.size();
        assert!(zoomed.width() > fitted.width() * 1.5 && (at(zoomed, p) - vec2(0.25, 0.4)).length() < 0.01, "{fitted:?} {zoomed:?}");
        r.drag_with(egui::PointerButton::Middle, p, p + vec2(40.0, -30.0));
        let moved = r.picture();
        assert!((moved.min - zoomed.min - vec2(40.0, -30.0)).length() < 1.0 && moved.size() == zoomed.size(), "{zoomed:?} {moved:?}");
        // A click lands on the picture where it's shown.
        r.drag(p, p);
        let points = match &r.app.comp_of(clip).node(id).unwrap().op {
            crate::comp::Op::Polygon(p) => p.points.clone(),
            _ => unreachable!(),
        };
        let want = at(moved, p);
        assert!(points.len() == 1 && (points[0][0] - want.x).abs() < 0.002 && (points[0][1] - want.y).abs() < 0.002, "{points:?}, not {want:?}");

        // Shift+Z fits again (Color page); then the whole screen, with transport keys working.
        let key = |r: &mut Rig, key, modifiers| r.step(vec![egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }]);
        r.app.page = Page::Color;
        r.step(vec![]);
        key(&mut r, egui::Key::Z, egui::Modifiers::SHIFT);
        assert_eq!(r.app.timeline_mon.zoom, None);
        r.app.page = Page::Edit;
        r.app.prefs.safe_areas = true;
        r.step(vec![]);
        key(&mut r, egui::Key::F, egui::Modifiers::COMMAND);
        r.step(vec![]);
        let full = r.picture();
        assert!(r.app.cinema && full.width() == 1600.0, "{full:?}");
        key(&mut r, egui::Key::ArrowRight, Default::default());
        assert_eq!(r.app.timeline_mon.playhead, r.app.fps().time_of(1));
        key(&mut r, egui::Key::Escape, Default::default());
        r.step(vec![]);
        assert!(!r.app.cinema && r.picture().width() < 900.0);
    }

    /// Folders in an imported folder become bins; each timeline keeps its playhead; open panels are kept; and
    /// Shift+4 types a $ instead of changing the page.
    #[test]
    fn folders_playheads_panels_and_typing() {
        use super::{Dialog, Page, Then};
        use crate::timeline::SEC;
        let dir = std::env::temp_dir().join("rustcut-test").join("folders");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("shoot/day 1/cam a")).unwrap();
        std::fs::create_dir_all(dir.join("shoot/nothing")).unwrap();
        std::fs::create_dir_all(dir.join("shoot/day 2")).unwrap();
        for f in ["shoot/top.wav", "shoot/day 1/cam a/one.wav", "shoot/day 2/two.wav"] {
            crate::clean::tests::write_wav(&dir.join(f), &vec![0.1; 48_000], &vec![0.1; 48_000]);
        }
        let library = dir.join("library");
        let mut r = Rig::new(&library);
        r.app.import(vec![dir.join("shoot")], Then::Append);
        let t0 = std::time::Instant::now();
        while !r.app.imports.is_empty() {
            assert!(t0.elapsed().as_secs() < 20, "not imported: {}", r.app.status);
            r.step(vec![]);
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!((&r.app.bins[1..], &r.app.bin_parent[1..]), (&["day 1", "cam a", "day 2"].map(String::from)[..], &[0, 1, 0][..]));
        let bin = |n: &str| r.app.media.iter().find(|m| m.name == n).unwrap().bin;
        assert_eq!((bin("top.wav"), bin("one.wav"), bin("two.wav")), (0, 2, 3));
        assert_eq!(r.app.timeline.audio[0].clips.len(), 1, "only the folder's own file went on the timeline");
        // Again: the same bins.
        r.app.import(vec![dir.join("shoot")], Then::Pool);
        assert_eq!(r.app.bins.len(), 4);

        // Two timelines, each at its own place, also after opening the project again.
        r.app.page = Page::Edit;
        r.app.timeline_mon.playhead = SEC / 2;
        (r.app.pps, r.app.scroll) = (90.0, 0.25);
        r.app.new_timeline("Second");
        r.step(vec![]);
        assert_eq!(r.app.timeline_mon.playhead, 0);
        r.app.switch_timeline(0);
        r.step(vec![]);
        assert_eq!((r.app.timeline_mon.playhead, r.app.pps, r.app.scroll), (SEC / 2, 90.0, 0.25));
        r.app.save_project();
        r.app.timeline_mon.playhead = SEC / 5;
        assert!(!r.app.edited(), "looking around is no edit");
        let (id, ctx) = (r.app.open.clone().unwrap(), r.ctx.clone());
        r.app.close_project(&ctx);
        r.app.open_project(&id, &ctx);
        r.step(vec![]);
        assert_eq!(r.app.timeline_mon.playhead, SEC / 5);

        // Typing a $ into a name leaves the page alone; without a text box it opens the Edit page.
        r.app.page = Page::Media;
        r.app.dialog = Some(Dialog::RenameBin { index: 1, name: String::new() });
        r.step(vec![]);
        r.app.dialog = None;
        let shift4 = || vec![egui::Event::Key { key: egui::Key::Num4, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::SHIFT }];
        r.app.selected_media = Some(0);
        (0..3).for_each(|_| r.step(vec![]));
        let field = r.find("Description") + vec2(0.0, 30.0);
        r.drag(field, field);
        r.step([shift4(), vec![egui::Event::Text("$".into())]].concat());
        assert_eq!((r.app.page == Page::Media, r.app.media[0].meta.description.as_str()), (true, "$"));
        r.ctx.memory_mut(|m| m.stop_text_input());
        r.step(vec![]);
        r.step(shift4());
        assert!(r.app.page == Page::Edit);

        // Open panels and views are there at the next start.
        (r.app.show_pool, r.app.panels.mixer[0], r.app.panels.scopes) = (false, true, false);
        r.step(vec![]);
        (r.app.show_pool, r.app.panels) = (true, Default::default());
        r.app.prefs = super::settings::Prefs::load(&library);
        r.app.restore_panels();
        assert!(!r.app.show_pool && r.app.show_inspector && r.app.panels.mixer[0] && !r.app.panels.scopes);
        assert_eq!(serde_json::from_str::<super::Panels>("{}").unwrap(), super::Panels::default());
    }

    /// Media pool: pick clips with a box, drag them all, delete them with the shortcut, on each page that has it.
    #[test]
    fn the_media_pool_picks_drags_and_deletes() {
        use super::Page;
        use crate::timeline::SEC;
        let dir = std::env::temp_dir().join("rustcut-test");
        std::fs::create_dir_all(&dir).unwrap();
        let paths: Vec<_> = (0..4).map(|i| dir.join(format!("pool-{i}.wav"))).collect();
        paths.iter().for_each(|p| crate::clean::tests::write_wav(p, &vec![0.1; 48_000], &vec![0.1; 48_000]));
        let mut r = Rig::new(&dir.join("pool-library"));
        let t0 = std::time::Instant::now();
        let key = |r: &mut Rig, key| {
            for pressed in [true, false] {
                r.step(vec![egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: Default::default() }]);
            }
            r.step(vec![]);
        };
        for page in [Page::Edit, Page::Sound, Page::Compose, Page::Color, Page::Media] {
            r.app.page = page;
            r.app.panels.sound_pool = true;
            r.app.panels.gallery = Some(2);
            r.app.panels.color_fx = false; // room for all four side by side
            r.app.import(paths.clone(), super::Then::Pool);
            while r.app.media.len() < 4 {
                assert!(t0.elapsed().as_secs() < 30, "not imported: {}", r.app.status);
                r.step(vec![]);
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            (0..3).for_each(|_| r.step(vec![]));
            let tiles: Vec<_> = (0..4).map(|i| r.find(&format!("pool-{i}.wav"))).collect();
            // From the empty space under the last one, back over the first.
            let from = tiles[3] + vec2(0.0, 50.0);
            let row = tiles.iter().filter(|t| t.x < tiles[3].x + 5.0).count();
            let over = tiles[0] - vec2(0.0, 40.0);
            r.drag(from, over);
            assert_eq!(r.app.pool_selected().len(), row, "a box over {row} of {tiles:?}");

            if page == Page::Edit {
                // All of those picked go along: onto the timeline, one after the other, as one step.
                let (undo, a1) = (r.app.undo.len(), r.find("Audio 1"));
                r.drag(tiles[0] - vec2(0.0, 40.0), a1 + vec2(300.0, 0.0));
                let clips = &r.app.timeline.audio[0].clips;
                assert_eq!((clips.len(), r.app.undo.len()), (row, undo + 1));
                assert!(clips.windows(2).all(|c| c[0].end() == c[1].start && c[0].len() == SEC));
                // What was dropped is picked now: Delete is for the timeline.
                key(&mut r, egui::Key::Delete);
                assert!(r.app.dialog.is_none() && r.app.timeline.audio[0].clips.len() < row);
                r.app.undo();
                r.drag(from, over);
            }
            // Shift+click picks a range, Ctrl+A everything here (Compose keeps that key for its nodes).
            let with = |r: &mut Rig, m: egui::Modifiers| r.step(vec![egui::Event::ModifiersChanged(m)]);
            let sorted = |mut v: Vec<usize>| { v.sort(); v };
            let hit = |r: &mut Rig, i: usize| r.drag(tiles[i] - vec2(0.0, 40.0), tiles[i] - vec2(0.0, 40.0));
            hit(&mut r, 2);
            with(&mut r, egui::Modifiers::SHIFT);
            hit(&mut r, 0);
            assert_eq!(sorted(r.app.pool_selected()), [0, 1, 2]);
            hit(&mut r, 3);
            assert_eq!(sorted(r.app.pool_selected()), [2, 3], "still from the first one clicked");
            with(&mut r, Default::default());
            if page != Page::Compose {
                let a = |modifiers| egui::Event::Key { key: egui::Key::A, physical_key: None, pressed: true, repeat: false, modifiers };
                r.step(vec![a(egui::Modifiers::COMMAND)]);
                assert_eq!(r.app.pool_selected().len(), 4);
                r.step(vec![a(egui::Modifiers::COMMAND | egui::Modifiers::SHIFT)]);
                assert!(r.app.pool_selected().is_empty());
            }
            r.drag(from, over);
            // The key asks first, then they're gone, with what used them.
            key(&mut r, egui::Key::Delete);
            assert!(matches!(&r.app.dialog, Some(super::Dialog::RemoveMedia(w)) if w.len() == row), "Delete is for the pool");
            key(&mut r, egui::Key::Enter);
            assert_eq!(r.app.media.len(), 4 - row);
            assert!(r.app.dialog.is_none() && r.app.timeline.audio.iter().all(|t| t.clips.is_empty()));
            assert!(r.app.media.iter().all(|m| m.name != "pool-0.wav"));
            // After a press elsewhere Delete leaves the pool alone.
            if page == Page::Edit {
                r.app.import(paths.clone(), super::Then::Pool);
                while r.app.media.len() < 4 {
                    r.step(vec![]);
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                (0..3).for_each(|_| r.step(vec![]));
                let last = r.find("pool-3.wav");
                r.drag(last, last);
                assert_eq!(r.app.pool_selected().len(), 1);
                let empty = r.find("Audio 1") + vec2(500.0, 0.0);
                r.drag(empty, empty);
                key(&mut r, egui::Key::Delete);
                assert!(r.app.dialog.is_none());
            }
        }
    }

    /// A change is on disk within seconds without a save, a held slider waits, and closing right after an edit keeps the edit.
    #[test]
    fn changes_are_saved_as_they_are_made() {
        let dir = std::env::temp_dir().join("rustcut-test");
        let mut r = Rig::new(&dir.join("live-library"));
        let id = r.app.open.clone().unwrap();
        let on_disk = |r: &Rig| r.app.library.load(&id).unwrap().timeline.markers.len();
        let wait = |r: &mut Rig, s: f32| {
            let t0 = std::time::Instant::now();
            while t0.elapsed().as_secs_f32() < s && r.app.edited() {
                r.step(vec![]);
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        };
        r.app.add_marker(false);
        assert!(r.app.edited());
        wait(&mut r, 10.0);
        assert_eq!((on_disk(&r), r.app.edited()), (1, false));
        assert_eq!(r.app.library.backups(&id).len(), 1, "and what was there before is kept");
        let press = |pressed| vec![egui::Event::PointerMoved(egui::pos2(900.0, 13.0)), egui::Event::PointerButton { pos: egui::pos2(900.0, 13.0), button: egui::PointerButton::Primary, pressed, modifiers: Default::default() }];
        r.step(press(true));
        r.app.timeline.add_marker(5_000_000);
        wait(&mut r, 2.6);
        assert_eq!(on_disk(&r), 1, "not while the mouse is down");
        r.step(press(false));
        wait(&mut r, 10.0);
        assert_eq!(on_disk(&r), 2);
        // An edit while a save is under way, then straight back to the manager.
        r.app.autosaved -= std::time::Duration::from_secs(3);
        r.app.timeline.add_marker(10_000_000);
        r.step(vec![]);
        r.app.timeline.add_marker(15_000_000);
        let ctx = r.ctx.clone();
        assert!(r.app.close_project(&ctx));
        assert_eq!(on_disk(&r), 4);
        // A backup opens as another project.
        r.app.show_backups(&id);
        r.step(vec![]);
        r.step(vec![]);
        let open = r.find_all("Open").into_iter().min_by(|a, b| a.y.total_cmp(&b.y)).unwrap();
        r.drag(open, open);
        assert_eq!((r.app.project_name.as_str(), r.app.timeline.markers.len()), ("Rig Backup", 0), "{}", r.app.status);
        assert!(r.app.open.as_ref() != Some(&id) && on_disk(&r) == 4);
    }

    /// A disk that takes nothing: the project stays edited and open, says so, isn't lost by closing the window, and is saved once there's room.
    #[test]
    fn failed_saves_keep_the_work() {
        let dir = std::env::temp_dir().join("rustcut-test");
        let mut r = Rig::new(&dir.join("full-disk-library"));
        let id = r.app.open.clone().unwrap();
        // A folder where the new file is written first stands in for a full disk.
        let wall = r.app.library.root.join(&id).join("project.tmp");
        std::fs::create_dir(&wall).unwrap();
        r.app.add_marker(false);
        r.app.autosaved -= std::time::Duration::from_secs(3);
        let until = |r: &mut Rig, done: &dyn Fn(&super::App) -> bool| {
            let t0 = std::time::Instant::now();
            while !done(&r.app) {
                assert!(t0.elapsed().as_secs() < 10, "waited in vain: {}", r.app.status);
                r.step(vec![]);
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        };
        until(&mut r, &|a| a.status.starts_with("Couldn't save the project"));
        assert!(r.app.edited());
        let ctx = r.ctx.clone();
        assert!(!r.app.close_project(&ctx) && r.app.timeline.markers.len() == 1);
        r.app.open_project(&id, &ctx);
        assert_eq!(r.app.timeline.markers.len(), 1, "nor by opening another");
        // The window's own close button asks first.
        let close = |r: &mut Rig| {
            let mut input = egui::RawInput { time: Some(r.time), ..Default::default() };
            input.viewports.entry(egui::ViewportId::ROOT).or_default().events.push(egui::ViewportEvent::Close);
            let (app, frame) = (&mut r.app, &mut r.frame);
            let mut out = r.ctx.clone().run_ui(input, |ui| eframe::App::ui(app, ui, frame));
            out.textures_delta.clear();
            out.viewport_output[&egui::ViewportId::ROOT].commands.contains(&egui::ViewportCommand::CancelClose)
        };
        assert!(close(&mut r));
        r.step(vec![]);
        r.click_text("Cancel");
        assert!(r.app.dialog.is_none() && close(&mut r));
        r.step(vec![]);
        r.click_text("Close Without Saving");
        assert!(!close(&mut r), "but it can be left");
        r.app.leave = false;
        std::fs::remove_dir(&wall).unwrap();
        until(&mut r, &|a| !a.edited());
        assert_eq!(r.app.library.load(&id).unwrap().timeline.markers.len(), 1);
        assert!(!r.app.status.starts_with("Couldn't"), "{}", r.app.status);
        assert!(!close(&mut r));
    }

    /// The main fader works on every track and the render, tracks get names and colours, and each an equalizer.
    #[test]
    fn the_mixer_has_a_main_fader_names_and_equalizers() {
        use crate::timeline::Kind;
        let dir = std::env::temp_dir().join("rustcut-test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("mixer.mp4");
        crate::export::tests::make_clip(&path, 2);
        let mut r = Rig::new(&dir.join("mixer-library"));
        r.app.import(vec![path], super::Then::Append);
        let t0 = std::time::Instant::now();
        while r.app.timeline.is_empty() {
            assert!(t0.elapsed().as_secs() < 20);
            r.step(vec![]);
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        r.app.page = super::Page::Sound;
        (0..3).for_each(|_| r.step(vec![]));
        let main = r.find("Main");
        // Both faders sit at the same height, so either may be found by the first track's.
        let head = r.find_all("A1").into_iter().max_by(|a, b| a.x.total_cmp(&b.x)).unwrap();
        let knob = egui::pos2(main.x - 8.0, head.y + 260.0);
        let undo = r.app.undo.len();
        r.drag(knob, knob + egui::vec2(0.0, 60.0));
        let db = r.app.timeline.main_db;
        assert!(db < -1.0 && r.app.undo.len() == undo + 1 && r.app.timeline.audio[0].volume == 0.0, "{db}");
        // Loudness of a render, over the middle of it.
        let rendered = |r: &Rig, name: &str| {
            let out = dir.join(name);
            crate::export::export(&r.app.timeline_program(), &out, &Default::default(), &Default::default(), &Default::default()).unwrap();
            crate::mf::init_thread().unwrap();
            let mut d = crate::decode::Decoder::open(&out, None, crate::decode::VideoOut::Off, true).unwrap();
            let pcm = crate::audio::Reader::default().get(&mut d, 24_000, 24_000);
            (pcm.iter().map(|s| s[0] * s[0]).sum::<f32>() / 24_000.0).sqrt()
        };
        let quiet = rendered(&r, "mixer-quiet.mp4");
        r.app.undo();
        assert_eq!(r.app.timeline.main_db, 0.0);
        let full = rendered(&r, "mixer-full.mp4");
        assert!((20.0 * (quiet / full).log10() - db).abs() < 0.3, "{quiet} of {full}, fader at {db}");
        r.app.timeline.main_off = true;
        assert!(r.app.timeline.audio_pieces().is_empty());
        r.app.timeline.main_off = false;

        // Name: double-click, type, Enter. It's the mixer's too.
        let name = r.find("Audio 1");
        r.step(vec![egui::Event::PointerMoved(name)]);
        for pressed in [true, false, true, false] {
            r.step(vec![egui::Event::PointerButton { pos: name, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() }]);
        }
        assert!(r.app.renaming.is_some());
        r.step(vec![]);
        r.step(vec![egui::Event::Text("Voices m".into())]);
        assert_eq!(r.app.renaming.as_ref().unwrap().2, "Voices m");
        r.step(vec![egui::Event::Key { key: egui::Key::Enter, physical_key: None, pressed: true, repeat: false, modifiers: Default::default() }]);
        r.step(vec![]);
        assert_eq!((r.app.timeline.audio[0].name.as_str(), r.app.timeline.markers.len()), ("Voices m", 0), "and typing isn't a shortcut");
        r.step(vec![]);
        assert_eq!(r.find_all("Voices m").len(), 2);
        r.app.undo();
        assert_eq!(r.app.timeline.track_name(Kind::Audio, 0), "Audio 1");
        // The equalizer's popup: a handle dragged down turns the 440 Hz tone down.
        r.app.timeline.audio[0].eq = Some(crate::afx::Eq { bands: { let mut b = crate::afx::Eq::default().bands; b[2] = crate::afx::Band { on: true, shape: crate::afx::Shape::Bell, freq: 440.0, gain: -12.0, q: 1.0 }; b }, on: true });
        let cut = rendered(&r, "mixer-eq.mp4");
        assert!((20.0 * (cut / full).log10() + 12.0).abs() < 0.5, "{cut} of {full}");
        r.step(vec![]);
        let button = r.find("FX") + egui::vec2(0.0, 30.0);
        r.drag(button, button);
        r.step(vec![]);
        r.find("Use the equalizer");
    }

    /// Loudness: each clip lands on the target, or together they keep their balance; peaks and other edits are respected.
    #[test]
    fn clips_are_normalized_by_loudness() {
        use crate::timeline::{ClipRef, Kind, SEC};
        let dir = std::env::temp_dir().join("rustcut-test").join("loudness");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let tone = |db: f32| -> Vec<f32> { (0..96_000).map(|i| (i as f32 * 997.0 / 48_000.0 * std::f32::consts::TAU).sin() * 10f32.powf(db / 20.0)).collect() };
        let mut files = [("quiet.wav", -30.0), ("loud.wav", -20.0)].map(|(n, db)| (dir.join(n), tone(db)));
        files[0].1[50_000] = 0.5; // a click in the quiet one
        files.iter().for_each(|(p, t)| crate::clean::tests::write_wav(p, t, t));
        let mut r = Rig::new(&dir.join("library"));
        let wait = |r: &mut Rig, done: &dyn Fn(&super::App) -> bool| {
            let t0 = std::time::Instant::now();
            while !done(&r.app) {
                assert!(t0.elapsed().as_secs() < 20, "waited in vain: {}", r.app.status);
                r.step(vec![]);
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        };
        r.app.import(files.iter().map(|f| f.0.clone()).collect(), super::Then::Append);
        wait(&mut r, &|a| a.timeline.audio[0].clips.len() == 2);
        let refs: Vec<ClipRef> = r.app.timeline.audio[0].clips.iter().map(|c| ClipRef { kind: Kind::Audio, track: 0, start: c.start }).collect();
        let volumes = |r: &super::App| r.timeline.audio[0].clips.iter().map(|c| c.volume).collect::<Vec<_>>();
        let near = |a: &[f32], b: [f32; 2]| assert!(a.iter().zip(b).all(|(a, b)| (a - b).abs() < 0.15), "{a:?}, not {b:?}");
        let how = super::sound::Normalize { loudness: true, lufs: -23.0, ..Default::default() };
        let go = |r: &mut Rig, how| {
            let ctx = r.ctx.clone();
            r.app.normalize_audio(&refs, how, &ctx);
            wait(r, &|a| a.status.contains("normalized"));
        };
        go(&mut r, how);
        near(&volumes(&r.app), [5.0, -3.0]); // the quiet one's click would have gone over -1 dB
        assert!(r.app.status.contains("over -1 dB"));
        r.app.undo();
        near(&volumes(&r.app), [0.0, 0.0]);
        // As one: half the time loud, half the time next to nothing, is 2.7 LU under the loud one. 1 dB stays between them.
        r.app.timeline.audio[0].clips[0].volume = -1.0;
        go(&mut r, super::sound::Normalize { relative: true, ..how });
        near(&volumes(&r.app), [-1.3, -0.3]);
        // Measured, but the clip was cut meanwhile: left alone.
        r.app.timeline.audio[0].clips[0].volume = 0.0;
        let ctx = r.ctx.clone();
        r.app.normalize_audio(&refs[..1], how, &ctx);
        r.app.split_at(SEC);
        wait(&mut r, &|a| !a.status.starts_with("Measuring"));
        assert_eq!(volumes(&r.app)[..2], [0.0, 0.0]);
        // The dialog, with its own settings: a peak of -6.
        r.app.page = super::Page::Edit;
        r.app.prefs.normalize.peak = -6.0;
        r.app.dialog = Some(super::Dialog::Normalize(refs[1..].to_vec()));
        wait(&mut r, &|a| a.waves.len() == 2 && a.waves.values().all(|w| !w.is_empty()));
        (0..2).for_each(|_| r.step(vec![]));
        r.click_text("Normalize");
        near(&volumes(&r.app)[2..], [14.0, 0.0]);
    }

    /// Marks choose what's rendered, and jobs are picked, rendered apart, and rendered again under a new name.
    #[test]
    fn marks_and_selected_jobs_decide_what_is_rendered() {
        use crate::timeline::SEC;
        let dir = std::env::temp_dir().join("rustcut-test").join("queue");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("in.mp4");
        crate::export::tests::make_clip(&path, 2);
        let mut r = Rig::new(&dir.join("library"));
        let wait = |r: &mut Rig, done: &dyn Fn(&super::App) -> bool| {
            let t0 = std::time::Instant::now();
            while !done(&r.app) {
                assert!(t0.elapsed().as_secs() < 30, "waited in vain: {}", r.app.status);
                r.step(vec![]);
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        };
        r.app.import(vec![path], super::Then::Append);
        wait(&mut r, &|a| !a.timeline.is_empty());
        (r.app.page, r.app.prefs.render_dir) = (super::Page::Deliver, Some(dir.clone()));
        r.step(vec![]);
        let length = |r: &super::App| r.render_span().1 - r.render_span().0;
        assert_eq!(length(&r.app), r.app.timeline.duration());
        for (at, out) in [(SEC / 2, false), (SEC, true)] {
            r.app.timeline_mon.playhead = at;
            r.app.set_mark(out);
            r.step(vec![]);
        }
        assert!(r.app.render_range && length(&r.app) < SEC, "{:?}", r.app.render_span());
        r.app.render_range = false; // picked by hand: stays until the marks change
        r.step(vec![]);
        assert!(!r.app.render_range);
        r.app.put_marks((None, None));
        r.step(vec![]);
        r.app.timeline.mark_in = Some(0);
        r.step(vec![]);
        assert!(!r.app.render_range);

        for name in ["one", "two", "three"] {
            r.app.render_name = name.into();
            r.step(vec![]);
            r.click_text("Add to Render Queue");
        }
        r.step(vec![]);
        r.click_text("two.mp4");
        r.step(vec![]);
        r.click_text("Render 1 Job");
        wait(&mut r, &|a| a.render.is_none() && a.status.starts_with("Rendered"));
        let there = |n: &str| dir.join(n).exists();
        assert_eq!((there("one.mp4"), there("two.mp4"), there("three.mp4")), (false, true, false));
        r.app.render_again(1);
        r.step(vec![]);
        r.find("two (2).mp4");
        r.click_text("two (2).mp4"); // no longer selected: all three wait
        r.step(vec![]);
        std::fs::write(dir.join("three.mp4"), "mine").unwrap(); // came there while its render waited
        r.click_text("Render All");
        wait(&mut r, &|a| a.render.is_none() && !a.queue_running);
        assert!(there("one.mp4") && there("two (2).mp4") && there("three (2).mp4"));
        assert_eq!(std::fs::read(dir.join("three.mp4")).unwrap(), b"mine");
    }

    /// Moving over a clip in the pool shows its frames; one becomes its picture and stays it, until it's cleared.
    #[test]
    fn pool_clips_are_skimmed_and_get_poster_frames() {
        let dir = std::env::temp_dir().join("rustcut-test").join("skim");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("skimmed.mp4");
        crate::export::tests::make_clip(&path, 4);
        let mut r = Rig::new(&dir.join("library"));
        let wait = |r: &mut Rig, done: &dyn Fn(&super::App) -> bool| {
            let t0 = std::time::Instant::now();
            while !done(&r.app) {
                assert!(t0.elapsed().as_secs() < 20, "waited in vain: {}", r.app.status);
                r.step(vec![]);
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        };
        r.app.import(vec![path], super::Then::Pool);
        wait(&mut r, &|a| a.media.first().is_some_and(|m| m.thumb_px.is_some()));
        r.app.page = super::Page::Edit;
        (0..2).for_each(|_| r.step(vec![]));
        let name = r.find("skimmed.mp4");
        let tile = name - vec2(0.0, 45.0);
        let shown = |r: &super::App| r.skim.as_ref().and_then(|s| s.picture.as_ref().filter(|_| s.on).map(|_| s.t));
        let mut at = Vec::new();
        for x in [-40.0, 40.0] {
            r.step(vec![egui::Event::PointerMoved(tile + vec2(x, 0.0))]);
            wait(&mut r, &|a| shown(a).is_some());
            at.push(shown(&r.app).unwrap());
        }
        assert!(at[0] < crate::timeline::SEC && at[1] > 3 * crate::timeline::SEC, "{at:?}");
        let picture = |r: &super::App| r.media[0].thumb_px.as_ref().unwrap().rgba.clone();
        let usual = picture(&r.app);
        let key = |r: &mut Rig, modifiers: egui::Modifiers| {
            r.step(vec![egui::Event::Key { key: egui::Key::P, physical_key: None, pressed: true, repeat: false, modifiers }]);
            r.step(vec![]);
        };
        key(&mut r, egui::Modifiers::COMMAND);
        wait(&mut r, &|a| picture(a) != usual);
        assert_eq!(r.app.media[0].meta.poster, Some(at[1]));
        let chosen = picture(&r.app);
        // It isn't the timeline's business, and it's there again after opening the project.
        assert!(r.app.undo.is_empty());
        let (id, ctx) = (r.app.open.clone().unwrap(), r.ctx.clone());
        assert!(r.app.close_project(&ctx));
        r.app.probes.clear();
        r.app.open_project(&id, &ctx);
        r.app.page = super::Page::Edit;
        wait(&mut r, &|a| a.media[0].thumb_px.is_some());
        assert!(picture(&r.app) == chosen);
        r.step(vec![egui::Event::PointerMoved(tile)]);
        r.step(vec![]);
        key(&mut r, egui::Modifiers::ALT);
        wait(&mut r, &|a| picture(a) == usual);
        r.step(vec![egui::Event::PointerMoved(egui::pos2(800.0, 300.0))]);
        r.step(vec![]);
        assert!(shown(&r.app).is_none() && r.app.media[0].meta.poster.is_none());
    }

    /// Subtitles from an .srt: shown over the picture, edited, burned into a render or written beside it, saved.
    #[test]
    fn subtitles_are_imported_edited_and_rendered() {
        use crate::timeline::{ClipRef, Kind, SEC};
        let dir = std::env::temp_dir().join("rustcut-test").join("subtitles");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("talk.mp4");
        crate::export::tests::make_clip(&path, 3);
        let srt = dir.join("talk.srt");
        std::fs::write(&srt, "1\n00:00:00,500 --> 00:00:01,500\n<i>MMMMMMMMMMMM</i>\n\n2\n00:00:02,000 --> 00:00:03,000\nSecond one\nin two lines\n").unwrap();
        let mut r = Rig::new(&dir.join("library"));
        let wait = |r: &mut Rig, done: &dyn Fn(&super::App) -> bool| {
            let t0 = std::time::Instant::now();
            while !done(&r.app) {
                assert!(t0.elapsed().as_secs() < 30, "waited in vain: {}", r.app.status);
                r.step(vec![]);
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        };
        r.app.import(vec![path], super::Then::Append);
        wait(&mut r, &|a| !a.timeline.is_empty());
        r.app.page = super::Page::Edit;
        let plain = r.app.timeline.clone();
        r.app.import(vec![srt], super::Then::Pool); // as when it's dropped on the window
        assert_eq!((r.app.timeline.video.len(), r.app.timeline.video[1].clips.len()), (2, 2), "{}", r.app.status);
        assert_eq!(r.app.timeline.video[1].clips[1].start, 2 * SEC);

        // Letters near the bottom, only while a caption is on. Red ones, as the test picture is grey.
        let red = crate::text::Text { color: [1.0, 0.0, 0.0, 1.0], ..super::subtitles::style() };
        r.app.timeline.video[1].subtitle = Some(std::sync::Arc::new(red.clone()));
        let letters = |f: &crate::player::Frame| {
            let from = f.width * 4 * (f.height * 8 / 10);
            f.rgba[from..].chunks_exact(4).filter(|p| p[0] > 180 && p[1] < 80).count()
        };
        let size = r.app.canvas().unwrap();
        let shown = |r: &super::App, t: i64| crate::player::still(&r.timeline_program(), t, (size[0], size[1]), r.fps()).unwrap();
        let (on, off) = (letters(&shown(&r.app, SEC)), letters(&shown(&r.app, SEC * 17 / 10)));
        assert!(on > off + 1000, "{on} {off}");
        r.app.timeline_mon.playhead = SEC;
        r.step(vec![]);
        assert_eq!(r.app.look_clip().map(|c| c.track), Some(0), "grading and nodes go to the picture");

        // The inspector: other words, and a style for all of them, as undo steps.
        r.app.show_inspector = true;
        r.app.selection = vec![ClipRef { kind: Kind::Video, track: 1, start: 2 * SEC }];
        (0..2).for_each(|_| r.step(vec![]));
        r.find("2 of 2");
        r.find("Track Style");
        let undo = r.app.undo.len();
        let words = r.find("Second one\nin two lines");
        r.drag(words, words);
        r.step(vec![egui::Event::Key { key: egui::Key::A, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::COMMAND }]);
        r.step(vec![egui::Event::Text("New words".into())]);
        r.step(vec![]);
        assert_eq!((r.app.timeline.video[1].clips[1].name.as_str(), r.app.undo.len()), ("New words", undo + 1));
        let top = r.app.caption_comp(&r.app.timeline.video[1].clips[0]);
        assert!(std::sync::Arc::ptr_eq(&top, &r.app.caption_comp(&r.app.timeline.video[1].clips[0])));
        r.app.timeline.video[1].subtitle = Some(std::sync::Arc::new(crate::text::Text { size: 0.065, ..red }));
        let now = letters(&shown(&r.app, SEC));
        assert!(now > on * 13 / 10, "{now} {on}");

        // Renders: burned in, and beside a clean picture for a stretch of the timeline.
        (r.app.page, r.app.prefs.render_dir) = (super::Page::Deliver, Some(dir.clone()));
        r.step(vec![]);
        r.find("Subtitles");
        let last = |out: &std::path::Path| {
            let p = crate::player::Program { video: vec![crate::player::Seg { path: Some(out.into()), src_in: 0, src_out: SEC, ..Default::default() }], audio: vec![] };
            crate::player::still(&p, SEC / 10, (size[0], size[1]), crate::monitor::Fps(30, 1)).unwrap()
        };
        let render = |r: &mut Rig, name: &str, span: (i64, i64)| {
            let out = dir.join(name);
            assert!(r.app.add_job(out.clone(), span), "{}", r.app.status);
            let ctx = r.ctx.clone();
            r.app.render_queue(&ctx);
            wait(r, &|a| a.status.starts_with("Rendered") && a.status.contains(name));
            out
        };
        let burnt = render(&mut r, "burnt.mp4", (SEC, 3 * SEC));
        assert!(letters(&last(&burnt)) > 300 && !dir.join("burnt.srt").exists());
        r.click_text("Separate .srt file");
        std::fs::write(dir.join("clean.srt"), "someone's own").unwrap();
        let clean = render(&mut r, "clean.mp4", (SEC, 3 * SEC));
        assert!(letters(&last(&clean)) < 50);
        assert_eq!(std::fs::read_to_string(dir.join("clean.srt")).unwrap(), "someone's own", "left alone");
        let text = std::fs::read_to_string(dir.join("clean (2).srt")).unwrap();
        assert_eq!(text, "1\n00:00:00,000 --> 00:00:00,500\nMMMMMMMMMMMM\n\n2\n00:00:01,000 --> 00:00:02,000\nNew words\n\n");
        assert!(!r.app.timeline.video[1].off, "the track itself stays on");

        // A new one at the playhead, up to the next; and it all comes back from disk.
        r.app.page = super::Page::Edit;
        r.app.timeline_mon.playhead = SEC * 3 / 2;
        r.app.add_caption(1);
        let c = &r.app.timeline.video[1].clips[1];
        assert_eq!((c.name.as_str(), c.start, c.end()), ("Subtitle", SEC * 3 / 2, 2 * SEC));
        let (was, id, ctx) = (r.app.timeline.clone(), r.app.open.clone().unwrap(), r.ctx.clone());
        assert!(r.app.close_project(&ctx));
        r.app.open_project(&id, &ctx);
        assert!(r.app.timeline == was && was != plain);

        // A film's worth of captions stays quick.
        let many: Vec<_> = (0..1500).map(|i| crate::srt::Caption { start: i * 2 * SEC, end: (i * 2 + 1) * SEC, text: format!("Caption {i}") }).collect();
        std::fs::write(dir.join("film.srt"), crate::srt::write(&many)).unwrap();
        r.app.import_subtitles(&dir.join("film.srt"));
        assert_eq!(r.app.timeline.video[2].clips.len(), 1500);
        let took = |r: &super::App| {
            let t0 = std::time::Instant::now();
            let p = r.timeline_program();
            let made = t0.elapsed();
            let keys = p.video.iter().filter_map(|s| crate::cache::key(s, 1)).count();
            (made, t0.elapsed() - made, keys)
        };
        println!("first {:?}, again {:?}", took(&r.app), took(&r.app));
        assert!(took(&r.app).0.as_millis() < 200);
    }

    /// The current frame as a picture file: full size, with what's over it, in the colours the viewer shows.
    #[test]
    fn frames_are_exported_as_pictures() {
        use crate::timeline::SEC;
        let dir = std::env::temp_dir().join("rustcut-test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("frames.mp4");
        crate::export::tests::make_clip(&path, 2);
        let mut r = Rig::new(&dir.join("frames-library"));
        r.app.import(vec![path.clone()], super::Then::Append);
        r.app.page = super::Page::Edit;
        let wait = |r: &mut Rig, done: &dyn Fn(&super::App) -> bool| {
            let t0 = std::time::Instant::now();
            while !done(&r.app) {
                assert!(t0.elapsed().as_secs() < 20, "waited in vain: {}", r.app.status);
                r.step(vec![]);
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        };
        wait(&mut r, &|a| a.timeline_mon.frame.is_some());
        let size = r.app.canvas().unwrap();
        let (plain, title) = (dir.join("frame.png"), dir.join("frame.tif"));
        let save = |r: &mut Rig, to: &std::path::Path| {
            let _ = std::fs::remove_file(to);
            let ctx = r.ctx.clone();
            r.app.save_still(to.into(), &ctx);
            wait(r, &|a| a.status.starts_with("Saved") || a.status.starts_with("Couldn't"));
            crate::mf::init_thread().unwrap();
            let mut d = crate::decode::Decoder::open(to, None, crate::decode::VideoOut::Rgb { max_width: 8192 }, false).unwrap_or_else(|_| panic!("{}", r.app.status));
            assert_eq!([d.width, d.height], size);
            let s = d.read(crate::decode::VIDEO).unwrap().unwrap();
            d.to_rgba(&s).unwrap()
        };
        r.app.timeline_mon.playhead = SEC;
        (0..15).for_each(|_| { r.step(vec![]); std::thread::sleep(std::time::Duration::from_millis(20)) });
        let shown = r.app.timeline_mon.frame.as_ref().map(|f| (f.width, f.rgba.clone())).unwrap();
        let a = save(&mut r, &plain);
        assert_eq!(shown.0, size[0] as usize, "the viewer shows it whole, so they compare");
        let far = a.iter().zip(&shown.1).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
        assert!(far <= 2, "{far} levels off");
        let i = super::effects::library().iter().position(|i| i.name == "Bold Title").unwrap();
        r.app.drop_effect(i, None, Some((crate::timeline::Kind::Video, 1)), 0);
        r.app.timeline_mon.playhead = SEC;
        let b = save(&mut r, &title);
        assert!(b != a && b.chunks_exact(4).filter(|p| p[..3].iter().all(|v| *v > 240)).count() > 200, "the title is on it");
        // Never over a clip, and other endings are refused without leaving a file.
        let ctx = r.ctx.clone();
        r.app.save_still(path, &ctx);
        assert!(r.app.status.contains("media pool"));
        assert!(crate::decode::save_picture(&dir.join("frame.xyz"), 2, 2, &[0; 16]).is_err() && !dir.join("frame.part").exists());
    }

    /// A moved file: its clip shows as offline, is found again by name, and keeps its edits; then another file takes its place.
    #[test]
    fn moved_files_are_relinked_and_replaced() {
        use super::{Dialog, Page, Then};
        use crate::timeline::{ClipRef, Kind, SEC};
        let dir = std::env::temp_dir().join("rustcut-test").join("relink");
        let _ = std::fs::remove_dir_all(&dir);
        for d in ["was/day 1", "now/deep/day 1", "now/deep/day 2"] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
        }
        let path = dir.join("was/day 1/shot.mp4");
        crate::export::tests::make_clip(&path, 2);
        let mut r = Rig::new(&dir.join("library"));
        let wait = |r: &mut Rig, done: &dyn Fn(&super::App) -> bool| {
            let t0 = std::time::Instant::now();
            while !done(&r.app) {
                assert!(t0.elapsed().as_secs() < 20, "waited in vain: {}", r.app.status);
                r.step(vec![]);
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        };
        r.app.import(vec![path.clone()], Then::Append);
        wait(&mut r, &|a| !a.timeline.is_empty());
        r.app.split_at(SEC);
        let clip = ClipRef { kind: Kind::Video, track: 0, start: SEC };
        let grade = crate::grade::Grade { saturation: 0.0, ..Default::default() };
        r.app.set_grade(clip, grade.clone());
        r.step(vec![]);
        // Moved into a folder of a folder; another folder has a different file of the same name.
        let (found, other) = (dir.join("now/deep/day 1/SHOT.mp4"), dir.join("now/deep/day 2/shot.mp4"));
        let (id, ctx) = (r.app.open.clone().unwrap(), r.ctx.clone());
        assert!(r.app.close_project(&ctx));
        std::fs::rename(&path, &found).unwrap();
        crate::export::tests::make_clip(&other, 1);
        r.app.open_project(&id, &ctx);
        (r.app.page, r.app.timeline_mon.playhead) = (Page::Edit, SEC / 2);
        (0..2).for_each(|_| r.step(vec![]));
        assert!(r.app.media[0].offline && r.find_all("Media Offline").len() == 2, "in the pool and in the viewer");

        r.app.relink(&[0], dir.join("now"));
        assert!(matches!(&r.app.dialog, Some(Dialog::RelinkDeeper { missing, .. }) if missing.len() == 1), "asks before looking deeper");
        r.step(vec![]);
        r.step(vec![egui::Event::Key { key: egui::Key::Enter, physical_key: None, pressed: true, repeat: false, modifiers: Default::default() }]);
        wait(&mut r, &|a| a.media[0].path == found && a.relinking.is_empty());
        assert!(!r.app.media[0].offline && r.app.media[0].thumb.is_some());
        assert_eq!((r.app.grade_of(clip), r.app.timeline.video[0].clips.len()), (grade, 2));
        let out = dir.join("out.mp4");
        crate::export::export(&r.app.timeline_program(), &out, &Default::default(), &Default::default(), &Default::default()).unwrap();
        r.app.split_at(SEC / 2);
        r.app.undo();
        assert_eq!(r.app.timeline.video[0].clips.len(), 2);

        // Another, shorter file for the same clip: the pool takes its name and length, and it's said what won't fit.
        let short = dir.join("now/short.mp4");
        std::fs::rename(&other, &short).unwrap();
        r.app.replace_file(0, short.clone());
        wait(&mut r, &|a| a.relinking.is_empty());
        assert_eq!((r.app.media[0].name.as_str(), &r.app.media[0].path), ("short.mp4", &short));
        assert!((r.app.media[0].info.duration - SEC).abs() < SEC / 5 && r.app.status.contains("2 clip(s)"), "{}", r.app.status);
    }

    /// The pool's list sorts by its column heads, and a new timeline takes the clips picked in the order shown.
    #[test]
    fn the_pool_list_sorts_and_makes_timelines() {
        use crate::timeline::SEC;
        let dir = std::env::temp_dir().join("rustcut-test");
        std::fs::create_dir_all(&dir).unwrap();
        let mut r = Rig::new(&dir.join("list-library"));
        let paths: Vec<_> = [("list-b.wav", 3), ("list-a.wav", 1), ("list-c.wav", 2)].iter().map(|&(n, s)| {
            let p = dir.join(n);
            crate::clean::tests::write_wav(&p, &vec![0.1; 48_000 * s], &vec![0.1; 48_000 * s]);
            p
        }).collect();
        r.app.import(paths, super::Then::Pool);
        r.app.page = super::Page::Media;
        r.app.pool_list_view = true;
        let t0 = std::time::Instant::now();
        while r.app.media.len() < 3 {
            assert!(t0.elapsed().as_secs() < 20, "not imported: {}", r.app.status);
            r.step(vec![]);
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let click = |r: &mut Rig, text: &str| {
            (0..3).for_each(|_| r.step(vec![]));
            let at = r.find(text);
            r.drag(at, at);
        };
        let order = |r: &Rig| r.app.pool_items().iter().map(|&i| r.app.media[i].name[5..6].to_string()).collect::<String>();
        assert_eq!(order(&r), "bac");
        click(&mut r, "Name");
        assert_eq!(order(&r), "abc");
        click(&mut r, "Duration");
        assert_eq!(order(&r), "acb");
        click(&mut r, "Duration");
        assert_eq!(order(&r), "bca");
        let (b, c, a) = (r.find("list-b.wav"), r.find("list-c.wav"), r.find("list-a.wav"));
        assert!(b.y < c.y && c.y < a.y);
        // The first two, from the menu.
        click(&mut r, "list-b.wav");
        r.step(vec![egui::Event::ModifiersChanged(egui::Modifiers::SHIFT)]);
        click(&mut r, "list-c.wav");
        r.step(vec![egui::Event::ModifiersChanged(Default::default())]);
        r.drag_with(egui::PointerButton::Secondary, b, b);
        click(&mut r, "New Timeline from Selected Clips…");
        r.step(vec![egui::Event::Key { key: egui::Key::Enter, physical_key: None, pressed: true, repeat: false, modifiers: Default::default() }]);
        r.step(vec![]);
        assert_eq!((r.app.timelines.len(), r.app.current_tl, r.app.undo.len()), (2, 1, 0));
        let clips: Vec<_> = r.app.timeline.audio[0].clips.iter().map(|c| (c.media, c.len() / SEC)).collect();
        assert_eq!(clips, [(0, 3), (2, 2)]);
        assert_eq!((r.app.uses(0), r.app.uses(1)), (1, 0));
    }

    /// Noise removal from the inspector: switch, wait, strength, undo, export, save.
    #[test]
    fn noise_removal_works_end_to_end() {
        use crate::clean::{self, Clean, tests::{noise, voice, write_wav}};
        use crate::timeline::{ClipRef, Kind, SEC};
        let Some(voice) = voice() else { return };
        let dir = std::env::temp_dir().join("rustcut-test");
        let path = dir.join("interview.wav");
        let hiss = noise(voice.len(), 0.15);
        write_wav(&path, &voice.iter().zip(&hiss).map(|(a, b)| a + b).collect::<Vec<_>>(), &hiss);
        let mut r = Rig::new(&dir.join("clean-library"));
        r.app.import(vec![path.clone()], super::Then::Append);
        r.app.page = super::Page::Edit;
        let t0 = std::time::Instant::now();
        while r.app.timeline.audio.iter().all(|t| t.clips.is_empty()) {
            assert!(t0.elapsed().as_secs() < 20, "nothing to work on: {}", r.app.status);
            r.step(vec![]);
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let clip = ClipRef { kind: Kind::Audio, track: 0, start: 0 };
        let set = |r: &Rig| r.app.timeline.audio[0].clips[0].clean;
        r.app.selection = vec![clip];
        (0..3).for_each(|_| r.step(vec![]));
        let undo = r.app.undo.len();
        let at = r.find("Remove background noise");
        r.drag(at, at);
        assert_eq!((set(&r), r.app.undo.len()), (Some(Clean::default()), undo + 1));

        // It's cleaned by itself, and the inspector says when.
        let t0 = std::time::Instant::now();
        while r.find_all("Ready").is_empty() {
            assert!(t0.elapsed().as_secs() < 40, "not cleaned");
            r.step(vec![]);
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(clean::wants(&r.app.timeline_program().audio, 0).iter().map(clean::progress).collect::<Vec<_>>(), [Ok(1.0)]);

        // What's rendered is as quiet as the strength says (the right side is noise alone).
        let level = |r: &mut Rig, strength: f32| {
            r.app.timeline.audio[0].clips[0].clean = Some(Clean { strength, ..Clean::default() });
            let out = dir.join("interview-out.wav");
            let _ = std::fs::remove_file(&out);
            let s = crate::export::Settings { codec: crate::export::Codec::SoundOnly, sound: crate::export::Sound::Pcm, ..Default::default() };
            crate::export::export(&r.app.timeline_program().range(2 * SEC, 6 * SEC), &out, &s, &Default::default(), &Default::default()).unwrap();
            let wav = std::fs::read(&out).unwrap();
            let v: Vec<f32> = wav[44..].chunks_exact(4).map(|f| i16::from_le_bytes([f[2], f[3]]) as f32).collect();
            20.0 * (v.iter().map(|v| v * v).sum::<f32>() / v.len() as f32).sqrt().max(1e-3).log10()
        };
        let [none, some, all] = [0.0, 0.85, 1.0].map(|s| level(&mut r, s));
        assert!(none > some + 25.0 && some > all + 3.0, "{none} {some} {all}");

        // NVIDIA's part, where it isn't installed: a reason or a button, and nothing breaks. Then it's all undone.
        r.app.timeline.audio[0].clips[0].clean = Some(Clean { how: clean::How { engine: clean::Engine::Nvidia, ..Clean::default().how }, strength: 0.5 });
        (0..3).for_each(|_| r.step(vec![]));
        assert!(!r.find_all("Room echo").is_empty());
        r.app.undo();
        assert_eq!(set(&r), None);
    }

    #[test]
    fn speed_curves_tracking_and_track_sound_work_end_to_end() {
        use crate::timeline::{ClipRef, Kind, SEC};
        let dir = std::env::temp_dir().join("rustcut-test");
        std::fs::create_dir_all(&dir).unwrap();
        let (path, pan) = (dir.join("batch.mp4"), dir.join("batch-pan.mp4"));
        crate::export::tests::make_clip(&path, 2);
        super::compose::tests::panning_clip(&pan, 20);
        let mut r = Rig::new(&dir.join("batch-library"));
        r.app.import(vec![path, pan], super::Then::Append);
        let t0 = std::time::Instant::now();
        r.app.page = super::Page::Edit;
        while r.app.timeline_mon.frame.is_none() || r.app.waves.values().filter(|w| !w.is_empty()).count() == 0 || r.app.timeline.video[0].clips.len() < 2 {
            assert!(t0.elapsed().as_secs() < 20, "nothing to work on: {}", r.app.status);
            r.step(vec![]);
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let click = |r: &mut Rig, text: &str| {
            let at = r.find(text);
            r.drag(at, at);
        };
        let clip = ClipRef { kind: Kind::Video, track: 0, start: 0 };
        let ends = |r: &Rig| [&r.app.timeline.video[0], &r.app.timeline.audio[0]].map(|t| t.clips.iter().map(|c| (c.start, c.end())).collect::<Vec<_>>());
        let was = ends(&r);

        // Half speed: twice as long, with its sound, and what follows moves along. One undo step.
        r.app.selection = vec![clip];
        r.app.change_speed(&[clip], 0.5);
        r.step(vec![]);
        let slow = ends(&r);
        // To the frame.
        let near = |a: i64, b: i64| (a - b).abs() <= SEC / 30;
        assert!(near(slow[0][0].1, was[0][0].1 * 2) && slow[0][0].1 == slow[1][0].1 && slow[0][1].0 == slow[0][0].1, "{slow:?}");
        assert!(!r.find_all("50%  batch.mp4").is_empty());
        r.app.undo();
        assert_eq!(ends(&r), was);
        // The inspector's switch plays it backwards, just as long.
        r.app.selection = vec![clip];
        (0..3).for_each(|_| r.step(vec![]));
        let over = r.find("Transform");
        let wheel = || egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta: vec2(0.0, -300.0), phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Unknown, modifiers: Default::default() };
        r.step(vec![egui::Event::PointerMoved(over)]);
        for _ in 0..12 {
            if r.find_all("Play backwards").first().is_some_and(|p| p.y < 420.0) {
                break;
            }
            r.step(vec![wheel()]);
            (0..15).for_each(|_| r.step(vec![]));
        }
        let undo = r.app.undo.len();
        click(&mut r, "Play backwards");
        let speeds = |r: &Rig| [r.app.timeline.video[0].clips[0].rate.speed, r.app.timeline.audio[0].clips[0].rate.speed];
        assert_eq!((speeds(&r), r.app.undo.len()), ([-1.0, -1.0], undo + 1));
        assert!(near(ends(&r)[0][0].1, was[0][0].1), "{:?}", ends(&r));
        // The way it's rendered: the last frame of the file first.
        let out = dir.join("batch-reverse.mp4");
        let _ = std::fs::remove_file(&out);
        let program = r.app.timeline_program().range(0, SEC);
        crate::export::export(&program, &out, &Default::default(), &Default::default(), &Default::default()).unwrap();
        let (info, _) = super::probe(&out, None).unwrap();
        assert!((info.duration - SEC).abs() < SEC / 10, "{}", info.duration);
        r.app.undo();
        r.app.timeline_mon.playhead = SEC / 2;
        r.app.freeze_clips(&[clip]);
        assert!(r.app.timeline.video[0].clips.iter().any(|c| c.rate.speed == 0.0) && ends(&r)[1] == was[1]);
        r.app.undo();
        assert_eq!(ends(&r), was);

        // Normalize: the loudest moment lands on -1 dB.
        let sound = ClipRef { kind: Kind::Audio, ..clip };
        let ctx = r.ctx.clone();
        r.app.normalize_audio(&[sound], Default::default(), &ctx);
        let c = &r.app.timeline.audio[0].clips[0];
        let peak = *r.app.waves[&r.app.media[c.media].path].iter().max().unwrap() as f32 / 255.0;
        let level = c.volume + 20.0 * peak.log10();
        assert!((level + 1.0).abs() < 0.2, "{level} dB");
        r.app.undo();

        // An effect on the whole track, from the mixer.
        r.app.page = super::Page::Sound;
        (0..3).for_each(|_| r.step(vec![]));
        let undo = r.app.undo.len();
        click(&mut r, "FX");
        click(&mut r, "Add Effect");
        click(&mut r, "Echo");
        assert_eq!((r.app.timeline.audio[0].fx.len(), r.app.undo.len()), (1, undo + 1));
        assert!(r.app.timeline_program().audio[0].iter().all(|s| s.track.is_some()));

        // Hue vs Sat: a press on the empty curve makes three points, dragged down it takes that hue's colour out.
        r.app.page = super::Page::Color;
        r.app.selection = vec![clip];
        r.app.timeline_mon.playhead = 0;
        (0..3).for_each(|_| r.step(vec![]));
        click(&mut r, "Custom  ▾");
        click(&mut r, "Hue vs Sat");
        (0..3).for_each(|_| r.step(vec![]));
        let at = r.find("Hue vs Sat  ▾") + vec2(-60.0, 120.0);
        r.drag(at, at + vec2(0.0, 30.0));
        let pts = r.app.grade_of(clip).hue_curves[1].clone();
        assert!(pts.len() == 3 && pts.iter().filter(|p| p[1] == 0.5).count() == 2, "{pts:?}");

        // A window follows the panning clip.
        let second = ClipRef { start: was[0][1].0, ..clip };
        r.app.selection = vec![second];
        r.app.timeline_mon.playhead = second.start;
        let shape = crate::comp::Shape { size: [0.4, 0.4], ..Default::default() };
        r.app.set_grade(second, crate::grade::Grade { saturation: 0.0, window: Some(crate::grade::Window { shape, ellipse: true, track: Default::default() }), ..Default::default() });
        r.step(vec![]);
        r.app.color_tab = 2;
        (0..3).for_each(|_| r.step(vec![]));
        click(&mut r, "Forward");
        let t0 = std::time::Instant::now();
        while r.app.track_job.is_some() {
            assert!(t0.elapsed().as_secs() < 30, "still tracking");
            r.step(vec![]);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let w = r.app.grade_of(second).window.unwrap();
        let q = crate::track::apply(&w.at(18 * SEC / 30), [0.5, 0.5]);
        assert!(w.track.len() >= 19 && (q[0] - 0.5 + 54.0 / 960.0).abs() < 3.0 / 960.0 && (q[1] - 0.5 + 36.0 / 540.0).abs() < 3.0 / 540.0, "{} {q:?} {}", w.track.len(), r.app.status);

        // Undo while it tracks stops it and takes just that back; a node that goes doesn't leave its track to the next one.
        let window = || Some(crate::grade::Window { shape: crate::comp::Shape { size: [0.4, 0.4], ..Default::default() }, ellipse: true, track: Default::default() });
        let node = || crate::grade::Grade { window: window(), saturation: 0.0, ..Default::default() };
        let kept = r.app.grade_of(second);
        r.app.set_grade(second, crate::grade::Grade { more: vec![node(), node()], ..Default::default() });
        r.step(vec![]);
        r.step(vec![]);
        let ctx = r.ctx.clone();
        let from = r.app.timeline.get(second).unwrap().file_range().0;
        let tracked = |r: &Rig, i: usize| r.app.grade_of(second).nodes().nth(i).and_then(|n| n.window.as_ref()).map_or(0, |w| w.track.len());
        let start = |r: &mut Rig| {
            r.app.start_track(second, super::compose::Target::Window(1), vec![(from, true, true)], &ctx);
            let t0 = std::time::Instant::now();
            while tracked(r, 1) < 2 {
                assert!(t0.elapsed().as_secs() < 30, "never began: {}", r.app.status);
                r.step(vec![]);
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        };
        let steps = r.app.undo.len();
        start(&mut r);
        r.app.undo();
        assert!(r.app.track_job.is_none());
        let settle = |r: &mut Rig| (0..30).for_each(|_| {
            r.step(vec![]);
            std::thread::sleep(std::time::Duration::from_millis(10));
        });
        settle(&mut r);
        assert_eq!((tracked(&r, 1), r.app.undo.len(), r.app.redo.len()), (0, steps, 1));
        start(&mut r);
        r.app.color_node = 0;
        r.app.color_action("ripple_delete", &ctx);
        assert!(r.app.track_job.is_none());
        settle(&mut r);
        let had = tracked(&r, 0);
        assert!(r.app.grade_of(second).more.len() == 1 && had >= 2 && tracked(&r, 1) == 0, "{had}");
        r.app.set_grade(second, kept);
        r.step(vec![]);

        // A polygon drawn click by click, closed on its first point; a click on a side adds a point.
        r.app.page = super::Page::Compose;
        let mut comp = r.app.comp_of(second);
        let id = comp.add(crate::comp::Op::Polygon(Default::default()), [240.0, 240.0]);
        r.app.set_comp(second, comp);
        r.app.comp_sel = Some(id);
        (0..4).for_each(|_| r.step(vec![]));
        let poly = |r: &Rig| if let crate::comp::Op::Polygon(p) = &r.app.comp_of(second).node(id).unwrap().op { p.clone() } else { unreachable!() };
        let img = r.picture();
        let spot = |x: f32, y: f32| egui::pos2(img.left() + x * img.width(), img.top() + y * img.height());
        for (x, y) in [(0.3, 0.3), (0.7, 0.3), (0.7, 0.7), (0.3, 0.7), (0.3, 0.3)] {
            r.drag(spot(x, y), spot(x, y));
        }
        let p = poly(&r);
        assert!(!p.open && p.points.len() == 4 && (p.points[2][0] - 0.7).abs() < 0.02, "{p:?}");
        r.drag(spot(0.5, 0.3), spot(0.5, 0.15));
        let p = poly(&r);
        assert!(p.points.len() == 5 && (p.points[1][1] - 0.15).abs() < 0.02, "{p:?}");

        // Every clip as its own render, only as long as it is.
        let out = dir.join("batch-renders");
        std::fs::create_dir_all(&out).unwrap();
        r.app.prefs.render_dir = Some(out);
        r.app.render_clips = true;
        r.app.page = super::Page::Deliver;
        (0..3).for_each(|_| r.step(vec![]));
        click(&mut r, "Add to Render Queue");
        assert_eq!(r.app.jobs.len(), 2, "{}", r.app.status);

        // All of it survives saving.
        let saved = serde_json::to_string(&r.app.to_project()).unwrap();
        let back: crate::project::Project = serde_json::from_str(&saved).unwrap();
        let (now, tl) = (&r.app.timeline, &back.timeline);
        assert!(tl.audio[0].fx == now.audio[0].fx && tl.video[0].clips[0].grade == now.video[0].clips[0].grade && tl.video[0].clips[1].comp == now.video[0].clips[1].comp);
        // Tracked numbers may differ in their last digit.
        assert_eq!(tl.video[0].clips[1].grade.as_ref().unwrap().window.as_ref().unwrap().track.len(), w.track.len());
    }

    /// The Color page with a picture showing: three 2 s clips one after the other, the last from another file.
    fn color_rig(name: &str) -> (Rig, [ClipRef; 3]) {
        let dir = std::env::temp_dir().join("rustcut-test");
        std::fs::create_dir_all(&dir).unwrap();
        let (a, b) = (dir.join(format!("{name}-a.mp4")), dir.join(format!("{name}-b.mp4")));
        crate::export::tests::make_clip(&a, 2);
        std::fs::copy(&a, &b).unwrap();
        let mut r = Rig::new(&dir.join(format!("{name}-library")));
        r.app.import(vec![a.clone(), a, b], super::Then::Append);
        r.app.page = super::Page::Color;
        r.app.panels.color_fx = false; // the nodes are where these tests look
        let t0 = std::time::Instant::now();
        while r.app.timeline_mon.frame.is_none() || r.app.timeline.video[0].clips.len() < 3 {
            assert!(t0.elapsed().as_secs() < 20, "no picture: {}", r.app.status);
            r.step(vec![]);
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let starts: Vec<i64> = r.app.timeline.video[0].clips.iter().map(|c| c.start).collect();
        (r, std::array::from_fn(|i| ClipRef { kind: Kind::Video, track: 0, start: starts[i] }))
    }

    /// The HDR wheels from the menu on: footage's curve, exposure, a zone, the other wheels, undo.
    #[test]
    fn hdr_wheels_work_from_the_color_page() {
        use crate::cst::{Gamut, Tf};
        let (mut r, [a, ..]) = color_rig("hdr-wheels");
        let hdr = |r: &Rig| r.app.grade_of(a).hdr;
        r.app.desk.hdr = true;
        r.step(vec![]);
        r.click_text("Auto: Rec.709 (gamma 2.4)  ▾");
        r.click_text("Apple Log (iPhone 15 Pro, 16 Pro)");
        r.step(vec![]);
        assert_eq!(hdr(&r).space, Some((Gamut::Rec2020, Tf::AppleLog)));
        let undo = r.app.undo.len();
        // A wheel lies half way between its name and its numbers.
        let middle = |r: &mut Rig, name: &str| {
            let (n, exp) = (r.find(name), r.find("Exp"));
            let col = r.find("Shadow").x - r.find("Dark").x;
            let (top, bottom) = (n.y + 24.0, exp.y - 9.0);
            (egui::pos2(n.x, (top + bottom) / 2.0), (col - 12.0).min(bottom - top - 3.2).min(170.0))
        };
        // The arc under a wheel is its exposure, the ones beside it where the zone ends and how gently.
        let (c, size) = middle(&mut r, "Global");
        r.drag(c + vec2(0.0, size / 2.0 - 5.0), c + vec2(20.0, size / 2.0 - 5.0));
        let ev = hdr(&r).all[3];
        assert!(ev > 0.2 && r.app.undo.len() == undo + 1, "one drag, one step: {ev}");
        let (c, size) = middle(&mut r, "Dark");
        r.drag(c, c - vec2(0.0, 12.0));
        r.drag(c - vec2(size / 2.0 - 5.0, 0.0), c - vec2(size / 2.0 - 5.0, 10.0));
        r.drag(c + vec2(size / 2.0 - 5.0, 0.0), c + vec2(size / 2.0 - 5.0, -10.0));
        let h = hdr(&r);
        let d = crate::hdr::Hdr::default();
        assert!(h.zones[1].v[0] > 0.05 && h.zones[1].v[3] == 0.0 && h.zones[1].at > -1.5 && h.zones[1].soft > 0.2 && h.zones[2..] == d.zones[2..], "{h:?}");
        assert!(r.find_all("Specular").is_empty());
        (r.app.desk.zone, r.app.desk.hdr) = (3, true);
        r.step(vec![]);
        r.find("Specular");
        r.app.undo();
        r.app.undo();
        r.app.undo();
        r.app.undo();
        assert!(hdr(&r).rests() && hdr(&r).space.is_some());
    }

    /// Auto Color and Shot Match look at the picture themselves: one node changes, in one undo step; locked or changed
    /// clips are left alone.
    #[test]
    fn grades_are_worked_out_from_the_picture() {
        use crate::grade::Grade;
        let (mut r, [a, b, c]) = color_rig("autocolor");
        let ctx = r.ctx.clone();
        let wait = |r: &mut Rig| {
            let t0 = std::time::Instant::now();
            while r.app.status.starts_with("Looking") {
                assert!(t0.elapsed().as_secs() < 20, "waited in vain");
                r.step(vec![]);
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            r.step(vec![]);
        };
        assert_eq!(r.app.look_clip(), Some(a));
        // The picture is a grey ramp; node 1 warms it, node 2 takes that out again.
        let warm = Grade { temperature: 0.4, more: vec![Grade::default()], ..Grade::default() };
        r.app.set_grade(a, warm.clone());
        r.step(vec![]);
        (r.app.color_node, r.app.status) = (1, String::new());
        let undo = r.app.undo.len();
        assert!(r.app.color_action("auto_color", &ctx));
        wait(&mut r);
        let g = r.app.grade_of(a);
        assert!((g.more[0].temperature + 0.4).abs() < 0.08 && g.more[0].tint.abs() < 0.08, "{} {}", g.more[0].temperature, r.app.status);
        assert!(g.temperature == 0.4 && r.app.color_node == 1 && r.app.undo.len() == undo + 1);

        // Two clips after a third one's look, all at the same frame of the moving ramp. The clips are a hair shorter than 60
        // frames, so the middle of the later ones, in timeline frames, is their frame 29.
        r.app.timeline_mon.playhead = r.app.fps().time_of(29);
        r.app.set_grade(c, Grade { gain: [0.1, 0.0, -0.2, -0.2], lift: [0.0, 0.0, 0.0, 0.06], ..Grade::default() });
        r.step(vec![]);
        let undo = r.app.undo.len();
        let shot = |r: &mut Rig, like| {
            r.app.desk.picked = vec![a, b];
            r.app.desk.like = Some(like);
            r.step(vec![]);
            wait(r);
        };
        shot(&mut r, super::grading::Like::Clip(c));
        let nodes = |r: &Rig| [a, b].map(|x| { let g = r.app.grade_of(x); (g.more.len(), g.nodes().last().unwrap().label.clone()) });
        assert_eq!(nodes(&r), [(2, "Match".into()), (0, "Match".into())], "{}", r.app.status);
        assert_eq!(r.app.undo.len(), undo + 1);
        let look = |r: &mut Rig, x: ClipRef| {
            let g = r.app.grade_of(x);
            let (p, t) = r.app.by_itself(x, g).unwrap();
            let f = std::thread::spawn(move || crate::player::still(&p, t, (160, 90), crate::monitor::Fps(30, 1)).unwrap()).join().unwrap();
            [20, 60, 100, 140].map(|x| <[u8; 3]>::try_from(&f.rgba[(45 * 160 + x) * 4..][..3]).unwrap())
        };
        let (like, one, two) = (look(&mut r, c), look(&mut r, a), look(&mut r, b));
        let near = |p: [[u8; 3]; 4], q: [[u8; 3]; 4]| p.iter().flatten().zip(q.iter().flatten()).all(|(p, q)| p.abs_diff(*q) < 16);
        assert!(near(one, like) && near(two, like), "{like:?}\n{one:?}\n{two:?}");
        // Again: the same node, with the setting made on it since. On a locked track, or changed meanwhile: nothing.
        let mut g = r.app.grade_of(b);
        g.key_gain = 0.9;
        r.app.set_grade(b, g);
        r.step(vec![]);
        shot(&mut r, super::grading::Like::Clip(c));
        assert_eq!(nodes(&r).map(|n| n.0), [2, 0]);
        assert!(r.app.grade_of(b).key_gain == 0.9);
        // Half see-through, it's measured at its full colours; one clip that can't be read doesn't stop the other.
        let was = r.app.timeline.clone();
        r.app.set_grade(a, Grade::default());
        let mut comp = r.app.comp_of(a);
        let id = comp.inspector();
        let crate::comp::Op::Inspector(f) = &mut comp.nodes.iter_mut().find(|n| n.id == id).unwrap().op else { panic!() };
        f.opacity = 0.5;
        r.app.timeline.get_mut(a).unwrap().comp = Some(comp.into());
        r.step(vec![]);
        r.app.color_action("auto_color", &ctx);
        wait(&mut r);
        assert!(r.app.grade_of(a).gain[3] < 0.3, "{:?} {}", r.app.grade_of(a).gain, r.app.status);
        r.app.timeline = was;
        r.step(vec![]);
        r.app.timeline.video[0].locked = true;
        let was = r.app.timeline.clone();
        shot(&mut r, super::grading::Like::Clip(c));
        r.app.color_action("auto_color", &ctx);
        wait(&mut r);
        assert_eq!(r.app.timeline, was);
        r.app.timeline.video[0].locked = false;
        r.app.color_node = 1;
        r.app.color_action("auto_color", &ctx);
        r.app.timeline.get_mut(a).unwrap().volume = -3.0;
        let was = r.app.timeline.clone();
        wait(&mut r);
        assert_eq!(r.app.timeline, was);
    }

    /// Enter in a dialog of the project manager is for the dialog alone.
    #[test]
    fn enter_renames_a_project_without_opening_it() {
        let mut r = Rig::new(&std::env::temp_dir().join("rustcut-test").join("manager-enter"));
        let ctx = r.ctx.clone();
        r.app.close_project(&ctx);
        r.step(vec![]);
        let id = r.app.manager.entries[0].id.clone();
        r.app.manager.selected = Some(id.clone());
        r.app.dialog = Some(super::Dialog::RenameProject { id: id.clone(), name: "Holiday".into() });
        r.step(vec![]);
        r.step(vec![key(egui::Key::Enter, egui::Modifiers::NONE)]);
        r.step(vec![]);
        assert_eq!((r.app.manager.entries[0].project.name.as_str(), r.app.dialog.is_some(), r.app.open.is_some()), ("Holiday", false, false));
        r.step(vec![key(egui::Key::Enter, egui::Modifiers::NONE)]);
        assert!(r.app.open.is_some());
    }

    #[test]
    fn copied_grades_fit_the_clip_they_land_on() {
        let (mut r, [a, b, c]) = color_rig("copies");
        let click = |r: &mut Rig, text: &str| {
            let at = r.find(text);
            r.drag(at, at);
        };
        let look = crate::grade::Grade { saturation: 0.5, smart: Some(Default::default()), ..Default::default() };
        r.app.set_grade(a, look.clone());
        for clip in [b, c] {
            r.app.set_grade(clip, crate::grade::Grade { more: vec![Default::default(); 2], ..Default::default() });
        }
        r.step(vec![]);
        click(&mut r, "Add and Grade  ▾");
        click(&mut r, "Copy Grade");
        for (clip, mask) in [(b, true), (c, false)] {
            // From three nodes, the last one selected, to one.
            r.app.timeline_mon.playhead = clip.start;
            r.app.color_node = 2;
            r.step(vec![]);
            click(&mut r, "Add and Grade  ▾");
            click(&mut r, "Paste Grade");
            let g = r.app.grade_of(clip);
            assert!(g.more.is_empty() && g.saturation == 0.5 && r.app.color_node == 0, "{g:?}");
            assert_eq!(g.smart.is_some(), mask, "a smart mask only fits its own file");
        }
    }

    fn key(key: egui::Key, modifiers: egui::Modifiers) -> egui::Event {
        egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }
    }

    #[test]
    fn grades_go_from_clip_to_clip() {
        use egui::{Key, Modifiers, PointerButton};
        let (mut r, clips) = color_rig("strip");
        let [a, b, c] = clips;
        let sats = |r: &Rig| clips.map(|c| r.app.grade_of(c).saturation);
        let mut tiles = r.find_all("strip-a.mp4");
        tiles.extend(r.find_all("strip-b.mp4"));
        r.app.set_grade(a, crate::grade::Grade { saturation: 0.5, ..Default::default() });
        r.step(vec![]);
        // Clip 2 at the playhead, clip 3 picked too: a middle click on clip 1 gives both its grade, in one step.
        r.drag(tiles[1], tiles[1]);
        assert_eq!(r.app.look_clip(), Some(b));
        r.step(vec![egui::Event::ModifiersChanged(Modifiers::COMMAND)]);
        r.drag(tiles[2], tiles[2]);
        r.step(vec![egui::Event::ModifiersChanged(Modifiers::NONE)]);
        assert_eq!((r.app.desk.picked.clone(), r.app.look_clip()), (vec![b, c], Some(b)));
        let undo = r.app.undo.len();
        r.drag_with(PointerButton::Middle, tiles[0], tiles[0]);
        assert_eq!((sats(&r), r.app.undo.len()), ([0.5; 3], undo + 1));
        r.app.undo();
        assert_eq!(sats(&r), [0.5, 1.0, 1.0]);
        // A middle drag pans and copies nothing; a clip on a locked track keeps its grade.
        r.drag_with(PointerButton::Middle, tiles[0], tiles[0] + vec2(40.0, 0.0));
        r.app.timeline.video[0].locked = true;
        r.drag_with(PointerButton::Middle, tiles[0], tiles[0]);
        assert_eq!(sats(&r), [0.5, 1.0, 1.0]);
        r.app.timeline.video[0].locked = false;
        // A plain click picks just that clip; Shift+click the run up to another.
        r.drag(tiles[2], tiles[2]);
        assert!(r.app.desk.picked.is_empty() && r.app.look_clip() == Some(c));
        r.step(vec![key(Key::Equals, Modifiers::NONE)]);
        assert_eq!(sats(&r), [0.5, 1.0, 1.0], "the clip before has no grade");
        r.step(vec![key(Key::Minus, Modifiers::NONE)]);
        assert_eq!(sats(&r), [0.5, 1.0, 0.5]);
        r.step(vec![egui::Event::ModifiersChanged(Modifiers::SHIFT)]);
        r.drag(tiles[0], tiles[0]);
        r.step(vec![egui::Event::ModifiersChanged(Modifiers::NONE)]);
        assert_eq!(r.app.desk.picked, clips);
        // Ctrl+C and Ctrl+V: one node's settings, the name and the other nodes stay.
        let named = |label: &str, saturation: f32| crate::grade::Grade { label: label.into(), saturation, ..Default::default() };
        r.app.set_grade(c, crate::grade::Grade { more: vec![named("two", 0.2)], ..named("one", 0.7) });
        r.step(vec![]);
        r.step(vec![egui::Event::ModifiersChanged(Modifiers::CTRL | Modifiers::COMMAND), egui::Event::Copy]);
        r.app.color_node = 1;
        r.step(vec![egui::Event::Paste("x".into())]);
        r.step(vec![egui::Event::ModifiersChanged(Modifiers::NONE)]);
        assert_eq!(r.app.grade_of(c), crate::grade::Grade { more: vec![named("two", 0.7)], ..named("one", 0.7) });
        assert_eq!(r.app.timeline.video[0].clips.len(), 3, "no clips are pasted on this page");
    }

    #[test]
    fn colour_wheels_move_from_where_they_are() {
        use egui::Modifiers;
        let (mut r, [a, ..]) = color_rig("wheels");
        let gain = |r: &Rig| r.app.grade_of(a).gain;
        let start = crate::grade::balance(0.2, 0.1);
        r.app.set_grade(a, crate::grade::Grade { gain: [start[0], start[1], start[2], 0.25], ..Default::default() });
        r.step(vec![]);
        // Below the name, well off the puck: moved as far as the pointer, not to it.
        let at = r.find("Gain") + vec2(-20.0, 60.0);
        let moved = |r: &Rig| {
            let (p, q) = (crate::grade::puck([start[0], start[1], start[2]]), crate::grade::puck(gain(r)[..3].try_into().unwrap()));
            [q[0] - p[0], q[1] - p[1]]
        };
        r.drag(at, at + vec2(12.0, 0.0));
        let d = moved(&r);
        assert!(d[0] > 0.02 && d[0] < 0.15 && d[1].abs() < 1e-4 && gain(&r)[3] == 0.25, "{d:?}");
        r.app.undo();
        r.step(vec![]);
        assert_eq!(moved(&r), [0.0; 2]);
        // Ctrl: the master, and with it all four numbers.
        r.find("1.25");
        r.step(vec![egui::Event::ModifiersChanged(Modifiers::COMMAND)]);
        r.drag(at, at + vec2(30.0, 0.0));
        assert!(gain(&r)[3] > 0.3 && moved(&r) == [0.0; 2], "{:?}", gain(&r));
        // Shift: the puck jumps to the pointer.
        r.step(vec![egui::Event::ModifiersChanged(Modifiers::SHIFT)]);
        r.drag(at, at + vec2(2.0, 30.0));
        r.step(vec![egui::Event::ModifiersChanged(Modifiers::NONE)]);
        assert!(crate::grade::puck(gain(&r)[..3].try_into().unwrap())[0] < 0.0, "left of the middle: {:?}", gain(&r));
        // Y on its own changes the brightness alone, by dragging its number.
        r.app.set_grade(a, Default::default());
        r.step(vec![]);
        let y = r.find_all("1.00").into_iter().min_by(|a, b| a.x.total_cmp(&b.x)).unwrap();
        r.drag(y, y + vec2(40.0, 0.0));
        let g = r.app.grade_of(a);
        assert!(g.luma[2] > 0.0 && g.gain == [0.0; 4], "{:?} {:?}", g.luma, g.gain);
    }

    #[test]
    fn colours_are_picked_in_the_viewer() {
        let (mut r, [a, ..]) = color_rig("pick");
        // A gradient warmed up by the first node; the second, whose input is picked from, makes it grey.
        let grey = crate::grade::Grade { saturation: 0.0, ..Default::default() };
        r.app.set_grade(a, crate::grade::Grade { temperature: 1.0, more: vec![grey], ..Default::default() });
        r.app.color_node = 1;
        r.app.curve_kind = 1;
        r.app.panels.scopes = false; // the viewer's is then the biggest picture
        let ready = |r: &mut Rig| {
            let t0 = std::time::Instant::now();
            while !r.app.desk.has_input() {
                assert!(t0.elapsed().as_secs() < 10, "no input picture");
                r.step(vec![]);
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            (0..5).for_each(|_| r.step(vec![]));
        };
        ready(&mut r);
        assert!(r.app.timeline_mon.frame.as_ref().unwrap().rgba.chunks(4).all(|p| p[0].abs_diff(p[2]) < 3), "the viewer shows the grey picture");
        let img = r.picture();
        let spot = |x: f32, y: f32| egui::pos2(img.left() + x * img.width(), img.top() + y * img.height());
        let undo = r.app.undo.len();
        r.drag(spot(0.25, 0.4), spot(0.3, 0.4));
        let pts = r.app.grade_of(a).more[0].hue_curves[0].clone();
        assert!(pts.len() == 3 && pts.iter().all(|p| p[1] == 0.5) && pts[1][0] < 0.12 && r.app.undo.len() == undo + 1, "{pts:?} {}", r.app.status);
        // A patch under the curve does the same for a fixed range.
        r.app.curve_kind = 2;
        r.step(vec![]);
        r.step(vec![]);
        let corner = egui::pos2(800.0, 900.0 - 46.0 - 4.0);
        let patches: Vec<_> = (0..200).map(|i| corner + vec2(i as f32 * 4.0, -10.0)).collect();
        let hit = patches.into_iter().find(|&p| {
            r.drag(p, p);
            !r.app.grade_of(a).more[0].hue_curves[1].is_empty()
        });
        let pts = r.app.grade_of(a).more[0].hue_curves[1].clone();
        assert!(hit.is_some() && pts.len() == 3 && (pts[2][0] - pts[0][0] - 1.0 / 6.0).abs() < 1e-4, "a sixth of the hues: {pts:?}");
    }

    #[test]
    fn clips_switch_between_colour_versions() {
        let (mut r, [a, ..]) = color_rig("versions");
        let look = |v: f32| crate::grade::Grade { saturation: v, more: vec![Default::default()], ..Default::default() };
        r.app.set_grade(a, look(0.5));
        r.step(vec![]);
        let undo = r.app.undo.len();
        assert!(r.app.color_action("version_add", &r.ctx.clone()));
        r.app.set_grade(a, look(1.5));
        r.step(vec![]);
        r.app.color_node = 1;
        let cmd = egui::Modifiers::CTRL | egui::Modifiers::COMMAND;
        r.step(vec![key(egui::Key::B, cmd)]);
        assert_eq!((r.app.grade_of(a).saturation, r.app.color_node, r.app.undo.len()), (0.5, 0, undo + 3));
        r.step(vec![key(egui::Key::N, cmd)]);
        assert_eq!(r.app.grade_of(a).saturation, 1.5);
        r.find("Version 2"); // under its picture in the strip
        (0..4).for_each(|_| r.app.undo());
        assert!(r.app.grade_of(a).saturation == 0.5 && r.app.timeline.get(a).unwrap().versions.is_empty());
        // Not on a locked track.
        r.app.timeline.video[0].locked = true;
        r.app.color_action("version_add", &r.ctx.clone());
        assert!(r.app.timeline.get(a).unwrap().versions.is_empty());
    }

    #[test]
    fn stills_wipe_against_the_picture() {
        let (mut r, [a, ..]) = color_rig("wipe");
        // Stills keep their bigger picture beside a saved project.
        let (id, _) = r.app.library.create("Wipes").unwrap();
        r.app.open = Some(id.clone());
        r.app.panels.scopes = false;
        r.step(vec![key(egui::Key::W, egui::Modifiers::CTRL | egui::Modifiers::COMMAND)]);
        assert!(!r.app.desk.wipe.on, "nothing to wipe with yet");
        r.app.grab_still(&crate::grade::Grade { saturation: 0.0, ..Default::default() });
        let kept = r.app.library.still(&id, r.app.stills[0].file).expect("the bigger picture is on disk");
        assert!(kept.width > 400 && kept.rgba.len() == kept.width * kept.height * 4, "{}", kept.width);
        let grade = r.app.grade_of(a);
        r.step(vec![key(egui::Key::W, egui::Modifiers::CTRL | egui::Modifiers::COMMAND)]);
        assert!(r.app.desk.wipe.on && r.app.still_sel == Some(0));
        (0..3).for_each(|_| r.step(vec![]));
        let img = r.picture();
        let spot = |x: f32, y: f32| egui::pos2(img.left() + x * img.width(), img.top() + y * img.height());
        r.drag(spot(0.7, 0.5), spot(0.25, 0.5));
        assert!((r.app.desk.wipe.at - 0.25).abs() < 0.02, "{}", r.app.desk.wipe.at);
        // Over a window the drag is the window's, unless it starts on the split.
        r.app.set_grade(a, crate::grade::Grade { window: Some(crate::grade::Window::new(true)), ..Default::default() });
        r.app.color_tab = 2;
        r.step(vec![]);
        r.drag(spot(0.52, 0.56), spot(0.62, 0.56));
        assert!((r.app.desk.wipe.at - 0.25).abs() < 0.02 && r.app.grade_of(a).window.unwrap().shape.center[0] > 0.55);
        r.drag(spot(0.25, 0.5), spot(0.5, 0.5));
        assert!((r.app.desk.wipe.at - 0.5).abs() < 0.02 && grade.is_identity());
        r.step(vec![key(egui::Key::W, egui::Modifiers::CTRL | egui::Modifiers::COMMAND)]);
        assert!(!r.app.desk.wipe.on);
        r.app.open = None;
    }

    #[test]
    fn windows_are_dragged_where_they_were_tracked_to() {
        let (mut r, [a, ..]) = color_rig("handles");
        let shape = crate::comp::Shape { center: [0.4, 0.5], size: [0.5, 0.4], softness: 0.1, ..Default::default() };
        // Moved a tenth of the picture to the right on every frame.
        let track = [(0, [1.0, 0.0, 0.1, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0])].into();
        r.app.set_grade(a, crate::grade::Grade { saturation: 0.0, window: Some(crate::grade::Window { shape, ellipse: true, track }), ..Default::default() });
        r.app.panels.scopes = false;
        r.app.color_tab = 2;
        (0..3).for_each(|_| r.step(vec![]));
        let t0 = std::time::Instant::now();
        while r.app.timeline_mon.frame.is_none() {
            assert!(t0.elapsed().as_secs() < 10, "no picture");
            r.step(vec![]);
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        (0..5).for_each(|_| r.step(vec![]));
        let img = r.picture();
        let spot = |x: f32, y: f32| egui::pos2(img.left() + x * img.width(), img.top() + y * img.height());
        let now = |r: &Rig| r.app.grade_of(a).window.unwrap().shape;
        let undo = r.app.undo.len();
        // Away from every handle, but inside.
        r.drag(spot(0.55, 0.55), spot(0.65, 0.45));
        let s = now(&r);
        assert!((s.center[0] - 0.5).abs() < 0.01 && (s.center[1] - 0.4).abs() < 0.01 && s.size == [0.5, 0.4], "{s:?}");
        // Its right edge, 0.1 further right than the shape says.
        let edge = 0.6 + 0.25 * img.height() / img.width();
        r.drag(spot(edge, 0.4), spot(edge + 0.05, 0.4));
        let s = now(&r);
        assert!((s.size[0] - 0.5 - 0.1 * img.width() / img.height()).abs() < 0.02 && s.size[1] == 0.4, "{s:?}");
        assert_eq!(r.app.undo.len(), undo + 2, "each drag is one step");
        r.drag(spot(0.05, 0.05), spot(0.2, 0.1));
        assert_eq!(now(&r), s, "outside it nothing moves");
    }

    #[test]
    fn qualifier_pickers_work_in_the_viewer() {
        let (mut r, [a, ..]) = color_rig("qualify");
        r.app.set_grade(a, crate::grade::Grade { temperature: 1.0, more: vec![Default::default()], ..Default::default() });
        r.app.panels.scopes = false;
        (r.app.color_node, r.app.color_tab, r.app.color_pick) = (1, 1, Some(super::grading::Pick::Set));
        let t0 = std::time::Instant::now();
        while !r.app.desk.has_input() {
            assert!(t0.elapsed().as_secs() < 10, "no input picture");
            r.step(vec![]);
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        (0..5).for_each(|_| r.step(vec![]));
        let img = r.picture();
        let spot = |x: f32| egui::pos2(img.left() + x * img.width(), img.center().y);
        let q = |r: &Rig| r.app.grade_of(a).more[0].qualifier.clone().unwrap();
        let undo = r.app.undo.len();
        r.drag(spot(0.1), spot(0.12));
        let first = q(&r);
        assert!(first.lum[1] - first.lum[0] < 0.2 && r.app.undo.len() == undo + 1 && r.app.color_pick.is_some(), "just what was dragged over, and the picker stays: {first:?}");
        r.app.color_pick = Some(super::grading::Pick::Add);
        r.drag(spot(0.12), spot(0.15));
        let wide = q(&r);
        assert!(wide.lum[1] > first.lum[1] + 0.02 && wide.lum[0] <= first.lum[0], "{first:?} {wide:?}");
        // The white balance picker works once, on the node's input, then hands back to the qualifier's.
        r.app.color_pick = Some(super::grading::Pick::Balance);
        r.drag(spot(0.3), spot(0.3));
        assert!(r.app.grade_of(a).more[0].temperature < -0.5 && r.app.color_pick == Some(super::grading::Pick::Set), "{}", r.app.grade_of(a).more[0].temperature);
        assert_eq!(q(&r), wide);
        r.step(vec![key(egui::Key::H, egui::Modifiers::SHIFT | egui::Modifiers::ALT)]);
        assert!(r.app.color_highlight && r.app.desk.matte);
        r.step(vec![key(egui::Key::H, egui::Modifiers::SHIFT)]);
        assert!(r.app.color_highlight && !r.app.desk.matte, "from white on black to the usual kind");
        r.step(vec![key(egui::Key::H, egui::Modifiers::SHIFT)]);
        assert!(!r.app.color_highlight);
        // Looking at every tool changes nothing.
        let grade = r.app.grade_of(a);
        for (tab, shows) in [(0, "Curves"), (1, "Qualifier"), (2, "Window"), (3, "Smart Mask"), (4, "Key Output Gain"), (5, "Red Output")] {
            r.app.color_tab = tab;
            r.step(vec![]);
            assert!(tab == 0 || !r.find_all(shows).is_empty(), "{shows}");
        }
        assert_eq!(r.app.grade_of(a), grade);
    }

    #[test]
    fn parallel_and_layer_nodes_work_in_the_panel() {
        use crate::grade::Join;
        let (mut r, [a, ..]) = color_rig("groups");
        let node = |saturation: f32| crate::grade::Grade { saturation, ..Default::default() };
        r.app.set_grade(a, crate::grade::Grade { more: vec![node(0.2)], ..node(0.9) });
        r.step(vec![]);
        let undo = r.app.undo.len();
        let sats = |r: &Rig| r.app.grade_of(a).nodes().map(|n| (n.saturation * 10.0) as i32).collect::<Vec<_>>();
        let joins = |r: &Rig| r.app.grade_of(a).nodes().map(|n| n.join).collect::<Vec<_>>();
        r.app.color_node = 0;
        r.step(vec![key(egui::Key::P, egui::Modifiers::ALT)]);
        r.step(vec![]);
        assert_eq!((sats(&r), joins(&r), r.app.color_node, r.app.undo.len()), (vec![9, 10, 2], vec![Join::Serial, Join::Parallel, Join::Serial], 1, undo + 1));
        // Another beside it, as a layer: the group stays of one kind.
        r.step(vec![key(egui::Key::L, egui::Modifiers::ALT)]);
        r.step(vec![]);
        assert_eq!(joins(&r), [Join::Serial, Join::Parallel, Join::Parallel, Join::Serial]);
        // No tile lies on another.
        let g = r.app.grade_of(a);
        let at: Vec<egui::Pos2> = g.nodes().enumerate().map(|(i, n)| super::color::node_pos(n, i).into()).collect();
        for (i, p) in at.iter().enumerate() {
            assert!(at[..i].iter().all(|q| (p.x - q.x).abs() >= 96.0 || (p.y - q.y).abs() >= 72.0), "{at:?}");
        }
        assert_eq!(r.app.node_pictures(&r.ctx.clone(), Some(a), &g).len(), 4);
        // A serial node goes after the whole group, "before" goes in front of it.
        r.app.color_node = 1;
        r.app.color_action("add_node", &r.ctx.clone());
        r.step(vec![]);
        assert_eq!((r.app.color_node, r.app.grade_of(a).group(0)), (3, 0..3));
        r.app.color_node = 2;
        r.app.color_action("node_before", &r.ctx.clone());
        r.step(vec![]);
        assert_eq!((r.app.color_node, r.app.grade_of(a).group(1), sats(&r)), (0, 1..4, vec![10, 9, 10, 10, 10, 2]));
        // The mixer's menu turns it into layers.
        r.app.color_pan = egui::vec2(-100.0, 0.0);
        r.step(vec![]);
        let at = r.find("+");
        r.drag_with(egui::PointerButton::Secondary, at, at);
        let at = r.find("Turn into Layers");
        r.drag(at, at);
        assert_eq!(joins(&r)[2..4], [Join::Layer(Default::default()); 2]);
        // A branch dropped on the wire before the group becomes a serial node there.
        let tiles: Vec<egui::Pos2> = r.app.grade_of(a).nodes().enumerate().map(|(i, n)| super::color::node_pos(n, i).into()).collect();
        let first = r.find_all("01").into_iter().find(|p| p.x > 1000.0 && p.y < 400.0).unwrap() + vec2(35.0, -27.0);
        let middle = |i: usize| first + (tiles[i] - tiles[0]);
        r.drag(middle(2), middle(0) + (middle(1) - middle(0)) / 2.0);
        assert_eq!((r.app.color_node, r.app.grade_of(a).group(0), r.app.grade_of(a).group(1), r.app.grade_of(a).group(2)), (1, 0..1, 1..2, 2..4), "{}", r.app.status);
    }

    #[test]
    fn node_tiles_switch_rename_and_go_into_wires() {
        let (mut r, [a, ..]) = color_rig("tiles");
        let node = |saturation: f32| crate::grade::Grade { saturation, ..Default::default() };
        r.app.set_grade(a, crate::grade::Grade { more: vec![node(0.2), node(0.0)], ..node(0.9) });
        r.step(vec![]);
        // The tile's own number, not the strip's.
        let tile = |r: &mut Rig, name: &str| r.find_all(name).into_iter().find(|p| p.x > 1000.0 && p.y < 400.0).unwrap();
        let undo = r.app.undo.len();
        let at = tile(&mut r, "02");
        r.drag(at, at);
        let g = r.app.grade_of(a);
        assert_eq!((g.more[0].off, r.app.undo.len()), (true, undo + 1));
        // Node 3 dropped on the wire from 1 to 2.
        let middle = |p: egui::Pos2| p + vec2(35.0, -27.0);
        let (one, two, three) = (middle(tile(&mut r, "01")), middle(tile(&mut r, "02")), middle(tile(&mut r, "03")));
        r.drag(three, one.lerp(two, 0.5));
        let sats = |r: &Rig| r.app.grade_of(a).nodes().map(|n| (n.saturation * 10.0) as i32).collect::<Vec<_>>();
        assert_eq!((sats(&r), r.app.color_node, r.app.undo.len()), (vec![9, 0, 2], 1, undo + 2));
        // Dropped elsewhere it only moves.
        let at = middle(tile(&mut r, "03"));
        r.drag(at, at + vec2(0.0, 72.0));
        assert_eq!(sats(&r), [9, 0, 2]);
        // A double-click names it; typing doesn't fire shortcuts.
        let at = middle(tile(&mut r, "01"));
        r.step(vec![egui::Event::PointerMoved(at)]);
        for pressed in [true, false, true, false] {
            r.step(vec![egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() }]);
        }
        r.step(vec![]);
        r.step(vec![egui::Event::Text("Sky".into()), key(egui::Key::D, egui::Modifiers::SHIFT)]);
        r.step(vec![key(egui::Key::Enter, egui::Modifiers::NONE)]);
        r.step(vec![]);
        assert!(r.app.grade_of(a).label == "Sky" && !r.app.grade_bypass && r.app.desk.naming.is_none(), "{:?}", r.app.grade_of(a).label);
        // The small pictures: as each node leaves it, and with the whole grade in the strip.
        assert_eq!(r.app.node_pictures(&r.ctx.clone(), Some(a), &r.app.grade_of(a)).len(), 3);
        let plain = r.app.media[0].thumb.as_ref().unwrap().id();
        assert_ne!(r.app.strip_picture(&r.ctx.clone(), a, &mut 1).unwrap().id(), plain);
    }

    #[test]
    fn color_page_shortcuts_work() {
        use egui::{Key, Modifiers};
        let (mut r, [a, b, _]) = color_rig("keys");
        let (ctrl, shift, alt) = (Modifiers::COMMAND, Modifiers::SHIFT, Modifiers::ALT);
        let press = |r: &mut Rig, k: Key, m: Modifiers| {
            r.step(vec![key(k, m)]);
            r.step(vec![]);
        };
        // Up and Down go from clip to clip.
        press(&mut r, Key::ArrowDown, Modifiers::NONE);
        assert_eq!(r.app.look_clip(), Some(b));
        press(&mut r, Key::ArrowUp, Modifiers::NONE);
        assert_eq!(r.app.look_clip(), Some(a));
        // Nodes, by their saturation in tenths; each key is one undo step.
        r.app.set_grade(a, crate::grade::Grade { saturation: 0.1, ..Default::default() });
        r.step(vec![]);
        let nodes = |r: &Rig| r.app.grade_of(a).nodes().map(|n| (n.saturation * 10.0) as i32).collect::<Vec<_>>();
        let undo = r.app.undo.len();
        press(&mut r, Key::S, shift);
        assert_eq!((nodes(&r), r.app.color_node), (vec![10, 1], 0));
        press(&mut r, Key::K, alt);
        press(&mut r, Key::Q, alt);
        assert_eq!((nodes(&r), r.app.color_node, r.app.color_tab, r.app.undo.len()), (vec![10, 1, 10, 10], 3, 2, undo + 3));
        assert!(!r.app.grade_of(a).more[2].window.as_ref().unwrap().ellipse);
        // Every tile has its own place.
        let g = r.app.grade_of(a);
        let mut places: Vec<_> = g.nodes().enumerate().map(|(i, n)| n.pos.map_or(48 + i as i32 * 120, |p| p[0] as i32)).collect();
        places.dedup();
        assert_eq!(places.len(), 4, "{places:?}");
        press(&mut r, Key::Quote, shift | alt);
        assert_eq!(r.app.color_node, 0, "round from the last to the first");
        press(&mut r, Key::Semicolon, shift | alt);
        press(&mut r, Key::Delete, Modifiers::NONE);
        assert_eq!((nodes(&r), r.app.color_node), (vec![10, 1, 10], 2));
        let off = |r: &Rig| r.app.grade_of(a).nodes().map(|n| n.off).collect::<Vec<_>>();
        press(&mut r, Key::D, ctrl);
        assert_eq!(off(&r), [false, false, true]);
        press(&mut r, Key::D, alt);
        assert_eq!(off(&r), [true; 3]);
        press(&mut r, Key::D, alt);
        assert_eq!(off(&r), [false; 3]);
        press(&mut r, Key::Home, ctrl | shift);
        assert_eq!(nodes(&r), [10; 3]);
        press(&mut r, Key::Home, ctrl);
        assert_eq!(r.app.grade_of(a), Default::default());
        press(&mut r, Key::Delete, Modifiers::NONE);
        assert!(r.app.status.contains("Shift+Home"), "{}", r.app.status);
        press(&mut r, Key::H, shift);
        press(&mut r, Key::D, shift);
        assert!(r.app.color_highlight && r.app.grade_bypass && r.app.timeline_mon.playhead == 0);
        // The same commands from the menu.
        let at = r.find("Color");
        r.drag(at, at);
        let at = r.find("Append Node");
        r.drag(at, at);
        assert_eq!(nodes(&r).len(), 2);
    }

    #[test]
    fn panels_work_end_to_end() {
        use crate::timeline::{ClipRef, Format, Kind, SEC};
        let dir = std::env::temp_dir().join("rustcut-test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("panels.mp4");
        crate::export::tests::make_clip(&path, 2);
        let mut r = Rig::new(&dir.join("panels-library"));
        r.app.import(vec![path], super::Then::Append);
        let t0 = std::time::Instant::now();
        r.app.page = super::Page::Color;
        while r.app.timeline_mon.frame.is_none() {
            assert!(t0.elapsed().as_secs() < 20, "no picture: {}", r.app.status);
            r.step(vec![]);
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let clip = ClipRef { kind: Kind::Video, track: 0, start: 0 };
        let click = |r: &mut Rig, text: &str| {
            let at = r.find(text);
            r.drag(at, at);
        };

        // A still keeps the grade and gives it back, once per undo step, and is saved with the project.
        let look = crate::grade::Grade { shadows: 0.5, boost: 0.3, ..Default::default() };
        r.app.set_grade(clip, look.clone());
        r.step(vec![]);
        r.app.grab_still(&look);
        r.app.set_grade(clip, Default::default());
        r.step(vec![]);
        click(&mut r, "Still 1");
        click(&mut r, "Apply Grade");
        assert_eq!(r.app.grade_of(clip), look, "{}", r.app.status);
        r.app.undo();
        assert_eq!(r.app.grade_of(clip), Default::default());
        assert!(r.app.edited() && r.app.to_project().stills.len() == 1);

        // The Add Node shortcut: a serial node on the Color page, the node menu on the Compose page.
        let alt_s = || egui::Event::Key { key: egui::Key::S, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::ALT };
        let undo = r.app.undo.len();
        r.step(vec![alt_s()]);
        r.step(vec![]);
        assert_eq!((r.app.grade_of(clip).more.len(), r.app.color_node, r.app.undo.len()), (1, 1, undo + 1));
        r.app.undo();
        assert_eq!(r.app.grade_of(clip).more.len(), 0);
        r.app.page = super::Page::Compose;
        r.app.comp_sel = None;
        r.step(vec![]);
        r.app.comp_sel = r.app.comp_of(clip).nodes.iter().find(|n| n.op == crate::comp::Op::MediaIn).map(|n| n.id);
        r.step(vec![alt_s()]);
        r.step(vec![]);
        click(&mut r, "Filter");
        click(&mut r, "Sharpen");
        let comp = r.app.comp_of(clip);
        let new = comp.node(r.app.comp_sel.unwrap()).unwrap();
        assert!(comp.nodes.len() == 3 && new.inputs[0].is_some() && r.app.node_menu.is_none(), "{:?}", comp.nodes);
        assert!(comp.nodes.iter().any(|n| n.op == crate::comp::Op::MediaOut && n.inputs[0] == Some(new.id)));

        // Wires find their input when let go anywhere on a node; Ctrl+T swaps a merge's inputs; Shift+drag takes
        // a node out of its wires and drops it into another.
        let mut c = comp.clone();
        let [media, out] = [crate::comp::Op::MediaIn, crate::comp::Op::MediaOut].map(|op| c.nodes.iter().find(|n| n.op == op).unwrap().id);
        let sharpen = new.id;
        let merge_op = crate::comp::Op::catalog().into_iter().find(|(_, op)| op.label() == "Merge").unwrap().1;
        let merge = c.add(merge_op, [288.0, 192.0]);
        r.app.set_comp(clip, c);
        r.step(vec![]);
        r.step(vec![]);
        let inputs = |r: &Rig, id: u32| r.app.comp_of(clip).node(id).unwrap().inputs.clone();
        // By its tile: a selected node's name is in the inspector too, further right.
        let node = |r: &mut Rig, name: &str| r.find_all(name).into_iter().min_by(|a, b| a.x.total_cmp(&b.x)).unwrap();
        let half = vec2(72.0, 0.0); // from a node's middle to its output
        for from in ["Sharpen1", "MediaIn"] {
            let (a, b) = (node(&mut r, from) + half, node(&mut r, "Merge1") + vec2(40.0, 6.0));
            r.drag(a, b);
        }
        assert_eq!(inputs(&r, merge), [Some(sharpen), Some(media), None]);
        let ctrl_t = egui::Event::Key { key: egui::Key::T, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::COMMAND };
        let at = node(&mut r, "Merge1");
        r.drag(at, at);
        let undo = r.app.undo.len();
        r.step(vec![ctrl_t]);
        r.step(vec![]);
        assert_eq!((inputs(&r, merge), r.app.undo.len()), (vec![Some(media), Some(sharpen), None], undo + 1));
        r.app.undo();
        r.step(vec![]);
        let home = node(&mut r, "Sharpen1");
        let wire = node(&mut r, "MediaIn").lerp(node(&mut r, "MediaOut"), 0.5);
        r.step(vec![egui::Event::ModifiersChanged(egui::Modifiers::SHIFT)]);
        r.drag(home, home + vec2(0.0, 96.0));
        assert_eq!((inputs(&r, sharpen)[0], inputs(&r, out)[0], inputs(&r, merge)[0]), (None, Some(media), Some(media)));
        let (undo, at) = (r.app.undo.len(), node(&mut r, "Sharpen1"));
        r.drag(at, wire);
        r.step(vec![egui::Event::ModifiersChanged(egui::Modifiers::NONE)]);
        assert_eq!((inputs(&r, sharpen)[0], inputs(&r, out)[0], r.app.undo.len()), (Some(media), Some(sharpen), undo + 1));

        // The volume line over the waveform: a drag is one undo step, a double-click goes back to 0 dB.
        r.app.page = super::Page::Edit;
        r.step(vec![]);
        r.step(vec![]);
        let name = r.find_all("panels.mp4").into_iter().max_by(|a, b| a.y.total_cmp(&b.y)).unwrap();
        let row = egui::Rect::from_min_max(egui::pos2(0.0, name.y + 11.0 - 70.0), egui::pos2(1600.0, name.y + 11.0));
        let line = |db: f32| egui::pos2(name.x, super::edit::volume_line(row, db).unwrap().0);
        let undo = r.app.undo.len();
        let volume = |r: &Rig| r.app.timeline.audio[0].clips[0].volume;
        let gains_at = |r: &Rig, t: i64| r.app.timeline_program().audio[0][0].volume_keys.value(t);
        r.drag(line(0.0), line(-12.0));
        assert!((volume(&r) + 12.0).abs() < 1.0 && r.app.undo.len() == undo + 1, "{}", volume(&r));
        assert_eq!(r.app.timeline.audio[0].clips[0].start, 0, "the clip stays where it is");
        let at = line(volume(&r));
        r.step(vec![egui::Event::PointerMoved(at)]);
        for pressed in [true, false, true, false] {
            r.step(vec![egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() }]);
        }
        assert_eq!(volume(&r), 0.0);

        // Camera Shake from the inspector, with motion blur on, whose shutter can be switched off; one undo step each.
        let steps = r.app.undo.len();
        let had = r.app.selection.clone();
        r.app.selection = vec![clip];
        r.step(vec![]);
        let over = r.find("Transform");
        let wheel = || egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta: vec2(0.0, -3000.0), phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Unknown, modifiers: Default::default() };
        let shutter = |r: &Rig| r.app.comp_of(clip).nodes.iter().find(|n| n.op.label() == "Camera Shake").map(|n| n.shutter);
        let bottom = |r: &mut Rig| {
            r.step(vec![egui::Event::PointerMoved(over)]);
            r.step(vec![wheel()]);
            (0..20).for_each(|_| r.step(vec![]));
        };
        bottom(&mut r);
        click(&mut r, "Add");
        assert_eq!((shutter(&r), r.app.undo.len()), (Some(crate::comp::SHUTTER), steps + 1));
        bottom(&mut r);
        let blur = *r.find_all("Motion Blur").last().unwrap();
        r.drag(blur, blur);
        assert_eq!((shutter(&r), r.app.undo.len()), (Some(0), steps + 2));
        r.app.undo();
        r.app.undo();
        assert_eq!(shutter(&r), None);
        r.app.selection = had;
        r.step(vec![]);

        // Alt+click puts keyframes on it. A key drags both ways, the line between two moves both, Delete removes one.
        let clip = |r: &Rig| r.app.timeline.audio[0].clips[0].clone();
        let keys = |r: &Rig| clip(r).volume_keys.keys.iter().map(|k| (k.t, k.v)).collect::<Vec<_>>();
        let alt = |on| egui::Event::ModifiersChanged(if on { egui::Modifiers::ALT } else { egui::Modifiers::NONE });
        let undo = r.app.undo.len();
        let x0 = super::edit::header_w(1600.0);
        let pps = r.app.pps as f32;
        let at = |secs: f32, db: f32| egui::pos2(x0 + secs * pps, line(db).y);
        for secs in [0.5, 1.5] {
            r.step(vec![alt(true)]);
            r.drag(at(secs, 0.0), at(secs, 0.0));
            r.step(vec![alt(false)]);
        }
        assert_eq!((keys(&r).iter().map(|k| k.1).collect::<Vec<_>>(), r.app.undo.len()), (vec![0.0, 0.0], undo + 2));
        assert!(!r.app.timeline.solo.0, "Alt on the line doesn't unlink the clip");
        r.drag(at(1.5, 0.0), at(1.0, -20.0));
        let k = keys(&r);
        assert!((k[1].0 - SEC).abs() < SEC / 20 && (k[1].1 + 20.0).abs() < 1.5 && k[0].1 == 0.0 && r.app.undo.len() == undo + 3, "{k:?}");
        let mid = clip(&r).volume_at(SEC * 3 / 4);
        assert!((mid + 10.0).abs() < 1.5, "{mid}");
        r.drag(at(0.75, mid), at(0.75, mid - 10.0));
        let low = keys(&r);
        assert!(low[0].1 < -4.0 && low[1].1 < k[1].1 - 5.0 && low[0].0 == k[0].0, "{low:?}");
        let to = at(low[1].0 as f32 / SEC as f32, low[1].1);
        r.drag(to, to);
        r.app.delete_selected(true);
        assert_eq!((keys(&r), r.app.timeline.audio[0].clips.len()), (low[..1].to_vec(), 1));
        let left = keys(&r)[0];
        assert!(gains_at(&r, left.0) == Some(left.1), "playback gets the keys");
        while r.app.undo.len() > undo {
            r.app.undo();
        }
        assert!(keys(&r).is_empty() && volume(&r) == 0.0);

        // The fader: one undo step a drag, and the sound follows it.
        r.app.page = super::Page::Sound;
        r.step(vec![]);
        r.step(vec![]);
        let undo = r.app.undo.len();
        let knob = {
            // Under the track's dB box, where 0 dB sits.
            let head = r.find_all("A1").into_iter().max_by(|a, b| a.x.total_cmp(&b.x)).unwrap();
            (0..60).map(|k| egui::pos2(head.x - 8.0, head.y + 140.0 + k as f32 * 6.0)).collect::<Vec<_>>()
        };
        r.drag(knob[10], knob[20]);
        let db = r.app.timeline.audio[0].volume;
        assert!(db < -1.0 && r.app.undo.len() == undo + 1, "{db}");
        let gains = |r: &super::App| r.timeline.audio_pieces().iter().flatten().map(|p| p.volume).collect::<Vec<_>>();
        assert!(gains(&r.app).iter().any(|v| *v == db), "{:?}", gains(&r.app));
        r.app.undo();
        assert_eq!(r.app.timeline.audio[0].volume, 0.0);

        // Renders queue under a free name in the chosen folder, without a file dialog.
        r.app.page = super::Page::Deliver;
        r.app.prefs.render_dir = Some(dir.clone());
        r.app.render_name = "panels: out".into();
        r.step(vec![]);
        click(&mut r, "Add to Render Queue");
        click(&mut r, "Add to Render Queue");
        assert_eq!(r.app.jobs.len(), 2, "{}", r.app.status);
        r.find("panels_ out.mp4");
        r.find("panels_ out (2).mp4");

        // A tall picture: the viewer is the full-height column on the right.
        r.app.timeline.format = Some(Format { width: 1080, height: 1920, fps: (30, 1) });
        r.app.page = super::Page::Color;
        r.app.panels.scopes = false;
        r.app.timeline_mon.playhead = SEC;
        r.step(vec![]);
        r.step(vec![]);
        let play = r.picture();
        assert!(play.left() > 1600.0 * 0.75 && play.right() > 1580.0, "{play:?}");
        for page in super::PAGES.map(|p| p.0) {
            r.app.page = page;
            r.app.panels.mixer = [true; 2];
            r.app.panels.metadata = true;
            r.app.panels.comp_strip = true;
            r.step(vec![]);
            r.step(vec![]);
        }
    }

    /// Smart Mask from the pointer to the finished file: draw over a thing on the Color page, track it, grade only
    /// it, undo, save; then the same mask as a Compose node.
    #[test]
    fn smart_mask_works_end_to_end() {
        smart_mask_works(false);
    }

    #[test]
    fn best_smart_mask_works_end_to_end() {
        smart_mask_works(true);
    }

    fn smart_mask_works(best: bool) {
        use crate::comp::Op;
        use crate::smart::{self, tests::scene};
        use crate::timeline::{ClipRef, Kind, SEC};
        if !smart::Kit::of(best).installed() {
            return eprintln!("the model isn't installed: skipped");
        }
        let dir = std::env::temp_dir().join("rustcut-test");
        std::fs::create_dir_all(&dir).unwrap();
        let name = if best { "smart-best" } else { "smart" };
        let path = dir.join(name).with_extension("mp4");
        let (w, h) = (640, 360);
        let made = path.clone();
        std::thread::spawn(move || smart::tests::clip(&made, w, h, 12)).join().unwrap();
        let mut r = Rig::new(&dir.join(format!("{name}-library")));
        r.app.prefs.smart_best = best;
        fn wait(r: &mut Rig, what: &str, done: fn(&super::App) -> bool) {
            let t0 = std::time::Instant::now();
            while !done(&r.app) {
                assert!(t0.elapsed().as_secs() < 90, "{what} never finished: {}", r.app.status);
                r.step(vec![]);
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            r.step(vec![]);
        }
        r.app.import(vec![path], super::Then::Append);
        wait(&mut r, "the import", |a| !a.timeline.is_empty());
        let clip = ClipRef { kind: Kind::Video, track: 0, start: 0 };
        r.app.page = super::Page::Color;
        r.app.color_tab = 3;
        r.app.panels.scopes = false; // bigger than the viewer in a window this small
        r.app.timeline_mon.playhead = 5 * SEC / 30;
        wait(&mut r, "the frame", |a| a.timeline_mon.frame.is_some());
        let undo = r.app.undo.len();

        // Draw down the ball in the viewer (the biggest picture on screen).
        let img = r.picture();
        let at = |p: [f32; 2]| egui::pos2(img.left() + p[0] / w as f32 * img.width(), img.top() + p[1] / h as f32 * img.height());
        let (_, c, rad) = scene(w, h, 5);
        r.drag(at([c[0], c[1] - rad * 0.7]), at([c[0], c[1] + rad * 0.7]));
        assert!(r.app.track_job.is_some(), "{}", r.app.status);
        wait(&mut r, "the selection", |a| a.track_job.is_none());
        let mask = |r: &Rig| r.app.grade_of(clip).smart.unwrap_or_default();
        assert_eq!((mask(&r).strokes.len(), mask(&r).masks.len(), r.app.undo.len()), (1, 1, undo + 1), "{}", r.app.status);

        let button = r.find("Track Clip");
        r.drag(button, button);
        let mut seen = Vec::new(); // when each mask arrived, for the speed (cargo test -- --nocapture)
        while r.app.track_job.is_some() {
            let n = mask(&r).masks.len();
            if seen.last().is_none_or(|s: &(usize, std::time::Instant)| s.0 < n) {
                seen.push((n, std::time::Instant::now()));
            }
            assert!(seen[0].1.elapsed().as_secs() < 90, "tracking never finished: {}", r.app.status);
            r.step(vec![]);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        r.step(vec![]);
        if let [_, first, .., last] = &seen[..] {
            println!("tracking, {name}: {:.0} ms a frame", (last.1 - first.1).as_secs_f64() * 1e3 / (last.0 - first.0) as f64);
        }
        assert_eq!((mask(&r).masks.len(), r.app.undo.len()), (12, undo + 2), "{}", r.app.status);
        assert!(mask(&r).masks.values().all(|m| crate::matte::of(m).is_some() == best), "fine edges on every frame, or on none");
        let hit = |k: &[f32], f: usize| {
            let (_, c, rad) = scene(w, h, f);
            smart::tests::overlap(k, w, c, rad)
        };
        for (f, (t, _)) in mask(&r).masks.iter().enumerate() {
            let k = hit(&mask(&r).coverage(*t, w, h, |_| 0.0).unwrap(), f);
            assert!(k > 0.93, "frame {f}: {k}");
        }

        // A correction further on: Take Away over the background, then tracking on from there keeps the ball.
        r.app.timeline_mon.playhead = 9 * SEC / 30;
        r.step(vec![]);
        r.app.smart_add = false;
        let (_, c9, rad9) = scene(w, h, 9);
        r.drag(at([c9[0], c9[1] + rad9 * 1.4]), at([c9[0] + 20.0, c9[1] + rad9 * 1.4]));
        wait(&mut r, "the correction", |a| a.track_job.is_none());
        assert!(mask(&r).strokes.iter().any(|s| !s.add), "{}", r.app.status);
        r.app.smart_add = true;
        let button = r.find("Forward");
        r.drag(button, button);
        wait(&mut r, "tracking on", |a| a.track_job.is_none());
        assert_eq!(mask(&r).masks.len(), 12, "corrected in place: {}", r.app.status);
        for (f, (t, _)) in mask(&r).masks.iter().enumerate() {
            let k = hit(&mask(&r).coverage(*t, w, h, |_| 0.0).unwrap(), f);
            assert!(k > 0.93, "after the correction, frame {f}: {k}");
        }

        // The grade changes the ball alone, in the finished file too.
        let mut g = r.app.grade_of(clip);
        g.saturation = 0.0;
        g.gain[3] = -0.9;
        r.app.set_grade(clip, g);
        r.step(vec![]);
        let (program, out) = (r.app.timeline_program(), dir.join(format!("{name}-out.mp4")));
        let check = |program: crate::player::Program, out: std::path::PathBuf, dark_ball: bool| {
            std::thread::spawn(move || {
                let set = crate::export::Settings { sound: crate::export::Sound::None, ..Default::default() };
                crate::export::export(&program, &out, &set, &Default::default(), &Default::default()).unwrap();
                crate::mf::init_thread().unwrap();
                let mut d = crate::decode::Decoder::open(&out, None, crate::decode::VideoOut::Rgb { max_width: w as u32 }, false).unwrap();
                for f in 0..12 {
                    let s = d.read(crate::decode::VIDEO).unwrap().unwrap();
                    let px = d.to_rgba(&s).unwrap();
                    let (_, c, rad) = scene(w, h, f);
                    let bright = |x: f32, y: f32| px[(y as usize * w + x as usize) * 4 + 1];
                    let (ball, back) = (bright(c[0], c[1] - rad * 0.4), bright(c[0], c[1] + rad * 1.3));
                    assert!(if dark_ball { ball < 40 && back > 60 } else { ball > 40 && back < 25 }, "frame {f}: ball {ball}, background {back}");
                }
            })
            .join()
            .unwrap();
        };
        check(program, out.clone(), true);

        // Saved with the project.
        let (tl, id, ctx) = (r.app.timeline.clone(), r.app.open.clone().unwrap(), r.ctx.clone());
        assert!(r.app.close_project(&ctx));
        r.app.open_project(&id, &ctx);
        assert_eq!(r.app.timeline, tl);

        // As a node: the ball cut out over black, drawn and tracked on the Compose page.
        r.app.set_grade(clip, Default::default());
        let mut comp = r.app.comp_of(clip);
        let node = comp.add(Op::Smart(Default::default()), [0.0; 2]);
        let input = comp.nodes[0].id;
        comp.insert_after(input, node);
        r.app.set_comp(clip, comp);
        r.app.page = super::Page::Compose;
        r.app.comp_sel = Some(node);
        r.app.timeline_mon.playhead = 5 * SEC / 30;
        r.app.timeline_mon.frame = None;
        wait(&mut r, "the frame", |a| a.timeline_mon.frame.is_some());
        let img = r.picture();
        let at = |p: [f32; 2]| egui::pos2(img.left() + p[0] / w as f32 * img.width(), img.top() + p[1] / h as f32 * img.height());
        r.drag(at([c[0], c[1] - rad * 0.7]), at([c[0], c[1] + rad * 0.7]));
        wait(&mut r, "the selection", |a| a.track_job.is_none());
        let button = r.find("Track Clip");
        r.drag(button, button);
        wait(&mut r, "tracking", |a| a.track_job.is_none());
        let Op::Smart(m) = &r.app.comp_of(clip).node(node).unwrap().op.clone() else { panic!() };
        assert_eq!(m.masks.len(), 12, "{}", r.app.status);
        check(r.app.timeline_program(), out, false);
    }
}
