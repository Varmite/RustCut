//! Compound clips: a timeline that plays inside another one as if it were a file. The clip's pool item has the path
//! `timeline:<id>#<hash>`, and `Decoder::open` on that renders the timeline. The hash is that of its content, so an edit
//! inside gives another path: caches, waveforms and players notice by themselves. A published version never changes and can
//! only show versions that were there before it, so nothing can end up inside itself.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};

use serde::{Deserialize, Serialize};

use crate::mf::Info;
use crate::monitor::Fps;
use crate::player::Program;

#[derive(Serialize, Deserialize)]
pub struct Nest {
    pub program: Program,
    pub fps: Fps,
    pub info: Info,
}

// shortcut: every version stays until the app ends (a queued render may need it); drop old ones if long sessions grow by it.
static NESTS: LazyLock<Mutex<HashMap<PathBuf, Arc<Nest>>>> = LazyLock::new(Default::default);

/// Which timeline a path stands for; None for a file.
pub fn id(p: &Path) -> Option<u64> {
    p.to_str()?.strip_prefix("timeline:")?.split('#').next()?.parse().ok()
}

/// The path of timeline `id` as it's saved: without a version.
pub fn path(id: u64) -> PathBuf {
    format!("timeline:{id}").into()
}

pub fn saved(p: &Path) -> PathBuf {
    id(p).map_or_else(|| p.into(), path)
}

pub fn get(p: &Path) -> Option<Arc<Nest>> {
    NESTS.lock().unwrap().get(p).cloned()
}

/// Make this version of timeline `id` playable. Returns its path.
pub fn publish(id: u64, n: Nest) -> PathBuf {
    let mut h = DefaultHasher::new();
    format!("{:?}{:?}{:?}", n.program, n.fps, n.info).hash(&mut h);
    let p: PathBuf = format!("timeline:{id}#{:016x}", h.finish()).into();
    NESTS.lock().unwrap().entry(p.clone()).or_insert_with(|| Arc::new(n));
    p
}

/// Make a version from an earlier start playable again, under the path it had.
pub fn restore(p: PathBuf, n: Nest) {
    NESTS.lock().unwrap().entry(p).or_insert_with(|| Arc::new(n));
}

/// Every compound clip `p` shows, those inside others too.
pub fn inside(p: &Program, out: &mut HashMap<PathBuf, Arc<Nest>>) {
    for f in p.paths() {
        if !out.contains_key(f) && let Some(n) = get(f) {
            out.insert(f.clone(), n.clone());
            inside(&n.program, out);
        }
    }
}

/// Every file `tracks` sound from, also inside compound clips.
pub fn sounds(tracks: &[Vec<crate::player::Seg>]) -> Vec<PathBuf> {
    tracks.iter().flatten().filter_map(|s| s.path.as_ref()).flat_map(|f| get(f).map_or_else(|| vec![f.clone()], |n| sounds(&n.program.audio))).collect()
}

/// Every file `p` uses, also those inside compound clips.
pub fn files(p: &Program) -> Vec<PathBuf> {
    p.paths().flat_map(|f| get(f).map_or_else(|| vec![f.clone()], |n| files(&n.program))).collect()
}
