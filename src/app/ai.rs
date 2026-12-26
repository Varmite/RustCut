//! What AI apps can do in the open project: the tools listed in `mcp::tools`. Every one that changes the timeline is one
//! step of undo, and changes nothing when it fails.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use eframe::egui;
use serde_json::{Map, Value, json};

use super::effects::{What, library};
use super::keymap::{ACTIONS, pages};
use super::{App, Msg, Page, Probe, Then, is_generator, is_made, settings};
use crate::anim::{Curve, Interp};
use crate::comp::{Blend, Op};
use crate::grade::Grade;
use crate::mcp::{Answer, Call, Server, pipe_name};
use crate::srt::Caption;
use crate::text::Text;
use crate::timeline::{Clip, ClipRef, Format, Kind, Marker, SEC};

type Did = Result<Answer, String>;

/// Commands that open a window or wait for typing, which an AI can't answer.
const FOR_PEOPLE: [&str; 12] = ["auto_color", "transcribe", "clip_duration", "import", "export_still", "settings", "goto_time", "marker", "marker_new", "marker_edit", "find_node", "rename_node"];

/// Ticks as the seconds AI apps see.
fn secs(t: i64) -> f64 {
    (t as f64 / SEC as f64 * 1000.0).round() / 1000.0
}

fn done(v: Value) -> Did {
    Ok(Answer::Done(v.to_string()))
}

// ---- what was given --------------------------------------------------------------------------------

fn number(a: &Value, name: &str) -> Result<Option<f64>, String> {
    match &a[name] {
        Value::Null => Ok(None),
        v => v.as_f64().map(Some).ok_or(format!("{name} should be a number")),
    }
}

fn within(a: &Value, name: &str, lo: f64, hi: f64) -> Result<Option<f32>, String> {
    match number(a, name)? {
        Some(v) if v < lo || v > hi => Err(format!("{name} goes from {lo} to {hi}")),
        v => Ok(v.map(|v| v as f32)),
    }
}

fn ticks(a: &Value, name: &str) -> Result<Option<i64>, String> {
    // A day is far longer than any timeline, and far from overflowing.
    Ok(within(a, name, 0.0, 86400.0)?.map(|_| (a[name].as_f64().unwrap_or(0.0) * SEC as f64).round() as i64))
}

fn flag(a: &Value, name: &str) -> Result<Option<bool>, String> {
    match &a[name] {
        Value::Null => Ok(None),
        v => v.as_bool().map(Some).ok_or(format!("{name} should be true or false")),
    }
}

fn word<'a>(a: &'a Value, name: &str) -> Result<Option<&'a str>, String> {
    match &a[name] {
        Value::Null => Ok(None),
        v => v.as_str().map(|s| Some(s.trim())).ok_or(format!("{name} should be text")),
    }
}

/// A list of texts; one by itself counts too.
fn words(a: &Value, name: &str) -> Result<Vec<String>, String> {
    match &a[name] {
        Value::Null => Ok(Vec::new()),
        Value::String(s) => Ok(vec![s.clone()]),
        Value::Array(l) => l.iter().map(|v| v.as_str().map(String::from).ok_or(format!("{name} should be a list of texts"))).collect(),
        _ => Err(format!("{name} should be a list of texts")),
    }
}

fn floats<const N: usize>(v: &Value, name: &str, lo: f32, hi: f32) -> Result<[f32; N], String> {
    let l: Vec<f32> = v.as_array().into_iter().flatten().filter_map(|x| x.as_f64()).map(|x| x as f32).filter(|x| (lo..=hi).contains(x)).collect();
    l.try_into().map_err(|_| format!("{name} should be {N} numbers from {lo} to {hi}"))
}

/// Set an effect's values and colours by name.
fn put_values(op: &mut Op, values: &Value) -> Result<(), String> {
    let Some(values) = values.as_object() else { return if values.is_null() { Ok(()) } else { Err("settings should be values by name".into()) } };
    for (name, v) in values {
        if let Op::Fx(f) = op
            && let Some(i) = f.spec().and_then(|s| s.colors.iter().position(|c| c.0.eq_ignore_ascii_case(name)))
        {
            f.colors.resize(f.colors.len().max(i + 1), [1.0; 4]);
            f.colors[i] = floats(v, name, 0.0, 1.0)?;
            continue;
        }
        let v = v.as_f64().ok_or(format!("{name} should be a number"))? as f32;
        let mut all = op.params();
        let known: Vec<&str> = all.iter().map(|p| p.name).collect();
        let Some(p) = all.iter_mut().find(|p| p.name.eq_ignore_ascii_case(name)) else { return Err(format!("There's no setting {name:?}; there are {known:?}")) };
        if !p.range.contains(&v) {
            return Err(format!("{name} goes from {} to {}", p.range.start(), p.range.end()));
        }
        *p.value = v;
    }
    Ok(())
}

/// `values` laid over `now`: only these names.
fn merged<T: serde::Serialize + serde::de::DeserializeOwned>(now: &T, values: &Map<String, Value>, names: &[&str]) -> Result<T, String> {
    let mut v = serde_json::to_value(now).map_err(|e| e.to_string())?;
    for (k, x) in values {
        if !names.contains(&k.as_str()) {
            return Err(format!("There's no setting {k:?}; there are {names:?}"));
        }
        v[k] = x.clone();
    }
    serde_json::from_value(v).map_err(|e| format!("That doesn't fit: {e}"))
}

fn values_of(op: &Op) -> Value {
    let mut m: Map<String, Value> = op.values().into_iter().map(|(n, v)| (n.into(), json!((v as f64 * 1000.0).round() / 1000.0))).collect();
    if let Op::Fx(f) = op
        && let Some(s) = f.spec()
    {
        m.extend(s.colors.iter().zip(&f.colors).map(|(c, v)| (c.0.into(), json!(v))));
    }
    m.into()
}

/// The effects among a composition's nodes, not its own parts.
fn is_effect(op: &Op) -> bool {
    !matches!(op, Op::MediaIn | Op::MediaOut | Op::Clip { .. } | Op::Inspector(_) | Op::Text(_))
}

impl App {
    // ---- being asked ----------------------------------------------------------------------------

    /// Switch the connection on or off with its setting, and do what AI apps asked for since the last frame.
    pub(super) fn ai_step(&mut self, ctx: &egui::Context) {
        if self.prefs.ai != self.ai_server.is_some() {
            let (tx, ctx) = (self.tx.clone(), ctx.clone());
            self.ai_server = self.prefs.ai.then(|| {
                Server::new(pipe_name(), move |c| {
                    let _ = tx.send(Msg::Ai(c));
                    ctx.request_repaint();
                })
            });
        }
        // Not in the middle of something the person drags.
        while !ctx.input(|i| i.pointer.any_down()) {
            let Some(Call { tool, args, reply, gone }) = self.ai_calls.pop_front() else { break };
            if !self.prefs.ai || gone.load(Ordering::Relaxed) {
                continue;
            }
            let _ = reply.send(self.ai_do(&tool, &args, ctx).unwrap_or_else(Answer::Wrong));
            ctx.request_repaint();
        }
    }

    pub(super) fn ai_do(&mut self, tool: &str, a: &Value, ctx: &egui::Context) -> Did {
        match tool {
            "get_project" => return self.ai_project(a),
            "list_library" => return ai_library(a),
            "_import" => return self.ai_imported(a),
            "_scenes" if self.scenes.is_some() => return Ok(Answer::Later("_scenes".into(), json!({}))),
            "_scenes" => return done(json!({ "result": self.status })),
            _ => {}
        }
        if self.open.is_none() && tool != "open_project" {
            return Err("No project is open. get_project lists them; open_project opens or makes one.".into());
        }
        if tool == "see_frame" {
            return self.ai_frame(a);
        }
        if self.dialog.is_some() {
            return Err("A window in RustCut is waiting for the person; ask them to close it first.".into());
        }
        if self.track_job.is_some() {
            return Err("RustCut is tracking something in a clip; try again when it's done.".into());
        }
        if let Some(before) = self.look_before.take() {
            self.commit(before);
        }
        self.drag = None; // one left from a page without a timeline would undo this when that page comes back
        self.timeline.solo.0 = false;
        self.status.clear();
        let r = match tool {
            "open_project" => self.ai_open(a, ctx),
            "import_media" => self.ai_import(a),
            "render" => self.ai_render(a, ctx),
            "go_to" => self.ai_go(a),
            "run_command" => self.ai_command(a, ctx),
            "undo" => {
                let redo = flag(a, "redo")? == Some(true);
                let n = within(a, "steps", 1.0, 200.0)?.unwrap_or(1.0) as usize;
                let n = n.min(if redo { self.redo.len() } else { self.undo.len() });
                (0..n).for_each(|_| if redo { self.redo() } else { self.undo() });
                self.selection.clear();
                done(json!({ "steps": n }))
            }
            "set_timeline" => self.ai_timeline(a),
            _ => {
                let mut r = Err(String::new());
                self.one_step(|s| {
                    let before = s.timeline.clone();
                    r = s.ai_edit(tool, a, ctx);
                    if r.is_err() {
                        s.timeline = before;
                        s.selection.clear();
                    }
                });
                r
            }
        };
        if self.status.is_empty() && matches!(r, Ok(Answer::Done(_))) {
            self.status = format!("AI app: {}", tool.replace('_', " "));
        }
        r
    }

