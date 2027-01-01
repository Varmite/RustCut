//! Projects on disk. The library is a folder of projects; each one is a folder holding
//! `project.json` and an optional `thumb.rgba` (u32 LE width, u32 LE height, then RGBA bytes).

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::mf::Info;
use crate::timeline::Timeline;

/// File extension for exported projects.
pub const EXT: &str = "rcproj";
/// Files exported before the app got its present name.
pub const OLD_EXT: &str = "ddproj";

#[derive(Serialize, Deserialize, Clone, Default, Debug, PartialEq)]
pub struct Meta {
    pub description: String,
    pub keywords: String,
    pub comments: String,
    /// The source time of the frame shown as its picture, when one was picked.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub poster: Option<i64>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct MediaRef {
    pub path: PathBuf,
    pub name: String,
    /// Index into `Project::bins`.
    pub bin: usize,
    pub info: Info,
    #[serde(default)]
    pub meta: Meta,
}

/// A timeline in the media pool.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct NamedTimeline {
    pub name: String,
    #[serde(default)]
    pub bin: usize,
    /// Empty for the open timeline: its content is `Project::timeline`.
    #[serde(default)]
    pub timeline: Timeline,
    #[serde(default)]
    pub view: View,
    /// What compound clips showing this timeline find it by. 0: none ever did.
    #[serde(default, skip_serializing_if = "none")]
    pub id: u64,
}

fn none(id: &u64) -> bool {
    *id == 0
}

/// Where the playhead was and what the Edit timeline showed (`pps` 0: not looked at yet). Saved along, but no edit
/// by itself: two timelines are equal whatever their views.
#[derive(Serialize, Deserialize, Clone, Copy, Default, Debug)]
pub struct View {
    pub playhead: i64,
    pub pps: f64,
    pub scroll: f64,
}

impl PartialEq for View {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl NamedTimeline {
    pub fn new(name: &str, bin: usize) -> Self {
        Self { name: name.into(), bin, timeline: Timeline::default(), view: View::default(), id: 0 }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Project {
    pub name: String,
    pub created: u64,
    pub modified: u64,
    /// Bins are folders: `bins[0]` is always the master bin, and `bin_parent[i]` is the bin that holds
    /// bin `i` (always an earlier one, so the tree has no loops; the master's is itself).
    pub bins: Vec<String>,
    #[serde(default)]
    pub bin_parent: Vec<usize>,
    pub media: Vec<MediaRef>,
    /// The open timeline.
    #[serde(default)]
    pub timeline: Timeline,
    /// Every timeline, the open one (`current`) included with its content left empty.
    #[serde(default)]
    pub timelines: Vec<NamedTimeline>,
    #[serde(default)]
    pub current: usize,
    /// The Color page's gallery.
    #[serde(default)]
    pub stills: Vec<Still>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub smart_bins: Vec<SmartBin>,
}

/// A bin that fills itself with the pool's clips that fit its rules.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct SmartBin {
    pub name: String,
    /// One fitting rule is enough.
    pub any: bool,
    pub rules: Vec<Rule>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Rule {
    #[serde(default)]
    pub not: bool,
    pub test: Test,
}

/// Builds that don't know one of these can't open the project: never rename them.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub enum Test {
    /// A moving picture; sound without a picture; a still.
    Video,
    Sound,
    Photo,
    Name(String),
    Keywords(String),
    /// The longer side is at least this.
    Size(u32),
    Rate((u32, u32)),
    /// It's on a timeline.
    Used,
}

impl SmartBin {
    pub fn holds(&self, m: &Info, name: &str, keywords: &str, used: bool) -> bool {
        let has = |s: &str, q: &str| s.to_lowercase().contains(&q.trim().to_lowercase());
        let fps = |r: (u32, u32)| r.0 as f64 / r.1.max(1) as f64;
        let mut fits = self.rules.iter().map(|r| {
            r.not
                != match &r.test {
                    Test::Video => m.has_video() && !m.still,
                    Test::Sound => !m.has_video() && m.has_audio,
                    Test::Photo => m.still,
                    Test::Name(q) => has(name, q),
                    Test::Keywords(q) => has(keywords, q),
                    Test::Size(n) => m.width.max(m.height) >= *n,
                    Test::Rate(r) => m.has_video() && !m.still && (fps(m.fps) - fps(*r)).abs() < 0.01,
                    Test::Used => used,
                }
        });
        if self.any && !self.rules.is_empty() { fits.any(|x| x) } else { fits.all(|x| x) }
    }
}

/// A grade kept with the picture it was made on.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Still {
    pub label: String,
    pub grade: crate::grade::Grade,
    pub size: [usize; 2],
    /// A small picture: RGB as hex.
    pub picture: String,
    /// The number of its bigger picture, kept beside the project (`Library::still`). 0: it has none.
    #[serde(default)]
    pub file: u64,
}

impl Project {
    pub fn new(name: &str) -> Self {
        let now = now();
        let mut p = Self { name: name.into(), created: now, modified: now, bins: Vec::new(), bin_parent: Vec::new(), media: Vec::new(), timeline: Timeline::default(), timelines: Vec::new(), current: 0, stills: Vec::new(), smart_bins: Vec::new() };
        p.normalize();
        p
    }

