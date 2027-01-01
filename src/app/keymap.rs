//! Keyboard shortcuts: every action with its bindings, built-in and saved presets, and the Keyboard
//! page of the Settings window. Bindings are strings like "Ctrl+Shift+Z" (egui key names), kept in
//! `<library>/keymap.json`.

use std::collections::BTreeMap;
use std::path::Path;

use eframe::egui::{self, Align2, Color32, FontId, Key, KeyboardShortcut, Modifiers, Rect, RichText, Sense, Stroke, StrokeKind, pos2, vec2};
use serde::{Deserialize, Serialize};

use super::{ACCENT, Page};
use super::widgets::{round_fill, round_stroke};

/// Actions that work even while typing in a text box. Not the pages: Shift+4 is how you type a $.
pub const GLOBAL: &[&str] = &["save", "import", "settings"];

/// (id, label, default bindings). The order is the order shown in the window.
pub const ACTIONS: &[(&str, &str, &[&str])] = &[
    ("save", "Save Project", &["Ctrl+S"]),
    ("import", "Import Media", &["Ctrl+I"]),
    ("export_still", "Export Current Frame as Still", &[]),
    ("settings", "Settings", &["Ctrl+Comma"]),
    ("undo", "Undo", &["Ctrl+Z"]),
    ("redo", "Redo", &["Ctrl+Shift+Z", "Ctrl+Y"]),
    ("page.media", "Media Page", &["Shift+2"]),
    ("page.edit", "Edit Page", &["Shift+4"]),
    ("page.compose", "Compose Page", &["Shift+5"]),
    ("page.color", "Color Page", &["Shift+6"]),
    ("page.sound", "Sound Page", &["Shift+7"]),
    ("page.deliver", "Deliver Page", &["Shift+8"]),
    ("play", "Play / Pause", &["Space"]),
    ("prev_frame", "Previous Frame", &["Left"]),
    ("next_frame", "Next Frame", &["Right"]),
    ("start", "Go to Start", &["Home"]),
    ("end", "Go to End", &["End"]),
    ("prev_second", "Back One Second", &["Shift+Left"]),
    ("next_second", "Forward One Second", &["Shift+Right"]),
    ("prev_edit", "Previous Edit", &["Up"]),
    ("next_edit", "Next Edit", &["Down"]),
    ("prev_gap", "Previous Gap", &["Ctrl+Alt+Semicolon"]),
    ("next_gap", "Next Gap", &["Ctrl+Alt+Quote"]),
    ("clip_first", "First Frame of Clip", &["Semicolon"]),
    ("clip_last", "Last Frame of Clip", &["Quote"]),
    ("loop", "Loop Playback", &["Ctrl+L", "Ctrl+Slash"]),
    ("play_around", "Play Around Playhead", &["Slash"]),
    ("play_in_out", "Play In to Out", &["Alt+Slash"]),
    ("goto_time", "Go to Timecode", &["Equals"]),
    ("mark_in", "Mark In", &["I"]),
    ("mark_out", "Mark Out", &["O"]),
    ("clear_marks", "Clear In and Out", &["Alt+X"]),
    ("clear_in", "Clear In", &["Alt+I"]),
    ("clear_out", "Clear Out", &["Alt+O"]),
    ("goto_in", "Go to In", &["Shift+I"]),
    ("goto_out", "Go to Out", &["Shift+O"]),
    ("mark_clip", "Mark Clip", &["X"]),
    ("mark_selection", "Mark Selection", &["Shift+A"]),
    ("marker", "Add or Edit Marker", &["M"]),
    ("marker_new", "Add Marker and Edit It", &["Ctrl+M"]),
    ("marker_edit", "Edit Marker", &["Shift+M"]),
    ("marker_delete", "Delete Marker", &["Alt+M"]),
    ("prev_marker", "Previous Marker", &["Shift+Up"]),
    ("next_marker", "Next Marker", &["Shift+Down"]),
    ("shuttle_back", "Play Backward / Faster", &["J"]),
    ("shuttle_stop", "Stop", &["K"]),
    ("shuttle_forward", "Play Forward / Faster", &["L"]),
    ("cut", "Cut Clips or Nodes", &["Ctrl+X"]),
    ("ripple_cut", "Ripple Cut", &["Ctrl+Shift+X"]),
    ("copy", "Copy Clips or Nodes", &["Ctrl+C"]),
    ("paste", "Paste Clips at Playhead, or Nodes", &["Ctrl+V"]),
    ("paste_insert", "Paste Insert", &["Ctrl+Shift+V"]),
    ("paste_attributes", "Paste Attributes", &["Alt+V"]),
    ("copy_comp", "Copy Composition", &[]),
    ("paste_comp", "Paste Composition", &[]),
    ("clip_duration", "Change Clip Duration", &["Ctrl+D"]),
    ("match_frame", "Match Frame", &["F"]),
    ("freeze", "Freeze Frame", &["Shift+R"]),
    ("zoom_fit", "Zoom to Fit", &["Shift+Z"]),
    ("zoom_in", "Zoom Timeline In", &["Ctrl+Equals", "Ctrl+Plus"]),
    ("zoom_out", "Zoom Timeline Out", &["Ctrl+Minus"]),
    ("poster", "Set Poster Frame", &["Ctrl+P"]),
    ("clear_poster", "Clear Poster Frame", &["Alt+P"]),
    ("cinema", "Full-Screen Viewer", &["Ctrl+F"]),
    ("transform_box", "Transform Handles in the Viewer", &["Shift+Backtick"]),
    ("insert", "Insert Edit", &["F9"]),
    ("overwrite", "Overwrite Edit", &["F10"]),
    ("append", "Append to End", &["Shift+F12"]),
    ("replace", "Replace Edit", &["F11"]),
    ("on_top", "Place on Top", &["F12"]),
    ("ripple_overwrite", "Ripple Overwrite", &["Shift+F10"]),
    ("fit_to_fill", "Fit to Fill", &["Shift+F11"]),
    ("split", "Split at Playhead", &["Ctrl+B", "Ctrl+Backslash"]),
    ("trim_start", "Trim Start to Playhead", &["Q"]),
    ("trim_end", "Trim End to Playhead", &["W"]),
    ("extend_edit", "Extend Edit to Playhead", &["E"]),
    ("select_edit", "Select Nearest Edit Point", &["V"]),
    ("edit_side", "Edit Point: Both Sides, Before, After", &["U"]),
    ("nudge_left", "Nudge One Frame Left", &["Comma"]),
    ("nudge_right", "Nudge One Frame Right", &["Period"]),
    ("nudge_left_5", "Nudge Five Frames Left", &["Shift+Comma"]),
    ("nudge_right_5", "Nudge Five Frames Right", &["Shift+Period"]),
    ("transcribe", "Transcribe Speech", &[]),
    ("new_compound", "New Compound Clip", &[]),
    ("open_compound", "Open Compound Clip", &[]),
    ("decompose", "Decompose Compound Clip in Place", &[]),
    ("join", "Join Clips", &["Alt+Backslash"]),
    ("swap_left", "Swap Clips Towards Left", &["Ctrl+Shift+Comma"]),
    ("swap_right", "Swap Clips Towards Right", &["Ctrl+Shift+Period"]),
    ("dest_up", "Video Destination Up", &["Ctrl+Alt+Up"]),
    ("dest_down", "Video Destination Down", &["Ctrl+Alt+Down"]),
    ("move_up", "Move Clips a Track Up", &["Alt+Up"]),
    ("move_down", "Move Clips a Track Down", &["Alt+Down"]),
    ("add_transition", "Add Transition", &["Ctrl+T"]),
    ("add_transition_video", "Add Video Transition Only", &["Alt+T"]),
    ("add_transition_audio", "Add Audio Transition Only", &["Shift+T"]),
    ("delete", "Delete (Leave Gap)", &["Backspace"]),
    ("ripple_delete", "Ripple Delete", &["Delete"]),
    ("close_gaps", "Delete Gaps", &[]),
    ("toggle_clip", "Enable / Disable Clip", &["D"]),
    ("select_all", "Select All", &["Ctrl+A"]),
    ("deselect", "Deselect All", &["Ctrl+Shift+A"]),
    ("select_at", "Select Clip or Gap at Playhead", &["Shift+V"]),
    ("select_forward_track", "Select Clips Forward on This Track", &["Y"]),
    ("select_forward", "Select Clips Forward on All Tracks", &["Alt+Y"]),
    ("select_backward", "Select Clips Backward on All Tracks", &[]),
    ("select_tool", "Selection Tool", &["A"]),
    ("blade_tool", "Blade Tool", &["B"]),
    ("trim_tool", "Trim Tool", &["T"]),
    ("snapping", "Snapping", &["N"]),
    ("add_node", "Add Node (Compose, Color)", &["Alt+S"]),
    ("find_node", "Find and Add Node (Compose)", &["Shift+Space"]),
    ("swap_inputs", "Swap Node Inputs (Compose)", &["Ctrl+T"]),
    ("node_before", "Add Node Before (Color)", &["Shift+S"]),
    ("node_append", "Append Node (Color)", &["Alt+K"]),
    ("node_parallel", "Add Parallel Node (Color)", &["Alt+P"]),
    ("node_layer", "Add Layer Node (Color)", &["Alt+L"]),
    ("node_circle", "Add Node with Circle Window (Color)", &["Alt+C"]),
    ("node_rect", "Add Node with Rectangle Window (Color)", &["Alt+Q"]),
    ("node_toggle", "Enable / Disable Node (Color)", &["Ctrl+D"]),
    ("auto_color", "Auto Color (Color)", &[]),
    ("nodes_toggle", "Enable / Disable All Nodes (Color)", &["Alt+D"]),
    ("light_red_up", "Printer Light Red +1 (Color)", &["Alt+R"]),
    ("light_red_down", "Printer Light Red -1 (Color)", &["Shift+Alt+R"]),
    ("light_green_up", "Printer Light Green +1 (Color)", &["Alt+G"]),
    ("light_green_down", "Printer Light Green -1 (Color)", &["Shift+Alt+G"]),
    ("light_blue_up", "Printer Light Blue +1 (Color)", &["Alt+B"]),
    ("light_blue_down", "Printer Light Blue -1 (Color)", &["Shift+Alt+B"]),
    ("light_up", "Printer Lights Brighter (Color)", &["Alt+Equals"]),
    ("light_down", "Printer Lights Darker (Color)", &["Alt+Minus"]),
    ("node_prev", "Previous Node (Color)", &["Shift+Alt+Semicolon", "Shift+Alt+Colon"]),
    ("node_next", "Next Node (Color)", &["Shift+Alt+Quote"]),
    ("alpha_output", "Add / Remove Alpha Output (Color)", &[]),
    ("node_reset", "Reset Node (Color)", &["Shift+Home"]),
    ("grades_reset_keep", "Reset Grades, Keep Nodes", &["Ctrl+Shift+Home"]),
    ("grades_reset", "Reset All Grades and Nodes", &["Ctrl+Home"]),
    ("highlight", "Highlight (Color)", &["Shift+H"]),
    ("highlight_bw", "Highlight in Black and White (Color)", &["Shift+Alt+H"]),
    ("bypass", "Bypass Grades", &["Shift+D"]),
    ("grab_still", "Grab Still", &["Ctrl+Alt+G"]),
    ("wipe", "Wipe with a Still (Color)", &["Ctrl+W"]),
    ("wipe_invert", "Swap the Wipe's Sides (Color)", &["Shift+Alt+W"]),
    ("still_prev", "Previous Still (Color)", &["Ctrl+Alt+P"]),
    ("still_next", "Next Still (Color)", &["Ctrl+Alt+N"]),
    ("version_add", "Add Colour Version (Color)", &[]),
    ("version_prev", "Previous Colour Version (Color)", &["Ctrl+B"]),
    ("version_next", "Next Colour Version (Color)", &["Ctrl+N"]),
    ("grade_prior1", "Apply Grade from One Clip Prior", &["Equals"]),
    ("grade_prior2", "Apply Grade from Two Clips Prior", &["Minus"]),
    ("view_left", "Show Node in Left Viewer (Compose)", &["1"]),
    ("view_right", "Show Node in Right Viewer (Compose)", &["2"]),
    ("prev_key", "Previous Keyframe", &["OpenBracket"]),
    ("next_key", "Next Keyframe", &["CloseBracket"]),
    ("key_smooth", "Make Selected Keys Smooth (Compose)", &["Shift+S"]),
    ("key_linear", "Make Selected Keys Linear (Compose)", &["Shift+L"]),
    ("bypass_node", "Bypass Nodes (Compose)", &["Ctrl+P"]),
    ("rename_node", "Rename Node (Compose)", &["F2"]),
    ("select_nodes", "Select All Nodes (Compose)", &["Ctrl+A"]),
];