    fn ai_edit(&mut self, tool: &str, a: &Value, ctx: &egui::Context) -> Did {
        match tool {
            "add_clip" => self.ai_add_clip(a),
            "add_from_library" => self.ai_add(a),
            "move_clips" => self.ai_move(a),
            "trim_clip" => self.ai_trim(a),
            "split" => self.ai_split(a),
            "delete" => self.ai_delete(a),
            "set_clip" => self.ai_set(a),
            "set_effect" => self.ai_effect(a),
            "animate" => self.ai_animate(a),
            "grade_clips" => self.ai_grade(a),
            "add_marker" => {
                let t = self.ai_time(a, "at")?.ok_or("at is missing")?;
                let i = self.timeline.add_marker(t);
                let m: &mut Marker = &mut self.timeline.markers[i];
                m.len = ticks(a, "length")?.unwrap_or(0);
                m.note = word(a, "note")?.unwrap_or("").into();
                if let Some(n) = word(a, "name")? {
                    m.name = n.into();
                }
                done(json!({ "marker": m.name, "at": secs(t) }))
            }
            "add_subtitles" => {
                let mut all = Vec::new();
                for c in a["captions"].as_array().ok_or("captions should be a list")? {
                    let (Some(start), Some(end), Some(text)) = (ticks(c, "start")?, ticks(c, "end")?, word(c, "text")?) else { return Err("Each caption needs start, end and text".into()) };
                    if end <= start || text.is_empty() {
                        return Err(format!("The caption at {} needs words, and an end after its start", secs(start)));
                    }
                    all.push(Caption { start, end, text: text.into() });
                }
                if all.is_empty() {
                    return Err("There are no captions".into());
                }
                all.sort_by_key(|c| c.start);
                self.lay_captions(all, 0);
                done(json!({ "result": self.status }))
            }
            "auto_edit" => self.ai_auto(a, ctx),
            _ => Err(format!("Unknown tool: {tool}")),
        }
    }

    // ---- names and times ------------------------------------------------------------------------

    /// A time on the timeline, on the nearest frame.
    fn ai_time(&self, a: &Value, name: &str) -> Result<Option<i64>, String> {
        Ok(ticks(a, name)?.map(|t| self.ai_near(t)))
    }

    fn ai_near(&self, t: i64) -> i64 {
        let fps = self.fps();
        fps.snap(t + fps.time_of(1) / 2)
    }

    fn ai_name(&self, r: ClipRef) -> String {
        format!("{}{}@{}", if r.kind == Kind::Video { 'V' } else { 'A' }, r.track + 1, secs(r.start))
    }

    fn ai_ref(&self, name: &str) -> Result<ClipRef, String> {
        let no = || format!("There's no clip {name:?}. Clips are named like V1@12.5; get_project lists them.");
        let (track, at) = name.trim().split_once('@').ok_or_else(no)?;
        let kind = match track.chars().next() {
            Some('V' | 'v') => Kind::Video,
            Some('A' | 'a') => Kind::Audio,
            _ => return Err(no()),
        };
        let track = track[1..].parse::<usize>().ok().and_then(|n| n.checked_sub(1)).ok_or_else(no)?;
        let t = at.parse::<f64>().ok().filter(|t| (0.0..=86400.0).contains(t)).map(|t| (t * SEC as f64).round() as i64).ok_or_else(no)?;
        let clips = &self.timeline.tracks(kind).get(track).ok_or_else(no)?.clips;
        // The names in answers are rounded: a clip that starts there comes before one that ends there.
        let starts = clips.iter().find(|c| (c.start - t).abs() <= SEC / 1000);
        let start = starts.or_else(|| clips.iter().find(|c| c.start <= t && t < c.end())).ok_or_else(no)?.start;
        let r = ClipRef { kind, track, start };
        if self.timeline.linked(r).is_empty() {
            return Err(format!("Track {} is locked; the person can unlock it", self.timeline.track_name(kind, r.track)));
        }
        Ok(r)
    }

    fn ai_refs(&self, a: &Value) -> Result<Vec<ClipRef>, String> {
        let refs = words(a, "clips")?.iter().map(|n| self.ai_ref(n)).collect::<Result<Vec<_>, _>>()?;
        if refs.is_empty() { Err("clips is missing".into()) } else { Ok(refs) }
    }

    /// These clips and all linked to them, of one kind, each once.
    fn ai_group(&self, refs: &[ClipRef], kind: Kind) -> Vec<ClipRef> {
        let mut out: Vec<ClipRef> = Vec::new();
        for r in refs.iter().flat_map(|&r| self.timeline.linked(r)).filter(|r| r.kind == kind) {
            if !out.contains(&r) {
                out.push(r);
            }
        }
        out
    }

    /// Show the person what was changed, and tell the AI how these clips are now.
    fn ai_changed(&mut self, refs: Vec<ClipRef>) -> Did {
        let mut refs: Vec<ClipRef> = refs.into_iter().filter(|r| self.timeline.get(*r).is_some()).collect();
        refs.dedup();
        self.cut_sel = None;
        let clips: Vec<Value> = refs.iter().take(50).map(|&r| self.ai_clip(r)).collect();
        self.selection = refs;
        done(json!({ "clips": clips, "timeline_ends": secs(self.timeline.duration()) }))
    }

    /// Track number `name`, counted from 0: one there is, or the next.
    fn ai_track(&self, a: &Value, name: &str, kind: Kind) -> Result<Option<usize>, String> {
        let n = self.timeline.tracks(kind).len();
        match number(a, name)? {
            None => Ok(None),
            Some(v) if v.fract() == 0.0 && v >= 1.0 && v <= (n + 1).min(16) as f64 => Ok(Some(v as usize - 1)),
            Some(_) => Err(format!("{name} goes from 1 to {}", (n + 1).min(16))),
        }
    }

    // ---- looking --------------------------------------------------------------------------------

    fn ai_clip(&self, r: ClipRef) -> Value {
        let Some(c) = self.timeline.get(r) else { return Value::Null };
        let m = &self.media[c.media];
        let mut v = json!({ "clip": self.ai_name(r), "name": if c.name.is_empty() { &m.name } else { &c.name }, "start": secs(c.start), "end": secs(c.end()) });
        let linked: Vec<String> = self.timeline.linked(r).into_iter().filter(|x| *x != r).map(|x| self.ai_name(x)).collect();
        let mut put = |k: &str, x: Value, on: bool| if on { v[k] = x };
        put("linked", json!(linked), !linked.is_empty());
        if !is_generator(&m.path) {
            let (a, b) = c.file_range();
            put("source", json!([secs(a), secs(b)]), true);
        }
        put("speed", json!(c.rate.speed), c.rate.speed != 1.0);
        put("speed_points", json!(c.rate.points.iter().map(|p| json!([secs(c.start + p.0 - c.src_in), p.1])).collect::<Vec<_>>()), !c.rate.points.is_empty());
        put("enabled", json!(false), c.disabled);
        put("fade_in", json!(secs(c.fade_in)), c.fade_in > 0);
        put("fade_out", json!(secs(c.fade_out)), c.fade_out > 0);
        for (k, t) in [("transition_at_start", &c.trans_in), ("transition_at_end", &c.trans_out)] {
            put(k, t.as_ref().map_or(Value::Null, |t| json!({ "name": t.fx.name, "duration": secs(t.len) })), t.is_some());
        }
        let mut effects = Vec::new();
        if r.kind == Kind::Audio {
            put("volume", json!(c.volume), c.volume != 0.0 && c.volume_keys.is_empty());
            let keys: Vec<_> = c.volume_keys.keys.iter().map(|k| [secs(c.start + k.t - c.src_in), k.v as f64]).collect();
            put("volume_keys", json!(keys), !keys.is_empty());
            put("pan", json!(c.pan), c.pan != 0.0);
            put("remove_noise", json!(c.clean.as_ref().map(|n| n.strength)), c.clean.is_some());
            effects.extend(c.sound_fx.iter().flat_map(|l| l.iter()).map(|f| (f.name.clone(), Op::Fx(f.clone()), f.off, Vec::new())));
        } else {
            put("blend", json!(c.blend.label()), c.blend != Blend::Normal);
            put("graded", json!(true), c.grade.is_some());
            let mut text = Vec::new();
            for n in c.comp.iter().flat_map(|c| &c.nodes) {
                let animated: Vec<&String> = n.anim.keys().collect();
                match &n.op {
                    Op::Text(t) => text.push(t.text.clone()),
                    Op::Inspector(f) => {
                        let (x, [w, h]) = (&f.xform, f.xform.scale());
                        put("picture", json!({ "x": x.center[0], "y": x.center[1], "size": h, "aspect": w / h.max(1e-6), "rotation": x.angle, "flip_h": x.flip_h, "flip_v": x.flip_v, "crop": f.crop, "opacity": f.opacity, "animated": animated }), true);
                    }
                    op if is_effect(op) => effects.push((n.name.clone(), op.clone(), n.off, animated.into_iter().cloned().collect())),
                    _ => {}
                }
            }
            put("text", json!(text), !text.is_empty());
        }
        let list: Vec<Value> = effects.iter().map(|(n, op, off, keys)| json!({ "name": n, "settings": values_of(op), "off": off, "animated": keys })).collect();
        put("effects", json!(list), !list.is_empty());
        v
    }