    /// Make a project from an older or damaged file consistent: a master bin, a parent for every bin
    /// (earlier than it), media and timelines in bins that exist, at least one timeline.
    pub fn normalize(&mut self) {
        if self.bins.is_empty() {
            self.bins.push("Master".into());
        }
        self.bin_parent.resize(self.bins.len(), 0);
        for (i, p) in self.bin_parent.iter_mut().enumerate() {
            if *p >= i {
                *p = 0;
            }
        }
        if self.timelines.is_empty() {
            self.timelines.push(NamedTimeline::new("Timeline 1", 0));
            self.current = 0;
        }
        self.current = self.current.min(self.timelines.len() - 1);
        let looks = std::iter::once(&mut self.timeline).chain(self.timelines.iter_mut().map(|t| &mut t.timeline)).flat_map(|t| &mut t.video).flat_map(|t| &mut t.clips);
        for g in looks.filter_map(|c| c.grade.as_mut()).filter(|g| g.nodes().any(|n| n.s_curve.is_none())) {
            std::sync::Arc::make_mut(g).settle();
        }
        let clips = std::iter::once(&mut self.timeline).chain(self.timelines.iter_mut().map(|t| &mut t.timeline)).flat_map(|t| &mut t.video).flat_map(|t| &mut t.clips);
        clips.for_each(|c| c.version = c.version.min(c.versions.len().saturating_sub(1)));
        self.stills.iter_mut().for_each(|s| s.grade.settle());
        let n = self.bins.len();
        for m in &mut self.media {
            if m.bin >= n {
                m.bin = 0;
            }
        }
        for t in &mut self.timelines {
            if t.bin >= n {
                t.bin = 0;
            }
        }
        // Kinds of nodes have gained inputs (mask shapes had none).
        let tracks = self.timelines.iter_mut().map(|t| &mut t.timeline).chain([&mut self.timeline]).flat_map(|t| t.video.iter_mut());
        for comp in tracks.flat_map(|t| &mut t.clips).filter_map(|c| c.comp.as_mut()) {
            if comp.nodes.iter().any(|n| n.inputs.len() < n.op.inputs().len()) {
                let nodes = &mut std::sync::Arc::make_mut(comp).nodes;
                nodes.iter_mut().for_each(|n| n.inputs.resize(n.op.inputs().len().max(n.inputs.len()), None));
            }
        }
    }
}

/// Bins in tree order with their depth: each bin is followed by the bins inside it.
pub fn bin_tree(parent: &[usize]) -> Vec<(usize, usize)> {
    fn walk(parent: &[usize], b: usize, depth: usize, out: &mut Vec<(usize, usize)>) {
        out.push((b, depth));
        for c in (1..parent.len()).filter(|&c| parent[c] == b) {
            walk(parent, c, depth + 1, out);
        }
    }
    let mut out = Vec::new();
    if !parent.is_empty() {
        walk(parent, 0, 0, &mut out);
    }
    out
}

/// Remove bin `i` (not the master). What it held, bins included, moves up into its parent.
/// Returns where each old bin index now is, to move media and timelines with.
pub fn remove_bin(bins: &mut Vec<String>, parent: &mut Vec<usize>, i: usize) -> Vec<usize> {
    assert!(i > 0 && i < bins.len(), "the master bin stays");
    let up = parent[i];
    let map: Vec<usize> = (0..bins.len()).map(|b| if b == i { up } else { b }).map(|b| if b > i { b - 1 } else { b }).collect();
    bins.remove(i);
    parent.remove(i);
    for p in parent.iter_mut() {
        *p = map[*p];
    }
    map
}

#[derive(Clone)]
pub struct Thumb {
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
}

pub struct Entry {
    pub id: String,
    pub project: Project,
    pub thumb: Option<Thumb>,
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// The app's folder in `%APPDATA%` or `%LOCALAPPDATA%`.
pub fn app_dir(var: &str) -> PathBuf {
    settle(&std::env::var_os(var).map_or_else(std::env::temp_dir, PathBuf::from), !cfg!(test))
}

/// The app was called Danvinci Dissolve at first: a folder by that name is renamed. If it can't be (that app is open),
/// it's used as it is until next time.
fn settle(base: &Path, rename: bool) -> PathBuf {
    let (old, new) = (base.join("Danvinci Dissolve"), base.join("RustCut"));
    if rename && !new.exists() {
        let _ = fs::rename(&old, &new);
    }
    // Asked again after trying: another thread may have done it meanwhile.
    if new.exists() || !old.exists() { new } else { old }
}

#[derive(Clone)]
pub struct Library {
    pub root: PathBuf,
}

impl Library {
    /// `%APPDATA%\RustCut\Projects`, or `RUSTCUT_LIBRARY` if set (tests, portable installs).
    pub fn default_root() -> PathBuf {
        if let Some(dir) = std::env::var_os("RUSTCUT_LIBRARY") {
            return PathBuf::from(dir);
        }
        app_dir("APPDATA").join("Projects")
    }