/// The pages an action works on; None is all of them. Two actions that never share a page may share a key.
pub fn pages(id: &str) -> Option<&'static [Page]> {
    Some(match id {
        "split" | "goto_time" | "extend_edit" | "select_edit" | "edit_side" | "marker" | "marker_new" | "marker_edit" | "marker_delete" | "insert" | "overwrite" | "append" | "replace" | "on_top" | "ripple_overwrite" | "fit_to_fill" | "toggle_clip" | "select_forward" | "select_backward" | "select_tool" | "blade_tool" | "snapping"
        | "add_transition" | "add_transition_video" | "add_transition_audio" | "transform_box" | "ripple_cut" | "paste_insert" | "paste_attributes" | "clip_duration" | "trim_start" | "trim_end" | "trim_tool" | "nudge_left" | "nudge_right" | "match_frame" | "freeze" | "prev_marker" | "next_marker"
        | "prev_gap" | "next_gap" | "close_gaps" | "clip_first" | "clip_last" | "mark_selection" | "nudge_left_5" | "nudge_right_5" | "join" | "transcribe" | "new_compound" | "open_compound" | "decompose" | "swap_left" | "swap_right" | "dest_up" | "dest_down" | "move_up" | "move_down" | "select_at" | "select_forward_track" => &[Page::Edit, Page::Sound],
        "zoom_in" | "zoom_out" => &[Page::Edit, Page::Sound, Page::Deliver],
        "mark_clip" => &[Page::Edit, Page::Sound, Page::Media],
        // The timeline, or on the pages without one that zooms the viewer.
        "zoom_fit" => &[Page::Edit, Page::Sound, Page::Compose, Page::Media, Page::Color],
        "cinema" => &[Page::Media, Page::Edit, Page::Color, Page::Sound, Page::Deliver],
        "delete" | "ripple_delete" => &[Page::Edit, Page::Sound, Page::Compose, Page::Media, Page::Color],
        "add_node" => &[Page::Compose, Page::Color],
        "select_all" => &[Page::Media, Page::Edit, Page::Color, Page::Sound],
        "deselect" => &[Page::Media, Page::Edit, Page::Color, Page::Sound, Page::Compose],
        "poster" | "clear_poster" => &[Page::Media, Page::Edit, Page::Sound],
        "copy_comp" | "paste_comp" => &[Page::Edit, Page::Compose],
        "cut" => &[Page::Edit, Page::Sound, Page::Compose],
        "copy" | "paste" => &[Page::Edit, Page::Sound, Page::Compose, Page::Color],
        "prev_edit" | "next_edit" => &[Page::Edit, Page::Sound, Page::Color],
        "prev_key" | "next_key" => &[Page::Edit, Page::Sound, Page::Compose],
        "grade_prior1" | "grade_prior2" | "node_before" | "node_append" | "node_parallel" | "node_layer" | "node_circle" | "node_rect" | "auto_color" | "node_toggle" | "nodes_toggle" | "node_prev" | "node_next" | "alpha_output" | "node_reset" | "grades_reset_keep"
        | "grades_reset" | "highlight" | "highlight_bw" | "bypass" | "grab_still" | "wipe" | "wipe_invert" | "still_prev" | "still_next"
        | "light_red_up" | "light_red_down" | "light_green_up" | "light_green_down" | "light_blue_up" | "light_blue_down" | "light_up" | "light_down"
        | "version_add" | "version_prev" | "version_next" => &[Page::Color],
        "find_node" | "swap_inputs" | "view_left" | "view_right" | "key_smooth" | "key_linear" | "bypass_node" | "rename_node" | "select_nodes" => &[Page::Compose],
        _ => return None,
    })
}

