//! New versions: asking GitHub whether there is one, fetching its installer and handing over to it when the app closes.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

/// `/latest` leaves out betas, so the list it is.
const RELEASES: &str = "https://api.github.com/repos/Varmite/RustCut/releases?per_page=20";
/// Installers come from here and nowhere else.
const FROM: &str = "https://github.com/Varmite/RustCut/releases/download/";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone, PartialEq, Debug)]
pub struct Release {
    pub version: String,
    pub notes: String,
    pub size: u64,
    url: String,
    hash: String,
}

#[derive(Clone, PartialEq, Debug)]
pub enum Step {
    Idle,
    Checking,
    /// The newest version is the one running.
    Newest,
    Found(Release),
    Loading(Release, f32),
    /// The installer is here and whole.
    Ready(Release, PathBuf),
    /// Asking failed (no internet, say).
    NoAnswer,
    Failed(Release, String),
}

pub static STEP: Mutex<Step> = Mutex::new(Step::Idle);
pub static CANCEL: AtomicBool = AtomicBool::new(false);
/// The installer `main` starts once the window is closed.
pub static INSTALL: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Something that puts versions in order: 0.1.0-beta.9 < 0.1.0-beta.10 < 0.1.0 < 0.1.1.
fn order(version: &str) -> Option<([u64; 3], bool, Vec<(bool, u64, String)>)> {
    let (core, pre) = version.split_once('-').map_or((version, None), |(c, p)| (c, Some(p)));
    let core: Vec<u64> = core.split('.').map(|n| n.parse().ok()).collect::<Option<_>>()?;
    let part = |p: &str| p.parse().map_or_else(|_| (true, 0, p.to_string()), |n| (false, n, String::new()));
    Some((core.try_into().ok()?, pre.is_none(), pre.map_or_else(Vec::new, |p| p.split('.').map(part).collect())))
}

/// The newest release in GitHub's list that's newer than `now` and has an installer. Betas only for those who run one.
fn newer(list: &str, now: &str) -> Option<Release> {
    let list: serde_json::Value = serde_json::from_str(list).ok()?;
    let mine = order(now)?;
    let read = |r: &serde_json::Value| {
        let version = r["tag_name"].as_str()?.strip_prefix('v')?.to_string();
        let o = order(&version)?;
        if r["draft"] == true || o <= mine || !o.1 && mine.1 {
            return None;
        }
        let name = format!("RustCut-{version}-setup.exe");
        let file = r["assets"].as_array()?.iter().find(|a| a["name"] == name.as_str())?;
        let url = file["browser_download_url"].as_str().filter(|u| u.starts_with(FROM))?.to_string();
        let hash = file["digest"].as_str()?.strip_prefix("sha256:")?.to_string();
        Some((o, Release { version, notes: r["body"].as_str().unwrap_or("").trim().to_string(), size: file["size"].as_u64()?, url, hash }))
    };
    list.as_array()?.iter().filter_map(read).max_by(|a, b| a.0.cmp(&b.0)).map(|r| r.1)
}

/// Ask GitHub, on a thread. Nothing about the user or the PC is sent along.
pub fn check(ctx: &eframe::egui::Context) {
    use std::os::windows::process::CommandExt;
    let mut step = STEP.lock().unwrap();
    if matches!(*step, Step::Checking | Step::Loading(..) | Step::Ready(..)) {
        return;
    }
    *step = Step::Checking;
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        // An installer from last time (it may still be finishing; then it goes at the next start).
        let _ = std::fs::remove_dir_all(folder());
        let out = std::process::Command::new("curl.exe").args(["-sfL", "--max-time", "20", "-H", "Accept: application/vnd.github+json", RELEASES]).creation_flags(0x0800_0000).output();
        *STEP.lock().unwrap() = match out {
            Ok(o) if o.status.success() => newer(&String::from_utf8_lossy(&o.stdout), VERSION).map_or(Step::Newest, Step::Found),
            _ => Step::NoAnswer,
        };
        ctx.request_repaint();
    });
}

fn folder() -> PathBuf {
    crate::project::app_dir("LOCALAPPDATA").join("update")
}

/// Fetch the installer of `r`, on a thread.
pub fn get(r: Release, ctx: &eframe::egui::Context) {
    CANCEL.store(false, Ordering::Relaxed);
    *STEP.lock().unwrap() = Step::Loading(r.clone(), 0.0);
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        let set = |s| *STEP.lock().unwrap() = s;
        let got = download(&r, &folder(), |p| set(Step::Loading(r.clone(), p)));
        set(match got {
            Ok(file) => Step::Ready(r.clone(), file),
            Err(_) if CANCEL.load(Ordering::Relaxed) => Step::Found(r.clone()),
            Err(e) => Step::Failed(r.clone(), e.to_string()),
        });
        ctx.request_repaint();
    });
}