    fn ai_project(&mut self, a: &Value) -> Did {
        if self.open.is_none() {
            let names: Vec<String> = self.library.list().into_iter().map(|e| e.project.name).collect();
            return done(json!({ "open": null, "projects": names }));
        }
        let (from, to) = (ticks(a, "from")?.unwrap_or(0), ticks(a, "to")?.unwrap_or(i64::MAX));
        let (tl, mut left, mut out) = (&self.timeline, 300, 0);
        let mut tracks = Vec::new();
        for kind in [Kind::Video, Kind::Audio] {
            for (i, t) in tl.tracks(kind).iter().enumerate() {
                let mut clips = Vec::new();
                for c in t.clips.iter().filter(|c| c.end() > from && c.start < to) {
                    if left > 0 { clips.push(self.ai_clip(ClipRef { kind, track: i, start: c.start })) } else { out += 1 }
                    left -= (left > 0) as usize;
                }
                let mut v = json!({ "track": format!("{}{}", if kind == Kind::Video { 'V' } else { 'A' }, i + 1), "name": tl.track_name(kind, i), "clips": clips });
                for (k, on) in [("subtitles", t.subtitle.is_some()), ("locked", t.locked), ("off", t.off)] {
                    if on {
                        v[k] = true.into();
                    }
                }
                tracks.push(v);
            }
        }
        let [w, h] = self.canvas().unwrap_or([1920, 1080]);
        let fps = self.fps();
        let media: Vec<Value> = self.media.iter().filter(|m| !is_made(&m.path)).map(|m| ai_media(m)).collect();
        let mut v = json!({
            "project": self.project_name,
            "timeline": self.timelines[self.current_tl].name,
            "timelines": self.timelines.iter().map(|t| &t.name).collect::<Vec<_>>(),
            "width": w, "height": h, "fps": (fps.0 as f64 / fps.1 as f64 * 1000.0).round() / 1000.0,
            "zoom_to_fit": tl.fill,
            "duration": secs(tl.duration()),
            "playhead": secs(self.timeline_mon.playhead),
            "selected": self.selection.iter().map(|&r| self.ai_name(r)).collect::<Vec<_>>(),
            "media": media,
            "tracks": tracks,
            "markers": tl.markers.iter().map(|m| json!({ "at": secs(m.t), "length": secs(m.len), "name": m.name, "note": m.note })).collect::<Vec<_>>(),
            "renders": self.renders(),
        });
        if out > 0 {
            v["left_out"] = format!("{out} more clips: ask again with from and to").into();
        }
        done(v)
    }

    fn ai_frame(&self, a: &Value) -> Did {
        let t = self.ai_time(a, "at")?.unwrap_or(self.timeline_mon.playhead);
        let end = self.timeline.duration();
        if t >= end {
            return Err(if end == 0 { "The timeline is empty".into() } else { format!("The timeline ends at {}", secs(end)) });
        }
        let width = within(a, "width", 160.0, 1920.0)?.unwrap_or(960.0);
        let [w, h] = self.canvas().unwrap_or([1920, 1080]).map(|v| v.max(2) as f32);
        let k = (width / w).min(1.0).min(1920.0 / h);
        let size = [w, h].map(|v| ((v * k / 2.0).round() as u32 * 2).max(2));
        Ok(Answer::Frame { program: self.output_program(), t, size: (size[0], size[1]), fps: self.fps() })
    }

    // ---- projects, files, timelines ---------------------------------------------------------------

    fn ai_open(&mut self, a: &Value, ctx: &egui::Context) -> Did {
        let name = word(a, "name")?.filter(|n| !n.is_empty()).ok_or("name is missing")?;
        let was = self.open.clone();
        if flag(a, "create")? == Some(true) {
            self.new_project(&self.library.unique_name(name), ctx);
        } else {
            let all = self.library.list();
            let Some(e) = all.iter().find(|e| e.project.name.eq_ignore_ascii_case(name)) else {
                return Err(format!("There's no project {name:?}; there are {:?}", all.iter().map(|e| &e.project.name).collect::<Vec<_>>()));
            };
            if was.as_ref() != Some(&e.id) {
                self.open_project(&e.id.clone(), ctx);
            }
        }
        if self.open.is_none() || self.open == was && !self.project_name.eq_ignore_ascii_case(name) {
            return Err(self.status.clone());
        }
        self.ai_project(&json!({}))
    }

    fn ai_import(&mut self, a: &Value) -> Did {
        let paths: Vec<PathBuf> = words(a, "paths")?.iter().map(|p| PathBuf::from(p.trim().replace('/', "\\"))).collect();
        for p in &paths {
            // Only drives of this PC: opening a \\server path would sign in there with the person's Windows account.
            let local = matches!(p.components().next(), Some(std::path::Component::Prefix(x)) if matches!(x.kind(), std::path::Prefix::Disk(_))) && p.is_absolute();
            if !local || !p.exists() {
                return Err(format!("{} isn't {}", p.display(), if local { "there" } else { "a full path like C:\\Videos\\a.mp4" }));
            }
        }
        if paths.is_empty() {
            return Err("paths is missing".into());
        }
        self.import(paths.clone(), Then::Pool);
        Ok(Answer::Later("_import".into(), json!({ "paths": paths })))
    }

    fn ai_imported(&mut self, a: &Value) -> Did {
        if !self.imports.is_empty() {
            return Ok(Answer::Later("_import".into(), a.clone()));
        }
        let paths: Vec<PathBuf> = words(a, "paths")?.into_iter().map(PathBuf::from).collect();
        let media: Vec<Value> = self.media.iter().filter(|m| paths.iter().any(|p| m.path.starts_with(p))).take(200).map(ai_media).collect();
        let failed: Vec<String> = paths.iter().filter_map(|p| match self.probes.get(p) {
            Some(Probe::Failed(e)) => Some(format!("{}: {e}", p.display())),
            _ => None,
        }).collect();
        if media.is_empty() && !failed.is_empty() {
            return Err(failed.join("; "));
        }
        done(json!({ "media": media, "failed": failed, "result": self.status }))
    }

    fn ai_timeline(&mut self, a: &Value) -> Did {
        if let Some(name) = word(a, "create")?.filter(|n| !n.is_empty()) {
            self.new_timeline(name);
        } else if let Some(name) = word(a, "open")? {
            let Some(i) = self.timelines.iter().position(|t| t.name.eq_ignore_ascii_case(name)) else { return Err(format!("There's no timeline {name:?}")) };
            self.switch_timeline(i);
        }
        let (w, h, fps) = (within(a, "width", 16.0, 8192.0)?, within(a, "height", 16.0, 8192.0)?, number(a, "fps")?);
        if let Some(fill) = flag(a, "zoom_to_fit")?.filter(|f| *f != self.timeline.fill) {
            let before = self.timeline.clone();
            self.timeline.fill = fill;
            self.commit(before);
        }
        if w.is_some() || h.is_some() || fps.is_some() {
            let [ow, oh] = self.canvas().unwrap_or([1920, 1080]);
            let now = self.fps();
            if fps.is_some_and(|f| !(1.0..=120.0).contains(&f)) {
                return Err("fps goes from 1 to 120".into());
            }
            let before = self.timeline.clone();
            let side = |v: Option<f32>, o: u32| v.map_or(o, |v| v as u32) & !1;
            self.timeline.format = Some(Format { width: side(w, ow), height: side(h, oh), fps: fps.map_or((now.0 as u32, now.1 as u32), settings::rate_of) });
            self.commit(before);
        }
        self.ai_project(&json!({}))
    }

    // ---- the timeline -----------------------------------------------------------------------------