    fn dir(&self, id: &str) -> PathBuf {
        self.root.join(id)
    }

    /// Every readable project, newest first. Damaged ones are skipped, never deleted.
    pub fn list(&self) -> Vec<Entry> {
        let mut out: Vec<Entry> = fs::read_dir(&self.root)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let id = e.file_name().to_string_lossy().into_owned();
                let project = self.load(&id).ok()?;
                Some(Entry { thumb: read_thumb(&self.dir(&id).join("thumb.rgba")), id, project })
            })
            .collect();
        out.sort_by(|a, b| b.project.modified.cmp(&a.project.modified));
        out
    }

    /// `base`, or `base 2`, `base 3`… so names stay unique like file names.
    pub fn unique_name(&self, base: &str) -> String {
        let taken: Vec<String> = self.list().into_iter().map(|e| e.project.name.to_lowercase()).collect();
        let base = if base.trim().is_empty() { "Untitled Project" } else { base.trim() };
        (1..)
            .map(|n| if n == 1 { base.to_owned() } else { format!("{base} {n}") })
            .find(|n| !taken.contains(&n.to_lowercase()))
            .unwrap()
    }

    pub fn create(&self, name: &str) -> io::Result<(String, Project)> {
        let mut project = Project::new(&self.unique_name(name));
        let id = self.save_new(&mut project)?;
        Ok((id, project))
    }