fn meet(a: &str, b: &str) -> bool {
    match (pages(a), pages(b)) {
        (Some(a), Some(b)) => a.iter().any(|p| b.contains(p)),
        _ => true,
    }
}

pub type Binds = BTreeMap<String, Vec<String>>;

pub const BUILTIN: &[&str] = &["Default", "Classic NLE"];

/// A built-in preset's bindings.
pub fn builtin(name: &str) -> Option<Binds> {
    let mut b: Binds = ACTIONS.iter().map(|(id, _, d)| (id.to_string(), d.iter().map(|s| s.to_string()).collect())).collect();
    match name {
        "Default" => {}
        // Common conventions from other editors: V/C tools, Ctrl+K split, ,/. edits, Shift+Delete ripple.
        "Classic NLE" => {
            for (id, keys) in [
                ("select_tool", &["V"][..]),
                ("select_edit", &[]),
                ("blade_tool", &["C"]),
                ("split", &["Ctrl+K"]),
                ("insert", &["Comma"]),
                ("overwrite", &["Period"]),
                ("nudge_left", &["Alt+Left"]),
                ("nudge_right", &["Alt+Right"]),
                ("delete", &["Delete", "Backspace"]),
                ("ripple_delete", &["Shift+Delete"]),
                ("snapping", &["S"]),
                ("toggle_clip", &["Shift+E"]),
                ("select_forward", &["A"]),
                ("select_backward", &["Shift+A"]),
                ("select_forward_track", &["Alt+A"]),
                ("mark_selection", &["Slash"]),
                ("play_around", &["Shift+K"]),
                ("nudge_left_5", &["Shift+Alt+Left"]),
                ("nudge_right_5", &["Shift+Alt+Right"]),
            ] {
                b.insert(id.into(), keys.iter().map(|s| s.to_string()).collect());
            }
        }
        _ => return None,
    }
    Some(b)
}