    fn ai_add_clip(&mut self, a: &Value) -> Did {
        let name = word(a, "media")?.ok_or("media is missing")?;
        let path = Path::new(name);
        let at_path = self.media.iter().position(|m| m.path == path && !is_made(path));
        let named: Vec<usize> = (0..self.media.len()).filter(|&i| !is_made(&self.media[i].path) && self.media[i].name.eq_ignore_ascii_case(name)).collect();
        let media = match (at_path, &named[..]) {
            (Some(i), _) => i,
            (_, [i]) => *i,
            (_, []) => return Err(format!("{name:?} isn't in the media pool; import_media adds files")),
            _ => return Err(format!("Several files are called {name:?}: give the full path")),
        };
        let info = self.media[media].info.clone();
        let from = ticks(a, "source_in")?.unwrap_or(0);
        let to = ticks(a, "source_out")?.unwrap_or(info.clip_len().max(from));
        if from >= to || to > info.duration + SEC / 100 {
            return Err(format!("source_in and source_out should lie within 0 to {}, in that order", secs(info.duration)));
        }
        let to = to.min(info.duration);
        let at = self.ai_time(a, "at")?.unwrap_or(self.timeline.duration());
        let [v, au] = self.destinations();
        let (v, au) = (self.ai_track(a, "video_track", Kind::Video)?.or(v), self.ai_track(a, "audio_track", Kind::Audio)?.or(au));
        let only = word(a, "only")?;
        let (v, au) = (v.filter(|_| only != Some("audio")), au.filter(|_| only != Some("video")));
        if !self.place_media(media, from, to, at, flag(a, "insert")? == Some(true), v, au) {
            return Err(self.status.clone());
        }
        self.ai_changed(self.selection.clone())
    }

    fn ai_add(&mut self, a: &Value) -> Did {
        let name = word(a, "name")?.ok_or("name is missing")?;
        let on = word(a, "clip")?.map(|c| self.ai_ref(c)).transpose()?;
        let section = word(a, "section")?;
        let all = library();
        let found: Vec<usize> = (0..all.len()).filter(|&i| all[i].name.eq_ignore_ascii_case(name) && section.is_none_or(|s| all[i].section.eq_ignore_ascii_case(s))).collect();
        let i = match &found[..] {
            [] => return Err(format!("There's no {name:?}; list_library finds the names")),
            [i] => *i,
            _ => return Err(format!("Several are called {name:?}: say which section, of {:?}", found.iter().map(|&i| all[i].section).collect::<Vec<_>>())),
        };
        let item = &all[i];
        let long = ticks(a, "duration")?.map(|t| self.ai_near(t).max(self.fps().time_of(1)));
        if item.is_clip() {
            let at = self.ai_time(a, "at")?.unwrap_or(self.fps().snap(self.timeline_mon.playhead));
            let track = self.ai_track(a, "video_track", Kind::Video)?.filter(|&t| t < self.timeline.video.len());
            let before = self.timeline.clone();
            self.place_generated(i, at, long.unwrap_or(self.generated_len()), track);
            if self.timeline == before {
                return Err(self.status.clone());
            }
            let r = self.selection[0];
            self.ai_text(r, &words(a, "text")?, &a["text_style"])?;
            if !a["settings"].is_null() {
                let mut comp = self.comp_of(r);
                let n = comp.nodes.iter_mut().find(|n| is_effect(&n.op)).ok_or("It has no settings; titles take text")?;
                put_values(&mut n.op, &a["settings"])?;
                self.ai_put(r, |c| c.comp = Some(comp.into()));
            }
            return self.ai_changed(vec![r]);
        }
        // On the half of a linked pair it's for.
        let on = on.ok_or("clip is missing: the clip to put it on")?;
        let r = self.timeline.linked(on).into_iter().find(|r| r.kind == item.kind()).ok_or(format!("{name} goes on {} clip", if item.kind() == Kind::Video { "a video" } else { "an audio" }))?;
        if item.is_transition() {
            let (x, end) = self.edge(r, word(a, "edge")? == Some("end"));
            self.set_cut((x, end), item.name);
            let slot = self.timeline.get_mut(x).and_then(|c| if end { c.trans_out.as_mut() } else { c.trans_in.as_mut() });
            let t = slot.ok_or("It couldn't be put there")?;
            t.len = long.unwrap_or(t.len);
            let mut op = Op::Fx(t.fx.clone());
            put_values(&mut op, &a["settings"])?;
            if let Op::Fx(f) = op {
                t.fx = f;
            }
        } else {
            self.add_effect(&[r], i);
            if self.selection != [r] {
                return Err(self.status.clone());
            }
            let c = self.timeline.get_mut(r).ok_or("The clip is gone")?;
            if let What::Sound = item.what {
                let list = std::sync::Arc::make_mut(c.sound_fx.get_or_insert_default());
                let f = list.last_mut().ok_or("It couldn't be added")?;
                let mut op = Op::Fx(f.clone());
                put_values(&mut op, &a["settings"])?;
                if let Op::Fx(new) = op {
                    *f = new;
                }
            } else {
                let mut comp = self.comp_of(r);
                let n = comp.nodes.iter_mut().max_by_key(|n| n.id).ok_or("It couldn't be added")?;
                put_values(&mut n.op, &a["settings"])?;
                self.ai_put(r, |c| c.comp = Some(comp.into()));
            }
        }
        self.ai_changed(vec![r])
    }

    fn ai_put(&mut self, r: ClipRef, f: impl FnOnce(&mut Clip)) {
        if let Some(c) = self.timeline.get_mut(r) {
            f(c);
        }
    }

    /// The words of a title's texts in order (or of a caption), and the look of all of them.
    fn ai_text(&mut self, r: ClipRef, text: &[String], style: &Value) -> Result<(), String> {
        if text.is_empty() && style.is_null() {
            return Ok(());
        }
        let Some(c) = self.timeline.get(r) else { return Ok(()) };
        if c.caption {
            let words = text.join("\n");
            if !style.is_null() || words.trim().is_empty() {
                return Err("Subtitles take text; their look belongs to the whole track, in the Inspector".into());
            }
            self.ai_put(r, |c| c.name = words);
            return Ok(());
        }
        let mut comp = self.comp_of(r);
        let mut texts: Vec<&mut Op> = comp.nodes.iter_mut().map(|n| &mut n.op).filter(|o| matches!(o, Op::Text(_))).collect();
        if texts.is_empty() || text.len() > texts.len() {
            return Err(format!("This clip has {} text(s) to set", texts.len()));
        }
        for (i, op) in texts.iter_mut().enumerate() {
            let Op::Text(t) = &mut **op else { continue };
            if let Some(s) = text.get(i) {
                t.text = s.clone();
            }
            if let Some(m) = style.as_object() {
                const NAMES: [&str; 12] = ["font", "bold", "italic", "size", "color", "outline_color", "box_color", "outline", "shadow", "opacity", "center", "align"];
                let new: Text = merged(t, m, &NAMES)?;
                *t = new;
            }
            for p in op.params() {
                *p.value = p.value.clamp(*p.range.start(), *p.range.end());
            }
        }
        self.ai_put(r, |c| c.comp = Some(comp.into()));
        Ok(())
    }

    fn ai_move(&mut self, a: &Value) -> Did {
        let refs = self.ai_refs(a)?;
        let first = refs.iter().map(|r| r.start).min().unwrap_or(0);
        let dt = self.ai_time(a, "to")?.map_or(0, |t| t - first);
        let up = within(a, "tracks_up", -16.0, 16.0)?.unwrap_or(0.0) as isize;
        // Up in the picture and down in the sound both go away from the middle.
        let (dv, da) = if refs[0].kind == Kind::Video { (up, 0) } else { (0, -up) };
        let mut whole: Vec<ClipRef> = Vec::new();
        for r in refs.iter().flat_map(|&r| self.timeline.linked(r)) {
            if !whole.contains(&r) {
                whole.push(r);
            }
        }
        let moved = if flag(a, "copy")? == Some(true) { self.timeline.duplicate(&whole, dt, dv, da) } else { self.timeline.move_clips(&refs, dt, dv, da) };
        if moved.is_empty() || dt == 0 && moved.iter().all(|r| whole.contains(r)) {
            return Err("Nothing moved: a track there is locked, for subtitles, or doesn't exist, or they are there already".into());
        }
        self.ai_changed(moved)
    }

    fn ai_trim(&mut self, a: &Value) -> Did {
        let mut r = self.ai_ref(word(a, "clip")?.ok_or("clip is missing")?)?;
        let (start, end) = (self.ai_time(a, "start")?, self.ai_time(a, "end")?);
        if start.is_none() && end.is_none() {
            return Err("Give start, end or both".into());
        }
        let ripple = flag(a, "ripple")? == Some(true);
        let lens: Vec<i64> = self.media.iter().map(|m| m.info.duration).collect();
        let frame = self.fps().time_of(1);
        // The end first: trimming the start with ripple moves it.
        for (t, left) in [(end, false), (start, true)] {
            let (Some(t), Some(c)) = (t, self.timeline.get(r)) else { continue };
            if ripple {
                self.timeline.ripple_trim(&[r], left, t, |m| lens[m], frame);
            } else {
                let len = lens[c.media];
                r = self.timeline.trim(r, left, t, len, frame);
            }
        }
        let all = self.timeline.linked(r);
        self.ai_changed(all)
    }