    fn save_new(&self, project: &mut Project) -> io::Result<String> {
        let mut id = format!("{:x}", SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos()));
        while self.dir(&id).exists() {
            id.push('0');
        }
        fs::create_dir_all(self.dir(&id))?;
        self.save(&id, project, None)?;
        Ok(id)
    }

    /// Keep a project to this window for as long as the file returned lives; None where that can't be told.
    /// An error: another window has it.
    pub fn lock(&self, id: &str) -> io::Result<Option<fs::File>> {
        use std::os::windows::fs::OpenOptionsExt;
        match fs::OpenOptions::new().create(true).truncate(false).write(true).share_mode(0).open(self.dir(id).join("open.lock")) {
            Ok(f) => Ok(Some(f)),
            Err(e) if e.raw_os_error() == Some(32) => Err(io::Error::other("it's open in another RustCut window")),
            Err(_) => Ok(None), // a folder that can't be written says so when it's saved
        }
    }

    pub fn load(&self, id: &str) -> io::Result<Project> {
        read_project(&self.dir(id).join("project.json"))
    }

    /// Write via a temp file and rename, so a crash mid-save can't destroy the project.
    pub fn save(&self, id: &str, project: &mut Project, thumb: Option<&Thumb>) -> io::Result<()> {
        project.modified = now();
        let dir = self.dir(id);
        write_atomic(&dir.join("project.json"), serde_json::to_vec_pretty(project)?.as_slice())?;
        if let Some(t) = thumb {
            write_thumb(&dir.join("thumb.rgba"), t)?;
        }
        Ok(())
    }

    fn backup_dir(&self, id: &str) -> PathBuf {
        self.dir(id).join("backups")
    }

    /// A project's backups with when they were made (unix time), newest first.
    pub fn backups(&self, id: &str) -> Vec<(u64, PathBuf)> {
        let mut all: Vec<(u64, PathBuf)> = fs::read_dir(self.backup_dir(id))
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e == "json"))
            .filter_map(|p| Some((p.file_stem()?.to_str()?.parse().ok()?, p)))
            .collect();
        all.sort_by(|a, b| b.0.cmp(&a.0));
        all
    }

    /// Call before a save: puts a copy of what's on disk aside, unless the last copy is under ten minutes old.
    pub fn backup(&self, id: &str) -> io::Result<()> {
        let (now, all) = (now(), self.backups(id));
        let file = self.dir(id).join("project.json");
        // Either way: one from while the PC's clock was ahead mustn't stop them.
        if all.iter().any(|b| now.abs_diff(b.0) < 600) || !file.exists() {
            return Ok(());
        }
        let dir = self.backup_dir(id);
        fs::create_dir_all(&dir)?;
        let new = dir.join(format!("{now}.json"));
        fs::copy(file, &new)?;
        let times: Vec<u64> = std::iter::once(now).chain(all.iter().map(|b| b.0)).collect();
        let keep = kept(&times, now);
        for (t, p) in all {
            if !keep.contains(&t) {
                let _ = fs::remove_file(p);
            }
        }
        Ok(())
    }

    fn still_path(&self, id: &str, file: u64) -> PathBuf {
        self.dir(id).join("stills").join(format!("{file:x}.rgba"))
    }

    /// Keep a still's bigger picture; returns its number.
    pub fn keep_still(&self, id: &str, t: &Thumb) -> io::Result<u64> {
        fs::create_dir_all(self.dir(id).join("stills"))?;
        let mut file = SystemTime::now().duration_since(UNIX_EPOCH).map_or(1, |d| d.as_micros() as u64);
        while self.still_path(id, file).exists() {
            file += 1;
        }
        write_thumb(&self.still_path(id, file), t)?;
        Ok(file)
    }

    pub fn still(&self, id: &str, file: u64) -> Option<Thumb> {
        read_thumb(&self.still_path(id, file))
    }

    pub fn drop_still(&self, id: &str, file: u64) {
        let _ = fs::remove_file(self.still_path(id, file));
    }

    pub fn rename(&self, id: &str, name: &str) -> io::Result<String> {
        let _lock = self.lock(id)?;
        let (mut p, new) = (self.load(id)?, name.trim());
        if p.name == new {
            return Ok(p.name);
        }
        p.name = if p.name.to_lowercase() == new.to_lowercase() { new.to_owned() } else { self.unique_name(name) };
        self.save(id, &mut p, None)?;
        Ok(p.name)
    }

    pub fn delete(&self, id: &str) -> io::Result<()> {
        self.lock(id)?;
        fs::remove_dir_all(self.dir(id))
    }

    pub fn export(&self, id: &str, dest: &Path) -> io::Result<()> {
        write_atomic(dest, serde_json::to_vec_pretty(&self.load(id)?)?.as_slice())
    }

    /// Add a project from an exported file under a fresh id (and a unique name).
    pub fn import(&self, src: &Path) -> io::Result<String> {
        let mut p = read_project(src)?;
        p.name = self.unique_name(&p.name);
        self.save_new(&mut p)
    }
}

