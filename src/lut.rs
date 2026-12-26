//! 3D LUTs from `.cube` files. Imported ones are copied to `<library>\LUTs` and a grade refers to them by
//! file name, so projects stay small. A file there is never changed, so names double as cache keys.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};

pub struct Lut {
    n: usize,
    lo: [f32; 3],
    hi: [f32; 3],
    /// n³ colours, red changing fastest.
    table: Vec<[f32; 3]>,
}

impl Lut {
    pub fn parse(text: &str) -> Result<Self, String> {
        let (mut n, mut lo, mut hi, mut table) = (0, [0.0; 3], [1.0; 3], Vec::new());
        for line in text.trim_start_matches('\u{feff}').lines().map(str::trim) {
            let mut words = line.split_whitespace();
            let Some(first) = words.next().filter(|w| !w.starts_with('#')) else { continue };
            let three = |w: &[&str]| -> Option<[f32; 3]> {
                let v: Vec<f32> = w.iter().map_while(|x| x.parse().ok()).filter(|v: &f32| v.is_finite()).collect();
                v.try_into().ok()
            };
            let rest: Vec<&str> = words.collect();
            let bad = || format!("can't read the line \"{line}\"");
            match first {
                "LUT_3D_SIZE" => n = rest.first().and_then(|v| v.parse().ok()).filter(|n| (2..=129).contains(n)).ok_or_else(bad)?,
                "LUT_1D_SIZE" => return Err("it's a 1D LUT; only 3D ones are supported".into()),
                "DOMAIN_MIN" => lo = three(&rest).ok_or_else(bad)?,
                "DOMAIN_MAX" => hi = three(&rest).ok_or_else(bad)?,
                w if w.starts_with(|c: char| c.is_ascii_alphabetic()) => {} // TITLE and other keywords
                _ => table.push(three(&line.split_whitespace().collect::<Vec<_>>()).ok_or_else(bad)?),
            }
        }
        if n == 0 || table.len() != n * n * n {
            return Err(format!("it has {} colours, a 3D LUT of size {n} needs {}", table.len(), n * n * n));
        }
        if (0..3).any(|c| hi[c] <= lo[c]) {
            return Err("its domain is empty".into());
        }
        Ok(Self { n, lo, hi, table })
    }

    /// The colour for `rgb`, blended from the eight table entries around it.
    pub fn apply(&self, rgb: [f32; 3]) -> [f32; 3] {
        let top = (self.n - 1) as f32;
        let p: [f32; 3] = std::array::from_fn(|c| ((rgb[c] - self.lo[c]) / (self.hi[c] - self.lo[c])).clamp(0.0, 1.0) * top);
        let i = p.map(|v| (v as usize).min(self.n - 2));
        let f: [f32; 3] = std::array::from_fn(|c| p[c] - i[c] as f32);
        let mut out = [0.0; 3];
        for k in 0..8usize {
            let on = [k & 1, k >> 1 & 1, k >> 2];
            let w: f32 = (0..3).map(|c| if on[c] == 1 { f[c] } else { 1.0 - f[c] }).product();
            let e = self.table[(i[0] + on[0]) + self.n * ((i[1] + on[1]) + self.n * (i[2] + on[2]))];
            (0..3).for_each(|c| out[c] += w * e[c]);
        }
        out
    }
}

pub fn dir() -> PathBuf {
    crate::project::Library::default_root().join("LUTs")
}

/// The imported LUTs' names.
pub fn list() -> Vec<String> {
    let files = std::fs::read_dir(dir()).into_iter().flatten().flatten();
    let mut names: Vec<String> = files.filter(|e| e.path().extension().is_some_and(|x| x.eq_ignore_ascii_case("cube"))).map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    names.sort_by_key(|n| n.to_lowercase());
    names
}