    fn ai_split(&mut self, a: &Value) -> Did {
        let mut times: Vec<i64> = Vec::new();
        for v in a["at"].as_array().ok_or("at should be a list of times")? {
            times.push(self.ai_time(&json!({ "at": v }), "at")?.ok_or("at should be a list of times")?);
        }
        let on = if a["clips"].is_null() { None } else { Some(self.ai_refs(a)?.iter().flat_map(|&r| self.timeline.linked(r)).filter_map(|r| Some((r, self.timeline.get(r)?.end()))).collect::<Vec<_>>()) };
        let mut cut = 0;
        for &t in &times {
            cut += match &on {
                None => self.timeline.split_all(t),
                Some(l) => {
                    // The piece of each clip that's there now.
                    let mut refs: Vec<ClipRef> = l.iter().filter(|(r, end)| r.start < t && t < *end).filter_map(|(r, _)| self.timeline.at(r.kind, r.track, t)).collect();
                    refs.dedup();
                    self.timeline.split_clips(refs, t)
                }
            } as usize;
        }
        if cut == 0 {
            return Err("No clip runs through those times".into());
        }
        let new: Vec<ClipRef> = times.iter().flat_map(|&t| [Kind::Video, Kind::Audio].into_iter().flat_map(move |k| (0..16).map(move |i| (k, i, t)))).filter_map(|(kind, track, start)| {
            let r = ClipRef { kind, track, start };
            self.timeline.get(r).map(|_| r)
        }).collect();
        self.ai_changed(new)
    }

    fn ai_delete(&mut self, a: &Value) -> Did {
        let close = flag(a, "close_gap")?.unwrap_or(true);
        if !a["clips"].is_null() {
            let refs = self.ai_refs(a)?;
            if close { self.timeline.ripple_delete(&refs) } else { drop(self.timeline.remove(&refs)) }
        } else {
            let (Some(x), Some(y)) = (self.ai_time(a, "from")?, self.ai_time(a, "to")?) else { return Err("Give clips, or from and to".into()) };
            if y <= x {
                return Err("to should be after from".into());
            }
            self.timeline.remove_range(x, y, close);
        }
        self.ai_changed(Vec::new())
    }

    // ---- a clip's settings --------------------------------------------------------------------------

    fn ai_set(&mut self, a: &Value) -> Did {
        let refs = self.ai_refs(a)?;
        let (pics, sounds) = (self.ai_group(&refs, Kind::Video), self.ai_group(&refs, Kind::Audio));
        let given = |names: &[&str]| names.iter().any(|n| !a[*n].is_null());
        const LOOK: [&str; 9] = ["x", "y", "size", "aspect", "rotation", "flip_h", "flip_v", "crop", "opacity"];
        if pics.is_empty() && (given(&LOOK) || given(&["blend", "text", "text_style"])) {
            return Err("There's no picture among these clips for those settings".into());
        }
        if sounds.is_empty() && given(&["volume", "pan", "remove_noise"]) {
            return Err("There's no sound among these clips for those settings".into());
        }
        let blend = match word(a, "blend")? {
            Some(b) => Some(Blend::ALL.into_iter().find(|m| m.label().eq_ignore_ascii_case(b)).ok_or(format!("There's no blend mode {b:?}"))?),
            None => None,
        };
        for &r in &pics {
            self.ai_text(r, &words(a, "text")?, &a["text_style"])?;
            if let Some(b) = blend {
                self.ai_put(r, |c| c.blend = b);
            }
            if !given(&LOOK) {
                continue;
            }
            if self.timeline.get(r).is_some_and(|c| c.caption) {
                return Err("Subtitles have no settings of their own; their look belongs to the whole track".into());
            }
            let (t, mut comp) = (self.clip_time(r), self.comp_of(r));
            let id = comp.inspector();
            let Some(n) = comp.node_mut(id) else { continue };
            if given(&["size", "aspect"]) {
                n.use_sizes(false);
            }
            let mut op = n.op_at(t).into_owned();
            if let Op::Inspector(f) = &mut op {
                let x = &mut f.xform;
                x.center = [within(a, "x", -1.0, 2.0)?.unwrap_or(x.center[0]), within(a, "y", -1.0, 2.0)?.unwrap_or(x.center[1])];
                x.size = within(a, "size", 0.01, 10.0)?.unwrap_or(x.size);
                x.aspect = within(a, "aspect", 0.1, 10.0)?.unwrap_or(x.aspect);
                x.angle = within(a, "rotation", -360.0, 360.0)?.unwrap_or(x.angle);
                x.flip_h = flag(a, "flip_h")?.unwrap_or(x.flip_h);
                x.flip_v = flag(a, "flip_v")?.unwrap_or(x.flip_v);
                f.opacity = within(a, "opacity", 0.0, 1.0)?.unwrap_or(f.opacity);
                if !a["crop"].is_null() {
                    f.crop = floats(&a["crop"], "crop", 0.0, 1.0)?;
                }
            }
            n.edit_at(t, op); // an animated value gets a key at the playhead, as in the inspector
            self.ai_put(r, |c| c.comp = Some(comp.into()));
        }
        let (volume, pan, noise) = (within(a, "volume", -60.0, 20.0)?, within(a, "pan", -1.0, 1.0)?, within(a, "remove_noise", 0.0, 1.0)?);
        for &r in &sounds {
            self.ai_put(r, |c| {
                if let Some(v) = volume {
                    (c.volume, c.volume_keys) = (v, Curve::default());
                }
                c.pan = pan.unwrap_or(c.pan);
                match noise {
                    Some(v) if v > 0.0 => c.clean.get_or_insert_default().strength = v,
                    Some(_) => c.clean = None,
                    None => {}
                }
            });
        }
        let (fade_in, fade_out, on) = (ticks(a, "fade_in")?, ticks(a, "fade_out")?, flag(a, "enabled")?);
        for r in pics.iter().chain(&sounds).copied() {
            self.ai_put(r, |c| {
                c.fade_in = fade_in.unwrap_or(c.fade_in).min(c.len());
                c.fade_out = fade_out.unwrap_or(c.fade_out).min(c.len());
                c.disabled = on.map_or(c.disabled, |on| !on);
            });
        }
        let mut all: Vec<ClipRef> = pics.into_iter().chain(sounds).collect();
        if let Some(v) = number(a, "speed")? {
            if !(0.1..=8.0).contains(&v.abs()) {
                return Err("speed goes from 0.1 to 8, or -0.1 to -8 for backwards; the freeze command holds a frame".into());
            }
            self.selection = all;
            self.change_speed(&refs, v);
            all = self.selection.clone();
        }
        self.ai_changed(all)
    }

    /// The effect called `name` on a clip or the ones linked to it.
    fn ai_find_effect(&self, r: ClipRef, name: &str) -> Result<(ClipRef, Option<u32>, usize), String> {
        let mut known = Vec::new();
        for r in self.timeline.linked(r) {
            let Some(c) = self.timeline.get(r) else { continue };
            for n in c.comp.iter().flat_map(|c| &c.nodes).filter(|n| r.kind == Kind::Video && is_effect(&n.op)) {
                if n.name.eq_ignore_ascii_case(name) {
                    return Ok((r, Some(n.id), 0));
                }
                known.push(n.name.clone());
            }
            for (i, f) in c.sound_fx.iter().flat_map(|l| l.iter()).enumerate().filter(|_| r.kind == Kind::Audio) {
                if f.name.eq_ignore_ascii_case(name) {
                    return Ok((r, None, i));
                }
                known.push(f.name.clone());
            }
        }
        Err(format!("There's no effect {name:?} on that clip; it has {known:?}"))
    }

    fn ai_effect(&mut self, a: &Value) -> Did {
        let r = self.ai_ref(word(a, "clip")?.ok_or("clip is missing")?)?;
        let (r, node, i) = self.ai_find_effect(r, word(a, "effect")?.ok_or("effect is missing")?)?;
        let (off, remove) = (flag(a, "off")?, flag(a, "remove")? == Some(true));
        if let Some(id) = node {
            let mut comp = self.comp_of(r);
            if remove {
                comp.remove(id);
            } else if let Some(n) = comp.node_mut(id) {
                let t = self.key_time(r, &n.op, self.timeline_mon.playhead);
                let mut op = n.op_at(t).into_owned();
                put_values(&mut op, &a["settings"])?;
                n.edit_at(t, op);
                n.off = off.unwrap_or(n.off);
            }
            self.ai_put(r, |c| c.comp = Some(comp.into()));
        } else if let Some(list) = self.timeline.get_mut(r).and_then(|c| c.sound_fx.as_mut()) {
            let list = std::sync::Arc::make_mut(list);
            if remove {
                list.remove(i);
            } else {
                let mut op = Op::Fx(list[i].clone());
                put_values(&mut op, &a["settings"])?;
                if let Op::Fx(f) = op {
                    list[i] = f;
                }
                list[i].off = off.unwrap_or(list[i].off);
            }
        }
        self.ai_changed(vec![r])
    }