/// Which backups to keep, of `times` newest first: the last six, then the first of each hour for eight hours and of each
/// day for a week. (The first, so that it stays the same one as more are made.)
fn kept(times: &[u64], now: u64) -> Vec<u64> {
    let mut keep: Vec<u64> = times.iter().copied().take(6).collect();
    for (span, count) in [(3600, 8), (86_400, 7)] {
        for k in 0..count {
            keep.extend(times.iter().copied().filter(|t| (now / span).checked_sub(t / span) == Some(k)).min());
        }
    }
    keep
}

fn read_project(path: &Path) -> io::Result<Project> {
    let mut p: Project = serde_json::from_slice(&fs::read(path)?)?;
    p.normalize();
    Ok(p)
}

pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = path.with_extension("tmp");
    let mut f = fs::File::create(&tmp)?;
    io::Write::write_all(&mut f, bytes)?;
    f.sync_all()?; // on disk before it replaces the old file, or a power cut could leave an empty project
    drop(f);
    fs::rename(&tmp, path)
}

fn write_thumb(path: &Path, t: &Thumb) -> io::Result<()> {
    let mut bytes = Vec::with_capacity(8 + t.rgba.len());
    bytes.extend((t.width as u32).to_le_bytes());
    bytes.extend((t.height as u32).to_le_bytes());
    bytes.extend(&t.rgba);
    write_atomic(path, &bytes)
}