pub fn parse(s: &str) -> Option<KeyboardShortcut> {
    let mut mods = Modifiers::NONE;
    let mut parts: Vec<&str> = s.split('+').collect();
    // A bare "+" key ends in an empty part.
    let key = if s.ends_with("++") || s == "+" { "+" } else { parts.pop()? };
    for m in parts.iter().filter(|p| !p.is_empty()) {
        match *m {
            "Ctrl" => mods = mods | Modifiers::COMMAND,
            "Shift" => mods = mods | Modifiers::SHIFT,
            "Alt" => mods = mods | Modifiers::ALT,
            _ => return None,
        }
    }
    Some(KeyboardShortcut::new(mods, Key::from_name(key)?))
}

pub fn format(m: Modifiers, key: Key) -> String {
    let mut s = String::new();
    for (on, name) in [(m.command || m.ctrl, "Ctrl+"), (m.shift, "Shift+"), (m.alt, "Alt+")] {
        if on {
            s.push_str(name);
        }
    }
    s + key.name()
}

/// Take the presses of `k` out of the events; true if there were any. egui's own call overlooks an extra Shift or Alt, so
/// Shift+D would be D on the pages where Shift+D is nothing. Only signs may need Shift: on some keyboards that's how
/// they are typed.
fn take(events: &mut Vec<egui::Event>, k: &KeyboardShortcut) -> bool {
    use Key::*;
    let sign = matches!(k.logical_key, Colon | Comma | Backslash | Slash | Pipe | Questionmark | Exclamationmark | OpenBracket | CloseBracket | OpenCurlyBracket | CloseCurlyBracket | Backtick | Minus | Period | Plus | Equals | Semicolon | Quote);
    let before = events.len();
    events.retain(|e| match e {
        egui::Event::Key { key, pressed: true, modifiers: m, .. } => {
            !(*key == k.logical_key && m.cmd_ctrl_matches(k.modifiers) && m.alt == k.modifiers.alt && (m.shift == k.modifiers.shift || sign && m.shift))
        }
        _ => true,
    });
    events.len() < before
}

/// On Windows egui hands Ctrl+C, Ctrl+X, Ctrl+V (and Shift+Delete, Shift+Insert) over as clipboard events instead of key
/// presses. Add the key presses back, so they can be shortcuts like any other.
fn clipboard_keys(events: &mut Vec<egui::Event>, modifiers: Modifiers) {
    let keys: Vec<Key> = (events.iter())
        .filter_map(|e| match e {
            egui::Event::Copy => Some(Key::C),
            egui::Event::Cut if modifiers.shift && !modifiers.command => Some(Key::Delete),
            egui::Event::Cut => Some(Key::X),
            egui::Event::Paste(_) if modifiers.shift && !modifiers.command => Some(Key::Insert),
            egui::Event::Paste(_) | egui::Event::PasteImage(_) => Some(Key::V),
            _ => None,
        })
        .collect();
    events.extend(keys.into_iter().map(|key| egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }));
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Keymap {
    /// The preset the bindings started from (a built-in or a saved name).
    pub preset: String,
    pub binds: Binds,
    /// Presets the user saved.
    #[serde(default)]
    pub saved: BTreeMap<String, Binds>,
    /// The on-screen keyboard's layout, one of `LAYOUTS` (empty: the first).
    #[serde(default)]
    pub layout: String,
}

impl Default for Keymap {
    fn default() -> Self {
        Self { preset: "Default".into(), binds: builtin("Default").unwrap(), saved: BTreeMap::new(), layout: String::new() }
    }
}