fn download(r: &Release, dir: &Path, report: impl Fn(f32)) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let (part, file) = (dir.join("setup.part"), dir.join(format!("RustCut-{}-setup.exe", r.version)));
    let _ = std::fs::remove_file(&part);
    let ok = crate::smart::fetch(&r.url, &part, &CANCEL, |here| report((here as f32 / r.size.max(1) as f32).min(1.0)))?;
    if !ok {
        return Err(std::io::Error::other("the download stopped; check the internet connection"));
    }
    if crate::smart::sha256(&std::fs::read(&part)?) != r.hash {
        let _ = std::fs::remove_file(&part);
        return Err(std::io::Error::other("the file arrived damaged, try again"));
    }
    std::fs::rename(&part, &file)?;
    Ok(file)
}

/// Start the installer that was fetched, if the user asked for it. The last thing the program does: it can't be replaced
/// while it runs. Setup shows only its progress and opens the new version when it's done.
pub fn hand_over() {
    if let Some(file) = INSTALL.lock().unwrap().take() {
        let _ = std::process::Command::new(file).args(["/SILENT", "/SP-", "/NORESTART", "/RELAUNCH=1"]).spawn();
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn offer() -> Release {
        Release { version: "9.9.9".into(), notes: "## New\n- **Faster**".into(), size: 5, url: String::new(), hash: String::new() }
    }

    #[test]
    fn versions_are_in_order() {
        let all = ["0.1.0-alpha", "0.1.0-beta.2", "0.1.0-beta.9", "0.1.0-beta.10", "0.1.0", "0.1.1-beta.1", "0.1.1", "0.2.0", "0.10.0", "1.0.0"];
        assert!(all.windows(2).all(|w| order(w[0]).unwrap() < order(w[1]).unwrap()));
        assert!(order(VERSION).is_some());
        assert!(["", "x", "1.2", "1.2.3.4", "1.x.3"].iter().all(|v| order(v).is_none()));
    }

    fn release(version: &str, more: &str) -> String {
        format!(r#"{{"tag_name":"v{version}","draft":false,"body":" New things \n","assets":[{{"name":"other.zip"}},{{"name":"RustCut-{version}-setup.exe","size":5,"digest":"sha256:ab","browser_download_url":"{FROM}v{version}/RustCut-{version}-setup.exe"}}]{more}}}"#)
    }

    #[test]
    fn only_newer_versions_with_an_installer_are_offered() {
        let found = |list: &[String], now: &str| newer(&format!("[{}]", list.join(",")), now).map(|r| r.version);
        let list = ["0.1.0-beta.9", "0.1.0-beta.10", "0.1.0-beta.2"].map(|v| release(v, ""));
        assert_eq!(found(&list, "0.1.0-beta.4").as_deref(), Some("0.1.0-beta.10"));
        assert_eq!((found(&list, "0.1.0-beta.10"), found(&list, "0.1.0")), (None, None));
        assert_eq!(found(&[release("0.2.0-beta.1", "")], "0.1.0"), None, "no betas for those who don't run one");
        assert_eq!(found(&[release("0.2.0", ""), release("0.3.0-beta.1", "")], "0.1.0").as_deref(), Some("0.2.0"));
        assert_eq!(found(&[release("0.2.0", r#","draft":true"#)], "0.1.0"), None);
        for (a, b) in [(FROM, "https://example.com/"), ("sha256:ab", "md5:ab"), ("-setup.exe\",\"size", ".zip\",\"size")] {
            assert_eq!(found(&[release("0.2.0", "").replace(a, b)], "0.1.0"), None, "{b}");
        }
        assert_eq!((newer("not a list", "0.1.0"), newer(r#"{"message":"rate limit"}"#, "0.1.0")), (None, None));
        assert_eq!(newer(&format!("[{}]", release("0.2.0", "")), "0.1.0").unwrap().notes, "New things");
    }

    #[test]
    fn a_damaged_installer_is_thrown_away() {
        let dir = std::env::temp_dir().join("rustcut-test").join("update");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("new.exe"), "hello").unwrap();
        let url = format!("file:///{}", dir.join("new.exe").display().to_string().replace('\\', "/"));
        let mut r = Release { version: "9.9.9".into(), notes: String::new(), size: 5, url, hash: "0".repeat(64) };
        assert!(download(&r, &dir, |_| ()).unwrap_err().to_string().contains("damaged"));
        assert!(!dir.join("setup.part").exists() && !dir.join("RustCut-9.9.9-setup.exe").exists());
        r.hash = crate::smart::sha256(b"hello");
        assert_eq!(std::fs::read(download(&r, &dir, |_| ()).unwrap()).unwrap(), b"hello");
    }

    /// What GitHub really answers (run with --ignored).
    #[test]
    #[ignore]
    fn github_offers_the_newest_version() {
        *STEP.lock().unwrap() = Step::Idle;
        let list = std::process::Command::new("curl.exe").args(["-sfL", RELEASES]).output().unwrap().stdout;
        let r = newer(&String::from_utf8_lossy(&list), "0.0.1-beta.1").expect("a release");
        eprintln!("{} {} bytes, {}", r.version, r.size, r.url);
        let dir = std::env::temp_dir().join("rustcut-test").join("update-real");
        let file = download(&r, &dir, |_| ()).unwrap();
        assert_eq!(std::fs::metadata(&file).unwrap().len(), r.size);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