fn read_thumb(path: &Path) -> Option<Thumb> {
    let b = fs::read(path).ok()?;
    let width = u32::from_le_bytes(b.get(0..4)?.try_into().ok()?) as usize;
    let height = u32::from_le_bytes(b.get(4..8)?.try_into().ok()?) as usize;
    let rgba = b.get(8..8 + width * height * 4)?.to_vec();
    Some(Thumb { width, height, rgba })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Everything a project can hold survives a save and load exactly: every node type with keyframes and
    /// tracked paths, a grade with several nodes, a CST node and curves, and every clip setting.
    #[test]
    fn every_setting_survives_save_and_load() {
        use crate::comp::{Comp, Op};
        use crate::grade::Grade;
        use crate::timeline::{Clip, Kind};
        use std::sync::Arc;
        let mut comp = Comp::new();
        for (_, op) in Op::catalog() {
            let id = comp.add(op, [24.0, 48.0]);
            let n = comp.nodes.iter_mut().find(|n| n.id == id).unwrap();
            if let Some(name) = n.op.values().first().map(|v| v.0) {
                let mut c = crate::anim::Curve::default();
                c.set(0, 0.25);
                c.set(1_234_567, -0.75);
                n.anim.insert(name.to_string(), c);
            }
            if let Op::Tracker(t) = &mut n.op {
                t.path.insert(40_000, [0.125, 0.5]);
                t.path.insert(80_000, [0.25, 0.625]);
            }
            n.split.insert("Center".into());
        }
        let cst = crate::cst::Cst { in_gamut: crate::cst::Gamut::AppleWide, in_curve: crate::cst::Tf::AppleLog, ..Default::default() };
        let grade = Grade {
            lift: [0.1, -0.2, 0.05, 0.01],
            luma: [0.1, 0.2, -0.3],
            log_mid: [0.1, 0.0, -0.1, 0.05],
            log_range: [0.3, 0.6],
            hdr: crate::hdr::Hdr { space: Some((crate::cst::Gamut::AppleWide, crate::cst::Tf::AppleLog)), all: [0.1, 0.0, -0.1, 1.5], sat: 0.5, temp: 0.25, ..Default::default() },
            detail: -0.4,
            s_curve: Some(false),
            key_gain: 0.5,
            mixer: Some(crate::grade::Mixer { mono: true, ..Default::default() }),
            qualifier: Some(crate::grade::Qualifier { blur: 12.0, ratio: -0.5, ..Default::default() }),
            curves: [vec![[0.0, 0.1], [0.5, 0.6], [1.0, 0.9]], vec![], vec![[0.2, 0.3]], vec![]],
            label: "Base".into(),
            smart: Some(crate::smart::SmartMask { strokes: vec![crate::smart::Stroke { t: 5, points: vec![[0.25, 0.5]], add: false }], masks: [(5, "65536a".into())].into(), grow: 0.01, ..Default::default() }),
            pos: Some([48.0, 24.0]),
            more: vec![Grade { cst: Some(cst), off: true, pos: Some([168.0, 24.0]), ..Grade::default() }, Grade { saturation: 1.5, join: crate::grade::Join::Layer(crate::comp::Blend::Screen), ..Grade::default() }],
            ..Grade::default()
        };
        let mut p = Project::new("Everything");
        let clip = Clip { media: 0, start: 10, src_in: 3, src_out: 900, link: 7, comp: Some(Arc::new(comp)), grade: Some(Arc::new(grade)), cache: true, volume: -6.5, volume_keys: crate::anim::Curve { keys: vec![crate::anim::Key { t: 40, v: -3.0, interp: crate::anim::Interp::Linear, bend: [None, Some([5.0, 1.5])] }] }, pan: 0.25, disabled: true, fade_in: 12, fade_out: 34, color: Some(3), name: "Name".into(), adjust: true, sound_fx: Some(Arc::new(vec![crate::fx::Fx::named("Echo")])), trans_in: Some(crate::timeline::Trans { fx: crate::fx::Fx::named("Dip to Color"), len: 9, align: 1 }), trans_out: None, zoom: Some(crate::timeline::Zoom { ease: false, ..Default::default() }), rate: crate::timeline::Rate { speed: -0.5, from: 900, blend: true, points: vec![(5, 0.5), (90, 2.0)], ease: true, keep_pitch: true }, upscale: true, blend: crate::comp::Blend::SoftLight, clean: Some(crate::clean::Clean { strength: 0.4, ..Default::default() }), eq: Some(crate::afx::Eq { on: false, ..Default::default() }), versions: vec![crate::timeline::Version { name: "Warm".into(), grade: Some(Arc::new(crate::grade::Grade { saturation: 0.3, ..Default::default() })) }, crate::timeline::Version { name: "Cold".into(), grade: None }], version: 1, caption: true, words: vec![5, 90] };
        let tests = [Test::Video, Test::Sound, Test::Photo, Test::Name("a".into()), Test::Keywords("b".into()), Test::Size(1920), Test::Rate((25, 1)), Test::Used];
        p.smart_bins = vec![SmartBin { name: "Mine".into(), any: true, rules: tests.into_iter().map(|test| Rule { not: true, test }).collect() }];
        p.timeline.place(Kind::Video, 2, clip.clone());
        p.timeline.place(Kind::Audio, 1, Clip { comp: None, grade: None, ..clip });
        p.timeline.mark_in = Some(5);
        p.timeline.video[0].locked = true;
        (p.timeline.main_db, p.timeline.main_off) = (-4.5, true);
        p.timeline.video[1].subtitle = Some(Arc::new(crate::text::Text { wrap: 0.5, ..Default::default() }));
        let t = &mut p.timeline.audio[1];
        (t.name, t.color, t.eq) = ("Voices".into(), Some(4), Some(crate::afx::Eq { on: false, ..Default::default() }));
        let root = std::env::temp_dir().join(format!("rustcut-lib-all-{}", now()));
        let lib = Library { root: root.clone() };
        let (id, _) = lib.create("x").unwrap();
        lib.save(&id, &mut p, None).unwrap();
        let back = lib.load(&id).unwrap();
        fs::remove_dir_all(root).unwrap();
        assert!(back == p, "the reloaded project differs");
    }

    #[test]
    fn bins_nest_and_removing_one_moves_its_contents_up() {
        // Master ▸ A ▸ (B ▸ D), C
        let mut bins: Vec<String> = ["Master", "A", "B", "C", "D"].map(String::from).to_vec();
        let mut parent = vec![0, 0, 1, 0, 2];
        assert_eq!(bin_tree(&parent), vec![(0, 0), (1, 1), (2, 2), (4, 3), (3, 1)]);
        let map = remove_bin(&mut bins, &mut parent, 2);
        assert_eq!(bins, ["Master", "A", "C", "D"]);
        assert_eq!(parent, vec![0, 0, 0, 1], "D moved up into A");
        assert_eq!(map, vec![0, 1, 1, 2, 3], "what was in B is now in A");
        assert_eq!(bin_tree(&parent), vec![(0, 0), (1, 1), (3, 2), (2, 1)]);
    }

    #[test]
    fn smart_bins_go_by_their_rules() {
        let film = Info { width: 1080, height: 1920, fps: (30000, 1001), duration: 9, has_audio: true, still: false };
        let (sound, photo) = (Info { width: 0, height: 0, ..film.clone() }, Info { still: true, has_audio: false, ..film.clone() });
        let holds = |any: bool, rules: &[Test], m: &Info| SmartBin { any, rules: rules.iter().map(|t| Rule { not: false, test: t.clone() }).collect(), ..Default::default() }.holds(m, "Beach.mp4", "Sun, sea", true);
        for (test, want) in [
            (Test::Video, [true, false, false]),
            (Test::Sound, [false, true, false]),
            (Test::Photo, [false, false, true]),
            (Test::Name(" beach".into()), [true; 3]),
            (Test::Keywords("sand".into()), [false; 3]),
            (Test::Size(1920), [true, false, true]),
            (Test::Rate((30, 1)), [false; 3]),
            (Test::Rate((30000, 1001)), [true, false, false]),
            (Test::Used, [true; 3]),
        ] {
            for (m, want) in [&film, &sound, &photo].into_iter().zip(want) {
                assert_eq!(holds(false, &[test.clone()], m), want, "{test:?}");
                assert_eq!(SmartBin { rules: vec![Rule { not: true, test: test.clone() }], ..Default::default() }.holds(m, "Beach.mp4", "Sun, sea", true), !want);
            }
        }
        let two = [Test::Sound, Test::Used];
        assert!(!holds(false, &two, &film) && holds(true, &two, &film) && holds(false, &[], &film) && holds(true, &[], &film));
    }

    #[test]
    fn old_projects_get_a_timeline_and_bin_tree() {
        let clip = r#"{"media":0,"start":0,"src_in":0,"src_out":9,"grade":{"contrast":1.5,"more":[{}]}}"#;
        let old = r#"{"name":"Old","created":1,"modified":2,"bins":["Master","Shots"],"media":[],"timeline":{"video":[{"clips":[CLIP]}],"audio":[]}}"#.replace("CLIP", clip);
        let mut p: Project = serde_json::from_str(&old).unwrap();
        p.normalize();
        let g = p.timeline.video[0].clips[0].grade.as_ref().unwrap();
        assert!(g.s_curve == Some(false) && g.more[0] == Default::default(), "contrast stays the straight line it was");
        assert_eq!((p.timelines.len(), p.timelines[0].name.as_str(), p.current), (1, "Timeline 1", 0));
        assert_eq!(p.bin_parent, vec![0, 0]);
        // A damaged tree (a loop) is flattened to the master.
        p.bin_parent = vec![0, 1];
        p.timelines[0].bin = 9;
        p.normalize();
        assert_eq!((p.bin_parent[1], p.timelines[0].bin), (0, 0));
    }

    #[test]
    fn backups_are_made_thinned_out_and_open_as_new_projects() {
        // Ten minutes apart for three days: the last six, eight hours and three days are left.
        let now = 1_000 * 86_400;
        let mut have: Vec<u64> = Vec::new();
        for t in (now - 3 * 86_400..=now).step_by(600) {
            have.insert(0, t);
            let keep = kept(&have, t);
            have.retain(|t| keep.contains(t));
        }
        assert_eq!(have[..6], [0, 600, 1200, 1800, 2400, 3000].map(|a| now - a));
        assert!(have.contains(&(now - 7 * 3600)) && have.contains(&(now - 86_400)) && have.contains(&(now - 3 * 86_400)), "{have:?}");
        assert!(have.len() <= 6 + 8 + 4, "{}", have.len());

        let lib = Library { root: std::env::temp_dir().join(format!("rustcut-lib-backup-{}", super::now())) };
        let (id, mut p) = lib.create("Film").unwrap();
        p.bins.push("Before".into());
        lib.save(&id, &mut p, None).unwrap();
        lib.backup(&id).unwrap();
        p.bins.push("After".into());
        lib.save(&id, &mut p, None).unwrap();
        lib.backup(&id).unwrap();
        let all = lib.backups(&id);
        assert_eq!(all.len(), 1, "one every ten minutes");
        // One made while the PC's clock was years ahead doesn't stop new ones.
        fs::rename(&all[0].1, all[0].1.with_file_name(format!("{}.json", super::now() + 100_000_000))).unwrap();
        lib.backup(&id).unwrap();
        lib.backup(&id).unwrap();
        assert_eq!(lib.backups(&id).len(), 2);
        let all = &lib.backups(&id)[1..];
        let copy = lib.import(&all[0].1).unwrap();
        assert_eq!((lib.load(&copy).unwrap().bins.len(), lib.load(&id).unwrap().bins.len(), lib.list().len()), (3, 3, 2));
        fs::remove_dir_all(lib.root).unwrap();
    }

    #[test]
    fn library_roundtrip() {
        let root = std::env::temp_dir().join(format!("rustcut-lib-{}", now()));
        let lib = Library { root: root.clone() };
        let (id, mut p) = lib.create("Trip").unwrap();
        assert_eq!(p.name, "Trip");
        assert_eq!(lib.create("trip").unwrap().1.name, "trip 2", "names stay unique, case-insensitively");

        p.media.push(MediaRef {
            path: "C:/a.mp4".into(),
            name: "a.mp4".into(),
            bin: 0,
            info: Info { width: 1920, height: 1080, fps: (30, 1), duration: 5, has_audio: true, still: false },
            meta: Meta { keywords: "beach".into(), ..Default::default() },
        });
        use crate::timeline::{Clip, Kind};
        p.timeline.place(Kind::Video, 0, Clip { media: 0, start: 2, src_in: 1, src_out: 4, ..Clip::default() });
        p.timeline.add_marker(3);
        let thumb = Thumb { width: 2, height: 1, rgba: vec![1, 2, 3, 255, 4, 5, 6, 255] };
        lib.save(&id, &mut p, Some(&thumb)).unwrap();
        assert_eq!(lib.load(&id).unwrap(), p);
        let listed = lib.list();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed.iter().find(|e| e.id == id).unwrap().thumb.as_ref().unwrap().rgba, thumb.rgba);

        assert_eq!(lib.rename(&id, "été").unwrap(), "été");
        assert_eq!(lib.rename(&id, "Été").unwrap(), "Été", "only its capitals");
        // One window at a time.
        let open = lib.lock(&id).unwrap();
        assert!(open.is_some() && lib.lock(&id).is_err() && lib.rename(&id, "Holiday").is_err() && lib.delete(&id).is_err());
        drop(open);
        assert_eq!(lib.rename(&id, "Holiday").unwrap(), "Holiday");
        let file = root.join("x.rcproj");
        lib.export(&id, &file).unwrap();
        let copy = lib.import(&file).unwrap();
        assert_eq!(lib.load(&copy).unwrap().name, "Holiday 2");
        assert_eq!(lib.load(&copy).unwrap().timeline, p.timeline);

        // A damaged project is skipped by list(), not deleted.
        fs::write(root.join(&copy).join("project.json"), b"{broken").unwrap();
        assert_eq!(lib.list().len(), 2);
        assert!(root.join(&copy).exists());

        lib.delete(&id).unwrap();
        assert!(lib.load(&id).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    /// Projects made under the app's first name come along; a folder of the new name is never touched.
    #[test]
    fn the_old_folder_becomes_the_new_one() {
        let base = std::env::temp_dir().join(format!("rustcut-settle-{}", now()));
        let (old, new) = (base.join("Danvinci Dissolve"), base.join("RustCut"));
        assert_eq!(settle(&base, true), new);
        fs::create_dir_all(old.join("Projects")).unwrap();
        fs::write(old.join("Projects").join("a.json"), "mine").unwrap();
        assert_eq!(settle(&base, false), old);
        // Something open in it: it can't be renamed, so it's used where it is.
        let open = fs::File::open(old.join("Projects").join("a.json")).unwrap();
        let there = settle(&base, true);
        assert_eq!(fs::read_to_string(there.join("Projects").join("a.json")).unwrap(), "mine");
        drop(open);
        assert_eq!(settle(&base, true), new);
        assert!(!old.exists() && fs::read_to_string(new.join("Projects").join("a.json")).unwrap() == "mine");
        fs::create_dir_all(&old).unwrap();
        assert_eq!(settle(&base, true), new);
        assert!(old.exists() && new.join("Projects").join("a.json").exists());
        fs::remove_dir_all(base).unwrap();
    }
}