    fn ai_animate(&mut self, a: &Value) -> Did {
        let r = self.ai_ref(word(a, "clip")?.ok_or("clip is missing")?)?;
        let value = word(a, "value")?.ok_or("value is missing")?;
        let ease = match word(a, "ease")?.unwrap_or("Smooth") {
            e if e.eq_ignore_ascii_case("linear") => Interp::Linear,
            e if e.eq_ignore_ascii_case("hold") => Interp::Hold,
            _ => Interp::Smooth,
        };
        let mut keys: Vec<(i64, f32)> = Vec::new();
        for k in a["keys"].as_array().ok_or("keys should be a list of [time, value]")? {
            let (Some(t), Some(v)) = (self.ai_time(&json!({ "time": k[0] }), "time")?, k[1].as_f64()) else { return Err("Each key is [time, value]".into()) };
            keys.push((t, v as f32));
        }
        let curve = |keys: Vec<(i64, f32)>| {
            let mut c = Curve::default();
            keys.into_iter().for_each(|(t, v)| c.set(t, v));
            c.keys.iter_mut().for_each(|k| k.interp = ease);
            c
        };
        let effect = word(a, "effect")?;
        if effect.is_none() && value.eq_ignore_ascii_case("volume") {
            let r = self.ai_group(&[r], Kind::Audio).first().copied().ok_or("That clip has no sound")?;
            if keys.iter().any(|k| !(-60.0..=20.0).contains(&k.1)) {
                return Err("volume goes from -60 to 20".into());
            }
            self.ai_put(r, |c| c.volume_keys = curve(keys.into_iter().map(|(t, v)| (c.src_in + t - c.start, v)).collect()));
            return self.ai_changed(vec![r]);
        }
        let (r, id, name, mut comp) = match effect {
            Some(e) => {
                let (r, id, _) = self.ai_find_effect(r, e)?;
                (r, id.ok_or("Sound effects can't be animated")?, value, self.comp_of(r))
            }
            None => {
                let r = self.ai_group(&[r], Kind::Video).first().copied().ok_or("That clip has no picture")?;
                let name = match value.to_lowercase().as_str() {
                    "x" => "Center X",
                    "y" => "Center Y",
                    "size" => "Size",
                    "aspect" => "Aspect",
                    "rotation" => "Angle",
                    "opacity" => "Opacity",
                    _ => return Err("value can be x, y, size, aspect, rotation, opacity or volume; or give the effect it belongs to".into()),
                };
                let mut comp = self.comp_of(r);
                let id = comp.inspector();
                if let Some(n) = comp.node_mut(id).filter(|_| matches!(name, "Size" | "Aspect")) {
                    n.use_sizes(false);
                }
                (r, id, name, comp)
            }
        };
        let c = self.timeline.get(r).filter(|c| !c.caption).ok_or("Subtitles can't be animated")?.clone();
        let n = comp.node_mut(id).ok_or("The effect is gone")?;
        let mut op = n.op.clone();
        let all = op.params();
        let known: Vec<&str> = all.iter().map(|p| p.name).collect();
        let p = all.into_iter().find(|p| p.name.eq_ignore_ascii_case(name)).ok_or(format!("There's no setting {name:?}; there are {known:?}"))?;
        if keys.iter().any(|k| !p.range.contains(&k.1)) {
            return Err(format!("{} goes from {} to {}", p.name, p.range.start(), p.range.end()));
        }
        let name = p.name;
        // X and Y (or the parts of a colour) get keys of their own.
        if let Some((group, _)) = n.joined_group(name) {
            n.split_group(group);
        }
        if keys.is_empty() {
            n.anim.remove(name);
        } else {
            let frames = matches!(n.op, Op::Stretch { .. });
            let mut keys: Vec<(i64, f32)> = keys.into_iter().map(|(t, v)| (if frames { self.key_time(r, &n.op, t) } else { c.look_at(t) }, v)).collect();
            keys.dedup_by_key(|k| k.0);
            n.anim.insert(name.into(), curve(keys));
        }
        self.ai_put(r, |c| c.comp = Some(comp.into()));
        self.ai_changed(vec![r])
    }

    fn ai_grade(&mut self, a: &Value) -> Did {
        let refs = self.ai_group(&self.ai_refs(a)?, Kind::Video);
        if refs.is_empty() {
            return Err("There's no picture among these clips".into());
        }
        const RANGES: [(&str, f64, f64); 10] = [("contrast", 0.0, 2.0), ("pivot", 0.0, 1.0), ("saturation", 0.0, 2.0), ("hue", -180.0, 180.0), ("temperature", -1.0, 1.0), ("tint", -1.0, 1.0), ("shadows", -1.0, 1.0), ("highlights", -1.0, 1.0), ("boost", -1.0, 1.0), ("detail", -1.0, 1.0)];
        const WHEELS: [&str; 7] = ["lift", "gamma", "gain", "offset", "log_shadow", "log_mid", "log_high"];
        let mut new = Map::new();
        for (n, lo, hi) in RANGES {
            if within(a, n, lo, hi)?.is_some() {
                new.insert(n.into(), a[n].clone());
            }
        }
        for n in WHEELS.into_iter().filter(|n| !a[*n].is_null()) {
            new.insert(n.into(), json!(floats::<4>(&a[n], n, -0.5, 0.5)?));
        }
        if let Some(l) = word(a, "lut")? {
            let all = crate::lut::list();
            let found = all.iter().find(|x| x.eq_ignore_ascii_case(l));
            if found.is_none() && !l.is_empty() {
                return Err(format!("There's no LUT {l:?}; there are {all:?}"));
            }
            new.insert("lut".into(), json!(found));
        }
        let names: Vec<&str> = RANGES.iter().map(|r| r.0).chain(WHEELS).chain(["lut"]).collect();
        let reset = flag(a, "reset")? == Some(true);
        for &r in &refs {
            let c = self.timeline.get(r).filter(|c| !c.caption).ok_or("Subtitles take no grade")?;
            let now = c.grade.as_deref().filter(|_| !reset).cloned().unwrap_or_default();
            let g: Grade = merged(&now, &new, &names)?;
            self.ai_put(r, |c| c.grade = (g != Grade::default()).then(|| g.into()));
        }
        self.ai_changed(refs)
    }

    // ---- the rest -----------------------------------------------------------------------------------

    fn ai_auto(&mut self, a: &Value, ctx: &egui::Context) -> Did {
        let refs = self.ai_refs(a)?;
        let sounds = self.ai_group(&refs, Kind::Audio);
        let action = word(a, "action")?.unwrap_or("");
        if action == "scene_cuts" {
            if self.scenes.is_some() {
                return Err("RustCut is looking for scene cuts already".into());
            }
            self.split_at_scenes(&self.ai_group(&refs, Kind::Video), ctx);
            return if self.scenes.is_some() { Ok(Answer::Later("_scenes".into(), json!({}))) } else { Err("None of these clips can have scene cuts".into()) };
        }
        if sounds.is_empty() {
            return Err("There's no sound among these clips".into());
        }
        // Both go by the waveforms, which are read once per file.
        let files: Vec<PathBuf> = sounds.iter().filter_map(|&r| Some(self.media[self.timeline.get(r)?.media].path.clone())).collect();
        for p in &files {
            super::read_wave(&mut self.waves, &self.tx, p, ctx);
        }
        if files.iter().any(|p| self.waves.get(p).is_none_or(|w| w.is_empty())) {
            return Ok(Answer::Later("auto_edit".into(), a.clone()));
        }
        match action {
            "remove_silence" => self.remove_silence(&sounds),
            "normalize" => {
                let lufs = within(a, "lufs", -40.0, -5.0)?;
                self.normalize_audio(&sounds, super::sound::Normalize { loudness: lufs.is_some(), lufs: lufs.unwrap_or(-14.0), ..Default::default() }, ctx);
            }
            _ => return Err("action should be remove_silence, scene_cuts or normalize".into()),
        }
        done(json!({ "result": self.status, "timeline_ends": secs(self.timeline.duration()) }))
    }