impl Keymap {
    pub fn load(root: &Path) -> Self {
        let mut k: Keymap = std::fs::read(root.join("keymap.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        k.update();
        k.fill();
        k
    }

    /// Default keys that have changed since the bindings were saved change along, where nobody touched them.
    fn update(&mut self) {
        const WAS: &[(&str, &str)] = &[("select_forward", "Y"), ("select_backward", "Alt+Y"), ("split", "Ctrl+B"), ("loop", "Ctrl+L")];
        if self.preset == "Default" && !self.binds.contains_key("select_forward_track") && WAS.iter().all(|(id, key)| self.binds.get(*id).is_none_or(|b| b == &[*key])) {
            WAS.iter().for_each(|(id, _)| drop(self.binds.remove(*id)));
        }
    }

    /// Actions the bindings don't know yet (added since they were saved) get their preset's keys, except
    /// ones already in use.
    fn fill(&mut self) {
        let defaults = builtin(&self.preset).unwrap_or_else(|| builtin("Default").unwrap());
        for (id, keys) in defaults {
            if !self.binds.contains_key(&id) {
                let free = keys.into_iter().filter(|k| !self.binds.iter().any(|(o, b)| b.contains(k) && meet(&id, o))).collect();
                self.binds.insert(id, free);
            }
        }
    }

    pub fn save(&self, root: &Path) {
        let _ = std::fs::create_dir_all(root);
        let _ = crate::project::write_atomic(&root.join("keymap.json"), &serde_json::to_vec_pretty(self).unwrap_or_default());
    }

    /// The first binding of `id`, for menus.
    pub fn label(&self, id: &str) -> String {
        self.binds.get(id).and_then(|b| b.first()).cloned().unwrap_or_default()
    }

    /// Actions whose shortcut was pressed this frame (consumed), longer chords first so Ctrl+Shift+Z
    /// isn't taken by Ctrl+Z. `active` says which actions apply right now.
    pub fn pressed(&self, ctx: &egui::Context, active: impl Fn(&str) -> bool) -> Vec<String> {
        if !ctx.egui_wants_keyboard_input() {
            ctx.input_mut(|i| clipboard_keys(&mut i.events, i.modifiers));
        }
        let mut all: Vec<(KeyboardShortcut, &String)> = (self.binds.iter())
            .filter(|(id, _)| active(id))
            .flat_map(|(id, b)| b.iter().filter_map(|s| parse(s)).map(move |k| (k, id)))
            .collect();
        all.sort_by_key(|(k, _)| std::cmp::Reverse(k.modifiers.command as u8 + k.modifiers.shift as u8 + k.modifiers.alt as u8));
        let mut out = Vec::new();
        for (k, id) in all {
            if ctx.input_mut(|i| take(&mut i.events, &k)) && !out.contains(id) {
                out.push(id.clone());
            }
        }
        out
    }

    /// Other actions already using `binding`.
    fn clashes(&self, id: &str, binding: &str) -> Vec<&'static str> {
        ACTIONS.iter().filter(|(a, ..)| *a != id && meet(a, id) && self.binds.get(*a).is_some_and(|b| b.iter().any(|x| x == binding))).map(|(_, l, _)| *l).collect()
    }
}

/// The page's state: which action is waiting for a key, and the name to save a preset under.
#[derive(Default)]
pub struct Editor {
    pub capturing: Option<String>,
    pub name: String,
    /// Search text: part of a name, or keys ("ctrl+b").
    search: String,
    /// Show only what this exact shortcut does.
    find: Option<String>,
    /// Ctrl, Shift and Alt held down on the on-screen keyboard.
    held: Modifiers,
}

/// `Editor::capturing` while the search, not an action, waits for a key.
const FIND: &str = "";

/// On-screen keyboard layouts: the character keys of the four rows. Ones egui has no name for can't be bound.
const LAYOUTS: &[(&str, [&str; 4])] = &[
    ("QWERTY", ["`1234567890-=", "qwertyuiop[]\\", "asdfghjkl;'", "zxcvbnm,./"]),
    ("QWERTZ", ["^1234567890ß´", "qwertzuiopü+#", "asdfghjklöä", "yxcvbnm,.-"]),
    ("AZERTY", ["²1234567890)=", "azertyuiop^$*", "qsdfghjklmù", "wxcvbn,;:!"]),
    ("Dvorak", ["`1234567890[]", "',.pyfgcrl/=\\", "aoeuidhtns-", ";qjkxbmwvz"]),
];

/// How well an action fits a search: 0 its shortcut is just that, 1 its name or shortcut has it, None not at all.
fn score(label: &str, binds: &[String], search: &str) -> Option<u8> {
    let q = search.trim().to_lowercase();
    // "ctrl + b", "Ctrl+B" and "b ctrl" are the same keys; a last "+" is one being typed, or the key.
    let words: Vec<&str> = q.split([' ', '+']).filter(|w| !w.is_empty()).collect();
    let keys = |b: &String| -> Vec<[String; 2]> {
        let Some(k) = parse(b) else { return Vec::new() };
        let m = [(k.modifiers.command, "ctrl"), (k.modifiers.shift, "shift"), (k.modifiers.alt, "alt")];
        let key = [k.logical_key.name().to_lowercase(), k.logical_key.symbol_or_name().to_lowercase()];
        m.into_iter().filter(|m| m.0).map(|m| [m.1.to_string(), m.1.to_string()]).chain([key]).collect()
    };
    let is = |b: &String, fits: fn(&str, &str) -> bool| {
        let k = keys(b);
        !words.is_empty() && words.iter().all(|w| k.iter().any(|names| names.iter().any(|n| fits(n, w))))
    };
    if binds.iter().any(|b| keys(b).len() == words.len() && is(b, |n, w| n == w)) {
        Some(0)
    } else {
        (label.to_lowercase().contains(&q) || binds.iter().any(|b| is(b, |n, w| n.starts_with(w)))).then_some(1)
    }
}

/// The on-screen keyboard. Ctrl, Shift and Alt stay down until clicked again or a key is; returns the
/// shortcut a click finished. Keys that do something with what's held are tinted.
fn keyboard(ui: &mut egui::Ui, k: &Keymap, ed: &mut Editor) -> Option<String> {
    let rows = LAYOUTS.iter().find(|l| l.0 == k.layout).unwrap_or(&LAYOUTS[0]).1;
    // (face, key name, width in keys); no key name: a gap or a key that can't be bound.
    type Cap = (String, Option<&'static str>, f32);
    let named = |face: &str, w: f32| -> Cap { (face.to_string(), Key::from_name(face).map(Key::name), w) };
    let gap = |w: f32| -> Cap { (String::new(), None, w) };
    let chars = |r: &str| -> Vec<Cap> {
        r.chars().map(|c| { let c = if c.is_ascii() { c.to_ascii_uppercase() } else { c }.to_string(); (c.clone(), Key::from_name(&c).map(Key::name), 1.0) }).collect()
    };
    let hold = |face: &str, w: f32| -> Cap { (face.to_string(), None, w) };
    let mut top = vec![("Esc".to_string(), Some(Key::Escape.name()), 1.0)];
    for (i, f) in (1..=12).enumerate() {
        if i % 4 == 0 {
            top.push(gap(2.0 / 3.0));
        }
        top.push(named(&format!("F{f}"), 1.0));
    }
    let nav = |keys: [Cap; 3]| std::iter::once(gap(0.4)).chain(keys).collect::<Vec<_>>();
    let page = |face: &str, key: Key| -> Cap { (face.to_string(), Some(key.name()), 1.0) };
    let mut last = chars(rows[1]);
    last.last_mut().unwrap().2 = 1.5;
    let board: [Vec<Cap>; 6] = [
        top,
        [chars(rows[0]), vec![named("Backspace", 2.0)], nav([page("Ins", Key::Insert), named("Home", 1.0), page("PgUp", Key::PageUp)])].concat(),
        [vec![named("Tab", 1.5)], last, nav([page("Del", Key::Delete), named("End", 1.0), page("PgDn", Key::PageDown)])].concat(),
        [vec![hold("Caps", 1.75)], chars(rows[2]), vec![named("Enter", 2.25)]].concat(),
        [vec![hold("Shift", 2.25)], chars(rows[3]), vec![hold("Shift", 2.75)], nav([gap(1.0), named("Up", 1.0), gap(1.0)])].concat(),
        [vec![hold("Ctrl", 1.5), hold("Win", 1.25), hold("Alt", 1.25), named("Space", 7.0), hold("Alt", 1.25), hold("Win", 1.25), hold("Ctrl", 1.5)], nav([named("Left", 1.0), named("Down", 1.0), named("Right", 1.0)])].concat(),
    ];
    // Real modifier keys count too, while they're down.
    let real = ui.input(|i| i.modifiers);
    let ctrl = ed.held.command || real.command;
    let mods = Modifiers { alt: ed.held.alt || real.alt, shift: ed.held.shift || real.shift, command: ctrl, ctrl, mac_cmd: false };
    let unit = ui.available_width() / 18.4;
    let height = (unit * 0.82).min(27.0);
    let (rect, _) = ui.allocate_exact_size(vec2(unit * 18.4, height * 6.0 + 4.0), Sense::hover());
    let mut done = None;
    for (y, row) in board.iter().enumerate() {
        let mut x = rect.left();
        for (i, (face, key, w)) in row.iter().enumerate() {
            let r = Rect::from_min_size(pos2(x, rect.top() + y as f32 * height + if y > 0 { 4.0 } else { 0.0 }), vec2(w * unit, height)).shrink(1.5);
            x += w * unit;
            if face.is_empty() {
                continue;
            }
            let down = match face.as_str() {
                "Ctrl" => Some(mods.command),
                "Shift" => Some(mods.shift),
                "Alt" => Some(mods.alt),
                _ => None,
            };
            let combo = key.and_then(Key::from_name).map(|key| format(mods, key));
            let usable = down.is_some() || combo.is_some();
            let does: Vec<&str> = combo.iter().flat_map(|c| ACTIONS.iter().filter(move |(id, ..)| k.binds.get(*id).is_some_and(|b| b.contains(c)))).map(|a| a.1).collect();
            let resp = ui.interact(r, ui.scope_id().with(("key", y, i)), if usable { Sense::click() } else { Sense::hover() });
            let lit = down == Some(true) || combo.is_some() && ed.find == combo;
            let fill = match (lit, does.is_empty()) {
                (true, _) => ACCENT,
                _ if !usable => Color32::from_gray(36),
                (_, false) => Color32::from_rgb(104, 68, 42),
                _ => Color32::from_gray(54),
            };
            let p = ui.painter();
            round_fill(p, r, 5.0, fill);
            if resp.hovered() && usable || resp.has_focus() {
                round_stroke(p, r, 5.0, Stroke::new(1.0, Color32::from_gray(190)), StrokeKind::Inside);
            }
            let size = if face.chars().count() == 1 { 12.0 } else { 9.5 };
            let ink = if lit { Color32::BLACK } else { Color32::from_gray(if usable { 225 } else { 95 }) };
            p.text(r.center(), Align2::CENTER_CENTER, face, FontId::proportional(size), ink);
            resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, usable, lit, face));
            let clicked = resp.clicked();
            if let Some(c) = &combo {
                resp.on_hover_text(if does.is_empty() { format!("{c}: free") } else { format!("{c}: {}", does.join(", ")) });
            }
            if clicked {
                match face.as_str() {
                    "Ctrl" => ed.held.command ^= true,
                    "Shift" => ed.held.shift ^= true,
                    "Alt" => ed.held.alt ^= true,
                    _ => done = combo,
                }
            }
        }
    }
    if done.is_some() {
        ed.held = Modifiers::NONE;
    }
    done
}