/// An imported LUT by name, read once. None if it's missing or damaged.
pub fn get(name: &str) -> Option<Arc<Lut>> {
    static LOADED: LazyLock<Mutex<HashMap<String, Arc<Lut>>>> = LazyLock::new(Default::default);
    // A project file could name any path: only plain file names in our folder are read.
    if Path::new(name).file_name().is_none_or(|f| f != name) {
        return None;
    }
    let mut loaded = LOADED.lock().unwrap();
    if let Some(l) = loaded.get(name) {
        return Some(l.clone());
    }
    let l = Arc::new(Lut::parse(&std::fs::read_to_string(dir().join(name)).ok()?).ok()?);
    loaded.insert(name.into(), l.clone());
    Some(l)
}

/// Check a `.cube` file and copy it into `dir`. Returns its name there.
pub fn import(src: &Path, dir: &Path) -> io::Result<String> {
    // Titles and comments come in any encoding; the numbers are plain.
    let text = String::from_utf8_lossy(&std::fs::read(src)?).into_owned();
    Lut::parse(&text).map_err(io::Error::other)?;
    std::fs::create_dir_all(dir)?;
    let stem = src.file_stem().unwrap_or_default().to_string_lossy();
    for n in 1.. {
        let name = if n == 1 { format!("{stem}.cube") } else { format!("{stem} {n}.cube") };
        match std::fs::read_to_string(dir.join(&name)) {
            Ok(t) if t == text => return Ok(name),
            Ok(_) => {} // another LUT has this name
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                std::fs::write(dir.join(&name), &text)?;
                return Ok(name);
            }
            Err(e) => return Err(e),
        }
    }
    unreachable!()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A LUT that swaps red and blue, as a file.
    fn swap(n: usize) -> String {
        let v = |i: usize| i as f32 / (n - 1) as f32;
        let mut s = format!("# test\nTITLE \"Swap\"\nLUT_3D_SIZE {n}\nDOMAIN_MIN 0 0 0\nDOMAIN_MAX 1 1 1\n\n");
        for b in 0..n {
            for g in 0..n {
                for r in 0..n {
                    s += &format!("{} {} {}\n", v(b), v(g), v(r));
                }
            }
        }
        s
    }

    #[test]
    fn cube_files_parse_and_interpolate() {
        let l = Lut::parse(&swap(5)).unwrap();
        for c in [[0.0, 0.0, 0.0], [1.0, 1.0, 1.0], [0.1, 0.33, 0.87]] {
            let o = l.apply(c);
            assert!((0..3).all(|i| (o[i] - c[2 - i]).abs() < 1e-5), "{c:?} -> {o:?}");
        }
        assert_eq!(l.apply([2.0, -1.0, 0.0]), [0.0, 0.0, 1.0], "clamped to the table");
        for bad in ["", "LUT_3D_SIZE 2\n0 0 0\n", "LUT_1D_SIZE 2\n0 0 0\n1 1 1\n", "LUT_3D_SIZE 99999\n", "LUT_3D_SIZE 2\n0 0 x\n"] {
            assert!(Lut::parse(bad).is_err(), "{bad:?}");
        }
        assert!(get("..\\settings.json").is_none() && get("C:\\x.cube").is_none());
    }

    #[test]
    fn importing_never_replaces_another_lut() {
        let root = std::env::temp_dir().join("rustcut-test").join("luts");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("a")).unwrap();
        let (src, dest) = (root.join("a").join("look.cube"), root.join("lib"));
        std::fs::write(&src, swap(2)).unwrap();
        assert_eq!(import(&src, &dest).unwrap(), "look.cube");
        assert_eq!(import(&src, &dest).unwrap(), "look.cube", "the same file again");
        std::fs::write(&src, swap(3)).unwrap();
        assert_eq!(import(&src, &dest).unwrap(), "look 2.cube");
    }

    /// Titles come in any encoding.
    #[test]
    fn a_title_in_another_encoding_is_fine() {
        let dir = std::env::temp_dir().join("rustcut-test").join("lut-latin");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("caf.cube");
        std::fs::write(&file, [b"TITLE \"Caf\xE9\"\n", swap(2).as_bytes()].concat()).unwrap();
        for _ in 0..2 {
            assert_eq!(import(&file, &dir.join("in")).unwrap(), "caf.cube");
        }
    }
}