    fn ai_go(&mut self, a: &Value) -> Did {
        let t = self.ai_time(a, "at")?.ok_or("at is missing")?;
        self.source_focus = false;
        if self.page == Page::Media {
            self.page = Page::Edit;
        }
        let audio = self.audio.clone();
        self.timeline_mon.seek(&audio, t.min(self.timeline.duration()));
        if flag(a, "play")? == Some(true) {
            let (p, fps) = (self.timeline_program(), self.fps());
            self.timeline_mon.toggle(&audio, p, fps);
        }
        done(json!({ "playhead": secs(self.timeline_mon.playhead) }))
    }

    fn ai_command(&mut self, a: &Value, ctx: &egui::Context) -> Did {
        let open = || ACTIONS.iter().filter(|x| !FOR_PEOPLE.contains(&x.0));
        let Some(id) = word(a, "command")? else {
            return done(open().map(|x| (x.0.to_string(), json!(x.1))).collect::<Map<_, _>>().into());
        };
        if !open().any(|x| x.0 == id) {
            return Err(format!("There's no command {id:?} for AI apps; without a command, run_command lists them"));
        }
        if !a["at"].is_null() {
            self.ai_go(a)?;
        }
        // On a page where it works; both viewers' commands mean the timeline's.
        self.source_focus = false;
        self.pool_focus = None;
        let here = |p: Page| pages(id).is_none_or(|l| l.contains(&p));
        let want = if id == "add_node" { Some(Page::Color) } else { [self.page, Page::Edit, Page::Color, Page::Compose].into_iter().filter(|p| *p != Page::Media).find(|p| here(*p)) };
        self.page = want.unwrap_or(self.page);
        if !a["select"].is_null() {
            self.selection = words(a, "select")?.iter().map(|n| self.ai_ref(n)).collect::<Result<_, _>>()?;
            self.let_go();
        }
        let before = self.timeline.clone();
        // For people this one opens a window first.
        if id == "paste_attributes" { self.paste_attributes(Default::default()) } else { self.run_action(id, ctx) }
        if let Some(b) = self.look_before.take() {
            self.commit(b);
        }
        done(json!({ "changed": self.timeline != before, "result": self.status, "playhead": secs(self.timeline_mon.playhead), "selected": self.selection.iter().map(|&r| self.ai_name(r)).collect::<Vec<_>>() }))
    }

    fn ai_render(&mut self, a: &Value, ctx: &egui::Context) -> Did {
        let end = self.timeline.duration();
        let (x, y) = (self.ai_time(a, "from")?.unwrap_or(0), self.ai_time(a, "to")?.unwrap_or(end).min(end));
        if y <= x {
            return Err("There's nothing to render there".into());
        }
        let out = self.render_preset(word(a, "preset")?.unwrap_or("Standard (H.264)"), word(a, "name")?.unwrap_or(""), (x, y), ctx)?;
        done(json!({ "file": out, "note": "It renders in the background; get_project shows how far it is" }))
    }
}

fn ai_media(m: &super::Media) -> Value {
    let i = &m.info;
    let mut v = json!({ "name": m.name, "path": m.path, "duration": secs(i.duration), "sound": i.has_audio });
    if i.has_video() {
        v["picture"] = json!([i.width, i.height]);
        v["fps"] = json!((i.fps.0 as f64 / i.fps.1.max(1) as f64 * 1000.0).round() / 1000.0);
    }
    if i.still {
        v["photo"] = true.into();
    }
    if m.offline {
        v["missing"] = true.into();
    }
    v
}