/// The Keyboard page of Settings. True if the keymap changed (to be saved).
pub fn panel(ui: &mut egui::Ui, k: &mut Keymap, ed: &mut Editor) -> bool {
    let ctx = ui.ctx().clone();
    let mut changed = false;
    // A key press while waiting binds it (Escape cancels).
    let mut combo = None;
    if ed.capturing.is_some() {
        let hit = ctx.input_mut(|i| {
            clipboard_keys(&mut i.events, i.modifiers);
            i.events.iter().find_map(|e| match e {
                // Ctrl, Shift, Alt and Win alone aren't shortcuts yet: more is coming.
                egui::Event::Key { key, pressed: true, modifiers, .. } if !["Shift", "Control", "Alt", "Super"].iter().any(|m| key.name().starts_with(m)) => Some((*key, *modifiers)),
                _ => None,
            })
        });
        if let Some((key, m)) = hit {
            if key != Key::Escape {
                combo = Some(format(m, key));
            } else {
                ed.capturing = None;
            }
        }
    }
    {
        super::settings::row(ui, "Preset", "Built-in and saved sets of shortcuts", |ui| {
            let mut pick = None;
            egui::ComboBox::from_id_salt("keymap-preset").selected_text(&k.preset).show_ui(ui, |ui| {
                for n in BUILTIN {
                    if ui.selectable_label(k.preset == *n, *n).clicked() {
                        pick = Some((n.to_string(), builtin(n).unwrap()));
                    }
                }
                if !k.saved.is_empty() {
                    ui.separator();
                }
                for (n, b) in &k.saved {
                    if ui.selectable_label(&k.preset == n, n).clicked() {
                        pick = Some((n.clone(), b.clone()));
                    }
                }
            });
            if let Some((n, b)) = pick {
                k.preset = n;
                k.binds = b;
                k.fill();
                changed = true;
            }
            if ui.button("Reset to Preset").on_hover_text("Undo changes since the preset was picked").clicked() {
                if let Some(b) = builtin(&k.preset).or_else(|| k.saved.get(&k.preset).cloned()) {
                    k.binds = b;
                    changed = true;
                }
            }
            let saved = k.saved.contains_key(&k.preset);
            if ui.add_enabled(saved, egui::Button::new("Delete Preset")).clicked() {
                k.saved.remove(&k.preset);
                k.preset = "Default".into();
                changed = true;
            }
        });
        super::settings::row(ui, "Save as preset", "Keep the current shortcuts under a name", |ui| {
            ui.add(egui::TextEdit::singleline(&mut ed.name).hint_text("Preset name").desired_width(180.0));
            let name = ed.name.trim().to_string();
            let ok = !name.is_empty() && !BUILTIN.contains(&name.as_str());
            if ui.add_enabled(ok, egui::Button::new("Save")).clicked() {
                k.saved.insert(name.clone(), k.binds.clone());
                k.preset = name;
                ed.name.clear();
                changed = true;
            }
        });
        super::settings::row(ui, "Keyboard layout", "Of the keyboard below; shortcuts go by what's printed on the key", |ui| {
            let mut at = LAYOUTS.iter().position(|l| l.0 == k.layout).unwrap_or(0);
            let names: Vec<(usize, String)> = LAYOUTS.iter().enumerate().map(|(i, l)| (i, l.0.to_string())).collect();
            if super::settings::choice(ui, "keyboard-layout", &mut at, &names) {
                k.layout = LAYOUTS[at].0.into();
                changed = true;
            }
        });
        ui.add_space(4.0);
        combo = keyboard(ui, k, ed).or(combo);
        // A finished shortcut goes to the action waiting for one; else it's looked up.
        if let Some(s) = combo {
            match ed.capturing.take().filter(|id| id != FIND) {
                Some(id) => {
                    let b = k.binds.entry(id).or_default();
                    if !b.contains(&s) {
                        b.push(s);
                        changed = true;
                    }
                }
                None => {
                    ed.search.clear();
                    ed.find = Some(s).filter(|s| ed.find.as_ref() != Some(s)); // the same again: show all
                }
            }
        }
        let hint = match ed.capturing.as_deref() {
            Some(FIND) => "Press or click the shortcut to look up (Esc cancels)".to_string(),
            Some(id) => format!("Press or click the new shortcut for {} (Esc cancels)", ACTIONS.iter().find(|a| a.0 == id).map_or(id, |a| a.1)),
            None => "Click keys to see what they do. Brown keys are in use with the Ctrl, Shift or Alt that's lit.".to_string(),
        };
        ui.label(RichText::new(hint).small().color(if ed.capturing.is_some() { ACCENT } else { Color32::from_gray(140) }));
        ui.horizontal(|ui| {
            if ui.add(egui::TextEdit::singleline(&mut ed.search).hint_text("Search by name or keys, like split or ctrl+b").desired_width(280.0)).changed() {
                ed.find = None;
            }
            if ui.button("Find by Key").on_hover_text("Press a shortcut to see what it does").clicked() {
                ed.capturing = Some(FIND.into());
            }
            if let Some(f) = ed.find.clone()
                && ui.button(format!("{f}  ×")).on_hover_text("Show every shortcut").clicked()
            {
                ed.find = None;
            }
        });
        ui.separator();
        let mut shown: Vec<(u8, &(&str, &str, &[&str]))> = (ACTIONS.iter())
            .filter_map(|a| {
                let binds = k.binds.get(a.0).map_or(&[][..], |b| b);
                match &ed.find {
                    Some(f) => binds.contains(f).then_some((0, a)),
                    None => score(a.1, binds, &ed.search).map(|s| (s, a)),
                }
            })
            .collect();
        shown.sort_by_key(|s| s.0);
        egui::ScrollArea::vertical().id_salt("shortcuts").auto_shrink(false).show(ui, |ui| {
            if shown.is_empty() {
                ui.weak(ed.find.as_ref().map_or("No shortcut by that name or key".into(), |f| format!("{f} isn't used yet")));
            }
            for (_, (id, label, _)) in shown {
                super::settings::row(ui, label, "", |ui| {
                    let mut remove = None;
                    for (i, b) in k.binds.get(*id).cloned().unwrap_or_default().iter().enumerate() {
                        let clash = k.clashes(id, b);
                        let text = if clash.is_empty() { RichText::new(format!("{b}  ×")) } else { RichText::new(format!("{b}  ×")).color(Color32::from_rgb(235, 110, 90)) };
                        let tip = if clash.is_empty() { "Click to remove".to_string() } else { format!("Also used by {}. Click to remove", clash.join(", ")) };
                        if ui.small_button(text).on_hover_text(tip).clicked() {
                            remove = Some(i);
                        }
                    }
                    if let Some(i) = remove {
                        k.binds.get_mut(*id).unwrap().remove(i);
                        changed = true;
                    }
                    let waiting = ed.capturing.as_deref() == Some(*id);
                    if ui.small_button(if waiting { "Press or click keys…" } else { "+" }).on_hover_text("Add a shortcut").clicked() {
                        ed.capturing = Some(id.to_string());
                    }
                });
            }
        });
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What Windows sends for Ctrl+C, Ctrl+V and Shift+Delete reaches the actions bound to them.
    #[test]
    fn clipboard_shortcuts_reach_their_actions() {
        let classic = Keymap { preset: "Classic NLE".into(), binds: builtin("Classic NLE").unwrap(), saved: BTreeMap::new(), layout: String::new() };
        let mut insert = Keymap::default();
        insert.binds.get_mut("paste").unwrap().push("Shift+Insert".into());
        for (map, event, modifiers, want) in [
            (Keymap::default(), egui::Event::Copy, Modifiers::CTRL | Modifiers::COMMAND, "copy"),
            (Keymap::default(), egui::Event::Cut, Modifiers::CTRL | Modifiers::COMMAND, "cut"),
            (Keymap::default(), egui::Event::Paste("x".into()), Modifiers::CTRL | Modifiers::COMMAND, "paste"),
            (Keymap::default(), egui::Event::Cut, Modifiers::CTRL | Modifiers::COMMAND | Modifiers::SHIFT, "ripple_cut"),
            (Keymap::default(), egui::Event::Paste("x".into()), Modifiers::CTRL | Modifiers::COMMAND | Modifiers::SHIFT, "paste_insert"),
            (classic, egui::Event::Cut, Modifiers::SHIFT, "ripple_delete"),
            (insert, egui::Event::Paste("x".into()), Modifiers::SHIFT, "paste"), // Shift+Insert, not Shift+V
        ] {
            let ctx = egui::Context::default();
            let mut got = Vec::new();
            let input = egui::RawInput { events: vec![egui::Event::ModifiersChanged(modifiers), event], ..Default::default() };
            ctx.run_ui(input, |ui| got.extend(map.pressed(ui.ctx(), |_| true))).textures_delta.clear();
            assert_eq!(got, [want]);
        }
    }

    #[test]
    fn shortcuts_are_found_by_name_and_by_keys() {
        let k = Keymap::default();
        let find = |q: &str| {
            let mut v: Vec<_> = ACTIONS.iter().filter_map(|a| Some((score(a.1, &k.binds[a.0], q)?, a.0))).collect();
            v.sort_by_key(|s| s.0);
            v.into_iter().map(|s| s.1).collect::<Vec<_>>()
        };
        assert_eq!(find("").len(), ACTIONS.len());
        assert_eq!(find("split"), ["split"]);
        for q in ["ctrl+b", "Ctrl + B", "b ctrl"] {
            assert_eq!(find(q)[0], "split", "{q}");
        }
        assert_eq!(find("b")[0], "blade_tool", "the key itself comes before names with the letter");
        assert_eq!((find(",")[0], find("comma")[0]), ("nudge_left", "nudge_left"));
        assert!(find("ctrl+").contains(&"save") && !find("ctrl+").contains(&"play"));
        assert!(find("nothing like it").is_empty());
    }

    /// The on-screen keyboard: every layout has the letters and digits, and clicking Ctrl, then B, looks up or
    /// binds Ctrl+B.
    #[test]
    fn clicking_keys_finds_and_binds_shortcuts() {
        for (name, rows) in LAYOUTS {
            let all = rows.concat().to_ascii_uppercase();
            assert!(('A'..='Z').chain('0'..='9').all(|c| all.matches(c).count() == 1), "{name}");
            assert_eq!(rows.map(|r| r.chars().count()), [13, 13, 11, 10], "{name}");
        }
        assert!(LAYOUTS[0].1.concat().chars().all(|c| Key::from_name(&c.to_uppercase().to_string()).is_some()), "every QWERTY key can be bound");
        let ctx = egui::Context::default();
        let (mut k, mut ed) = (Keymap::default(), Editor::default());
        fn texts(s: &egui::Shape, out: &mut Vec<(String, egui::Pos2)>) {
            match s {
                egui::Shape::Text(t) => out.push((t.galley.text().into(), t.visual_bounding_rect().center())),
                egui::Shape::Vec(v) => v.iter().for_each(|s| texts(s, out)),
                _ => {}
            }
        }
        let frame = |k: &mut Keymap, ed: &mut Editor, events: Vec<egui::Event>| {
            let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(620.0, 600.0))), events, ..Default::default() };
            let mut out = ctx.run_ui(input, |ui| { panel(ui, k, ed); });
            out.textures_delta.clear();
            let mut all = Vec::new();
            out.shapes.iter().for_each(|s| texts(&s.shape, &mut all));
            all
        };
        let click = |k: &mut Keymap, ed: &mut Editor, face: &str| {
            let at = frame(k, ed, vec![]).into_iter().find(|t| t.0 == face).unwrap_or_else(|| panic!("no {face}")).1;
            let press = |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
            frame(k, ed, vec![egui::Event::PointerMoved(at)]);
            frame(k, ed, vec![press(true)]);
            frame(k, ed, vec![press(false)]);
            frame(k, ed, vec![]).into_iter().map(|t| t.0).collect::<Vec<_>>()
        };
        click(&mut k, &mut ed, "Ctrl");
        assert!(ed.held.command);
        let seen = click(&mut k, &mut ed, "B");
        assert_eq!((ed.find.as_deref(), ed.held), (Some("Ctrl+B"), Modifiers::NONE));
        assert!(seen.iter().any(|t| t == "Split at Playhead") && !seen.iter().any(|t| t == "Undo"));
        // With an action waiting, it's bound to it.
        ed.find = None;
        ed.capturing = Some("split".into());
        for key in ["Alt", "Shift", "/"] {
            click(&mut k, &mut ed, key);
        }
        assert_eq!((&k.binds["split"][..], &ed.capturing), (&["Ctrl+B".to_string(), "Ctrl+Backslash".into(), "Shift+Alt+Slash".into()][..], &None));
    }

    /// Shortcuts saved by an older version gain the new actions without taking keys already in use.
    #[test]
    fn old_keymaps_gain_new_actions_without_clashes() {
        let mut k = Keymap::default();
        k.binds.remove("nudge_left");
        k.binds.remove("trim_tool");
        k.binds.remove("swap_inputs"); // Ctrl+T is taken, but only on other pages
        k.binds.insert("insert".into(), vec!["Comma".into()]);
        k.fill();
        assert_eq!((k.binds["nudge_left"].len(), &k.binds["trim_tool"][..]), (0, &["T".to_string()][..]));
        assert_eq!((&k.binds["swap_inputs"][..], k.clashes("swap_inputs", "Ctrl+T").len()), (&["Ctrl+T".to_string()][..], 0));
        // Keys whose default changed follow it, unless someone picked their own.
        let old = |forward: &str| {
            let mut k = Keymap::default();
            for (id, _, _) in ACTIONS.iter().filter(|a| ["select_forward_track", "select_all"].contains(&a.0)) {
                k.binds.remove(*id);
            }
            for (id, key) in [("select_forward", forward), ("select_backward", "Alt+Y"), ("split", "Ctrl+B"), ("loop", "Ctrl+L")] {
                k.binds.insert(id.into(), vec![key.into()]);
            }
            k.update();
            k.fill();
            k
        };
        assert_eq!(old("Y").binds, Keymap::default().binds);
        assert_eq!((old("G").label("select_forward"), old("G").label("split")), ("G".into(), "Ctrl+B".into()));
    }

    #[test]
    fn bindings_round_trip_and_presets_cover_every_action() {
        let k = parse("Ctrl+Shift+Z").unwrap();
        assert_eq!((k.logical_key, k.modifiers), (Key::Z, Modifiers::COMMAND | Modifiers::SHIFT));
        assert_eq!(format(k.modifiers, k.logical_key), "Ctrl+Shift+Z");
        assert_eq!(parse("Shift+2").unwrap().logical_key, Key::Num2);
        assert!(parse("Hyper+Q").is_none());
        for n in BUILTIN {
            let b = builtin(n).unwrap();
            for (id, ..) in ACTIONS {
                for s in &b[*id] {
                    let k = parse(s).unwrap_or_else(|| panic!("{n}: {id} = {s}"));
                    assert_eq!(&format(k.modifiers, k.logical_key), s, "{n}: {id} is saved as it's shown");
                    // One key, one action on a page, in every built-in preset.
                    let others: Vec<_> = ACTIONS.iter().filter(|(o, ..)| o != id && meet(o, id) && b[*o].contains(s)).map(|(o, ..)| *o).collect();
                    assert!(others.is_empty(), "{n}: {s} is bound to {id} and {others:?}");
                }
            }
        }
    }
}