fn ai_library(a: &Value) -> Did {
    let (section, search) = (word(a, "section")?, word(a, "search")?.unwrap_or("").to_lowercase());
    let hit = |i: &&super::effects::Item| section.is_none_or(|s| s.eq_ignore_ascii_case(i.section)) && (i.name.to_lowercase().contains(&search) || i.cat.to_lowercase().contains(&search));
    let found: Vec<_> = library().iter().filter(hit).collect();
    if found.len() > 12 {
        let mut all: std::collections::BTreeMap<&str, std::collections::BTreeMap<&str, Vec<&str>>> = Default::default();
        for i in found {
            all.entry(i.section).or_default().entry(i.cat).or_default().push(i.name);
        }
        return done(json!(all));
    }
    let list = found.into_iter().map(|i| {
        let mut op = match &i.what {
            What::Filter(op) | What::Generator(op) => op.clone(),
            What::Transition | What::Sound | What::SoundTransition => Op::Fx(crate::fx::Fx::named(i.name)),
            What::Title(_) | What::Adjustment => Op::MediaIn,
        };
        let values = values_of(&op);
        let ranges: Map<String, Value> = op.params().into_iter().map(|p| (p.name.into(), json!([p.range.start(), p.range.end()]))).collect();
        json!({ "name": i.name, "section": i.section, "folder": i.cat, "settings": values, "ranges": ranges })
    });
    done(list.collect::<Vec<_>>().into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tests::Rig;

    /// Do what `ai` asks for through the pipe, as an AI app would, while the window runs.
    fn with_ai<T: Send + 'static>(r: &mut Rig, ai: impl FnOnce(&dyn Fn(&str, Value) -> Result<Value, String>) -> T + Send + 'static) -> T {
        let t = std::thread::spawn(move || {
            ai(&|tool, args| {
                let line = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": tool, "arguments": args } }).to_string();
                let start = std::time::Instant::now();
                let back = loop {
                    match crate::mcp::ask(&pipe_name(), &line) {
                        Ok(b) => break b,
                        Err(e) if start.elapsed().as_secs() > 10 => panic!("{e}"),
                        Err(_) => std::thread::sleep(std::time::Duration::from_millis(20)),
                    }
                };
                let v: Value = serde_json::from_str(&back).unwrap();
                let c = &v["result"]["content"][0];
                match (v["result"]["isError"].as_bool(), c["text"].as_str()) {
                    (Some(true), Some(e)) => Err(e.into()),
                    (Some(false), Some(t)) => Ok(serde_json::from_str(t).unwrap()),
                    (Some(false), None) => Ok(c.clone()),
                    _ => panic!("{v}"),
                }
            })
        });
        while !t.is_finished() {
            r.step(vec![]);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        t.join().unwrap()
    }

    #[test]
    fn an_ai_app_edits_from_start_to_finish() {
        let dir = std::env::temp_dir().join("rustcut-test").join("ai");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("out")).unwrap();
        let clip = dir.join("beach.mp4");
        crate::export::tests::make_clip(&clip, 4);
        let mut r = Rig::new(&std::env::temp_dir().join("rustcut-test").join("ai-library"));
        r.app.prefs.render_dir = Some(dir.join("out"));
        r.step(vec![]);
        assert!(crate::mcp::ask(&pipe_name(), "{}").is_err(), "off until it's switched on");
        r.app.prefs.ai = true;
        r.step(vec![]);
        let path = clip.display().to_string();
        with_ai(&mut r, move |ai| {
            let names = |v: &Value| v["clips"].as_array().unwrap().iter().map(|c| c["clip"].as_str().unwrap().to_string()).collect::<Vec<_>>();
            assert_eq!(ai("get_project", json!({})).unwrap()["project"], "Rig");
            assert!(ai("import_media", json!({ "paths": ["\\\\server\\share\\a.mp4"] })).unwrap_err().contains("full path"));
            assert!(ai("import_media", json!({ "paths": ["C:\\no\\such.mp4"] })).is_err());
            let v = ai("import_media", json!({ "paths": [path] })).unwrap();
            assert_eq!((v["media"][0]["name"].clone(), v["media"][0]["picture"].clone()), (json!("beach.mp4"), json!([1280, 720])));

            // Two pieces, one after the other, then a copy above them.
            assert_eq!(names(&ai("add_clip", json!({ "media": "beach.mp4", "source_out": 2 })).unwrap()), ["V1@0"]);
            assert_eq!(names(&ai("add_clip", json!({ "media": "beach.mp4", "source_in": 1, "source_out": 3 })).unwrap()), ["V1@2"]);
            assert!(ai("add_clip", json!({ "media": "beach.mp4", "source_in": 3, "source_out": 9 })).is_err());
            assert!(ai("add_clip", json!({ "media": "sea.mp4" })).unwrap_err().contains("import_media"));
            assert_eq!(names(&ai("move_clips", json!({ "clips": ["V1@2"], "to": 5.5, "copy": true })).unwrap()).len(), 2);
            assert_eq!(names(&ai("split", json!({ "at": [0.5, 1.0] })).unwrap()), ["V1@0.5", "A1@0.5", "V1@1", "A1@1"]);
            ai("delete", json!({ "clips": ["V1@0.5"] })).unwrap();
            assert_eq!(ai("get_project", json!({})).unwrap()["duration"], 7.0);
            ai("delete", json!({ "from": 3.0, "to": 7.0 })).unwrap();
            let v = ai("trim_clip", json!({ "clip": "V1@1.5", "end": 2.5 })).unwrap();
            assert_eq!((v["clips"][0]["end"].clone(), v["clips"][0]["linked"].clone()), (json!(2.5), json!(["A1@1.5"])));

            // Settings go to the right half; what can't be is said, and changes nothing.
            let v = ai("set_clip", json!({ "clips": ["V1@0"], "size": 1.5, "aspect": 2, "x": 0.25, "opacity": 0.5, "volume": -6, "fade_in": 0.2, "remove_noise": 0.5 })).unwrap();
            assert_eq!((v["clips"][0]["picture"]["size"].clone(), v["clips"][1]["volume"].clone(), v["clips"][1]["remove_noise"].clone()), (json!(1.5), json!(-6.0), json!(0.5)));
            assert_eq!(v["clips"][0]["picture"]["aspect"], 2.0);
            assert!(ai("set_clip", json!({ "clips": ["V1@0"], "volume": 3, "opacity": 7 })).unwrap_err().contains("0 to 1"));
            assert_eq!(ai("get_project", json!({})).unwrap()["tracks"][1]["clips"][0]["volume"], -6.0);
            ai("set_clip", json!({ "clips": ["A1@0"], "remove_noise": 0 })).unwrap();
            ai("grade_clips", json!({ "clips": ["V1@0"], "contrast": 1.2, "gain": [0.0, 0.0, 0.0, 0.1] })).unwrap();
            assert!(ai("grade_clips", json!({ "clips": ["V1@0"], "gain": [1.0] })).is_err());
            let v = ai("animate", json!({ "clip": "V1@0", "value": "x", "keys": [[0, 0.0], [0.4, 1.0]], "ease": "Linear" })).unwrap();
            assert_eq!(v["clips"][0]["picture"]["animated"], json!(["Center X"]));
            let v = ai("animate", json!({ "clip": "V1@0", "value": "volume", "keys": [[0, -20.0], [0.4, 0.0]] })).unwrap();
            assert_eq!(v["clips"][0]["volume_keys"], json!([[0.0, -20.0], [0.4, 0.0]]));

            // The library.
            assert!(ai("list_library", json!({})).unwrap()["Titles"].is_object());
            let found = ai("list_library", json!({ "search": "blur", "section": "Effects" })).unwrap();
            let blur = found.as_array().unwrap().iter().find(|e| e["name"] == "Blur").unwrap();
            assert!(blur["ranges"]["Size"].is_array(), "{blur}");
            let v = ai("add_from_library", json!({ "name": "Cross Dissolve", "clip": "V1@1.5", "duration": 0.4 })).unwrap();
            assert_eq!(v["clips"][0]["transition_at_start"], json!({ "name": "Cross Dissolve", "duration": 0.4 }));
            // Named on the sound, it still goes on the picture.
            let v = ai("add_from_library", json!({ "name": "blur", "clip": "A1@1.5", "settings": { "Size": 9 } })).unwrap();
            let e = &v["clips"][0]["effects"][0];
            assert_eq!((v["clips"][0]["clip"].clone(), e["settings"]["Size"].clone()), (json!("V1@1.5"), json!(9.0)));
            assert!(ai("set_effect", json!({ "clip": "V1@1.5", "effect": e["name"], "settings": { "Sizzle": 1 } })).unwrap_err().contains("Size"));
            let v = ai("set_effect", json!({ "clip": "V1@1.5", "effect": e["name"], "settings": { "size": 20 } })).unwrap();
            assert_eq!(v["clips"][0]["effects"][0]["settings"]["Size"], 20.0);
            let v = ai("set_effect", json!({ "clip": "V1@1.5", "effect": e["name"], "remove": true })).unwrap();
            assert!(v["clips"][0]["effects"].is_null());
            let v = ai("add_from_library", json!({ "name": "Echo", "clip": "V1@1.5" })).unwrap();
            assert_eq!((v["clips"][0]["clip"].clone(), v["clips"][0]["effects"][0]["name"].clone()), (json!("A1@1.5"), json!("Echo")));
            ai("add_marker", json!({ "at": 1, "name": "Here" })).unwrap();
            ai("add_subtitles", json!({ "captions": [{ "start": 1, "end": 2, "text": "two" }, { "start": 0, "end": 1, "text": "one" }] })).unwrap();
            assert_eq!(ai("undo", json!({ "steps": 2 })).unwrap()["steps"], 2);
            let v = ai("get_project", json!({})).unwrap();
            assert_eq!((v["markers"].clone(), v["tracks"].as_array().unwrap().len()), (json!([]), 2));
            assert_eq!(ai("run_command", json!({ "command": "toggle_clip", "select": ["V1@0"] })).unwrap()["changed"], true);
            ai("undo", json!({})).unwrap();
            assert!(ai("run_command", json!({ "command": "import" })).is_err());
            assert!(ai("run_command", json!({})).unwrap()["split"].is_string());

            // A picture of it, and the finished file.
            let v = ai("see_frame", json!({ "at": 2.0, "width": 320 })).unwrap();
            assert!(v["mimeType"] == "image/jpeg" && v["data"].as_str().unwrap().starts_with("/9j/"));
            assert!(ai("see_frame", json!({ "at": 99 })).unwrap_err().contains("ends at 2.5"));
            let v = ai("auto_edit", json!({ "action": "normalize", "clips": ["V1@1.5"] })).unwrap();
            assert!(!v["result"].as_str().unwrap().is_empty());
            let file = ai("render", json!({ "preset": "Fast Draft", "name": "a/b" })).unwrap()["file"].as_str().unwrap().to_string();
            assert!(file.ends_with("a_b.mp4"));
            let start = std::time::Instant::now();
            loop {
                let state = ai("get_project", json!({})).unwrap()["renders"][0]["state"].as_str().unwrap().to_string();
                assert!(!state.starts_with("failed") && start.elapsed().as_secs() < 60, "{state}");
                if state == "done" {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            assert!(std::fs::metadata(file).unwrap().len() > 1000);

            // Timelines and projects.
            let v = ai("set_timeline", json!({ "create": "Tall", "width": 1080, "height": 1920, "fps": 29.97, "zoom_to_fit": true })).unwrap();
            assert_eq!(v["zoom_to_fit"], true);
            assert_eq!((v["timeline"].clone(), v["width"].clone(), v["fps"].clone()), (json!("Tall"), json!(1080), json!(29.97)));
            assert_eq!(ai("set_timeline", json!({ "open": "Timeline 1" })).unwrap()["duration"], 2.5);
            assert_eq!(ai("open_project", json!({ "name": "Second", "create": true })).unwrap()["project"], "Second");
            assert_eq!(ai("open_project", json!({ "name": "rig" })).unwrap()["duration"], 2.5);
            assert!(ai("open_project", json!({ "name": "nope" })).unwrap_err().contains("Second"));
        });
        // While a window waits for the person, it's hands off.
        r.app.dialog = Some(crate::app::Dialog::NewProject("x".into()));
        with_ai(&mut r, |ai| assert!(ai("delete", json!({ "clips": ["V1@0"] })).unwrap_err().contains("close it")));
        r.app.dialog = None;
        r.app.prefs.ai = false;
        r.step(vec![]);
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(crate::mcp::ask(&pipe_name(), "{}").is_err(), "switched off");
    }

    /// Whatever an AI sends, there's an answer and a timeline that holds together.
    #[test]
    fn nonsense_is_refused() {
        let mut r = Rig::new(&std::env::temp_dir().join("rustcut-test").join("ai-nonsense"));
        let ctx = r.ctx().clone();
        let bad = [json!(null), json!(-1), json!(1e300), json!("V1@"), json!("V0@0"), json!("é@0"), json!("V1@NaN"), json!([]), json!([[]]), json!([1e300, 2, 3, 4]), json!({ "a": 1 }), json!(true), json!("")];
        let i = library().iter().position(|i| i.section == "Titles").unwrap();
        r.app.place_generated(i, 0, SEC, None);
        r.app.page = Page::Edit;
        let line = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }).to_string();
        let tools: Value = serde_json::from_str(&crate::mcp::handle(&line, &|_, _| panic!()).unwrap()).unwrap();
        for t in tools["result"]["tools"].as_array().unwrap() {
            let name = t["name"].as_str().unwrap();
            if ["open_project", "render", "run_command"].contains(&name) {
                continue; // these take any words
            }
            for prop in t["inputSchema"]["properties"].as_object().unwrap().keys() {
                for v in &bad {
                    for clip in [json!("V1@0"), v.clone()] {
                        let mut a = json!({ "clip": clip, "clips": [clip], "at": 0.5 });
                        a[prop] = v.clone();
                        let _ = r.app.ai_do(name, &a, &ctx);
                        assert!(r.app.timeline.clip_count() < 500 && r.app.timeline.duration() < 100_000 * SEC, "{name} {a}");
                        if r.app.timeline.clip_count() == 0 {
                            r.app.undo();
                        }
                    }
                }
            }
        }
        r.step(vec![]);
    }
}
