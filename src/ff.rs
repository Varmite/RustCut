//! FFmpeg as a helper process: the decoder for everything Media Foundation can't read (ProRes, DNxHR,
//! Ogg/Opus, AIFF, GIF, EXR, DPX, PSD ...). Frames and PCM come back as raw bytes over a pipe.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

use crate::mf::{Info, RATE};
use crate::timeline::SEC;

/// Keeps a console window from flashing up for each helper process.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Where the app's own copy goes. `RUSTCUT_FFMPEG`: another folder, and the only one looked in.
fn own() -> PathBuf {
    std::env::var_os("RUSTCUT_FFMPEG").map_or_else(|| crate::project::app_dir("LOCALAPPDATA").join("ffmpeg").join("bin"), PathBuf::from)
}

fn complete(dir: &Path) -> bool {
    dir.join("ffmpeg.exe").is_file() && dir.join("ffprobe.exe").is_file()
}

/// `ffmpeg.exe` or `ffprobe.exe`: next to the app, the app's own copy, PATH, then winget's links folder (PATH may
/// predate the install). None until it's there: it may be downloaded while the app runs.
pub fn tool(name: &str) -> Option<PathBuf> {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    // Asked every frame while it's missing: look again once a second.
    static LOOKED: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    if DIR.get().is_none() {
        let mut looked = LOOKED.lock().unwrap();
        if looked.is_some_and(|t| t.elapsed().as_secs() < 1) {
            return None;
        }
        let elsewhere = || {
            let path = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect::<Vec<_>>()).unwrap_or_default();
            let links = std::env::var_os("LOCALAPPDATA").map(|l| PathBuf::from(l).join("Microsoft").join("WinGet").join("Links"));
            std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf)).into_iter().chain([own()]).chain(path).chain(links).find(|d| complete(d))
        };
        let found = if std::env::var_os("RUSTCUT_FFMPEG").is_some() { Some(own()).filter(|d| complete(d)) } else { elsewhere() };
        match found {
            Some(d) => {
                let _ = DIR.set(d);
            }
            None => {
                *looked = Some(std::time::Instant::now());
                return None;
            }
        }
    }
    DIR.get().map(|d| d.join(format!("{name}.exe")))
}

pub fn installed() -> bool {
    tool("ffmpeg").is_some()
}

// ---- getting it --------------------------------------------------------------------------------

/// One version, so what arrives is what was tested. The builds are the ones ffmpeg.org points to for Windows; this kind
/// shares its libraries between the programs, which makes it the smallest one with every encoder.
const SOURCE: &str = "https://github.com/GyanD/codexffmpeg/releases/download/9.1/ffmpeg-9.1-full_build-shared.zip";
pub const SIZE: u64 = 104_990_867;
const HASH: &str = "d010a19b78d5eae62dca8d4c7f195acd56dae8ed6fb85f72821edd9437da2898";

#[derive(Clone, PartialEq, Debug)]
pub enum Step {
    Idle,
    Loading(f32),
    Unpacking,
    Failed(String),
}

pub static STEP: Mutex<Step> = Mutex::new(Step::Idle);
/// Stops a download; what's here is kept for the next try.
pub static CANCEL: AtomicBool = AtomicBool::new(false);

/// Download FFmpeg in the background, unless that's going on already.
pub fn get(ctx: &eframe::egui::Context) {
    let mut step = STEP.lock().unwrap();
    if matches!(*step, Step::Loading(_) | Step::Unpacking) {
        return;
    }
    *step = Step::Loading(0.0);
    CANCEL.store(false, Ordering::Relaxed);
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        let set = |s| *STEP.lock().unwrap() = s;
        let r = download(SOURCE, HASH, &own(), &set);
        set(match r {
            Ok(()) => {
                KNOWN.lock().unwrap().take(); // files nobody could look into before
                Step::Idle
            }
            Err(_) if CANCEL.load(Ordering::Relaxed) => Step::Idle,
            Err(e) => Step::Failed(e.to_string()),
        });
        ctx.request_repaint();
    });
}

/// Fetch the archive at `url`, check it, and put the programs in it at `bin`.
fn download(url: &str, hash: &str, bin: &Path, set: &impl Fn(Step)) -> io::Result<()> {
    let home = bin.parent().ok_or_else(|| io::Error::other("no folder to put it in"))?;
    // The version is in the name, so half of an older one is never carried on with.
    let (part, new) = (home.join(format!("{}.part", &hash[..12])), home.join("new"));
    std::fs::create_dir_all(home)?;
    let good = |p: &Path| std::fs::read(p).is_ok_and(|d| crate::smart::sha256(&d) == hash);
    if !good(&part) {
        let ok = crate::smart::fetch(url, &part, &CANCEL, |here| set(Step::Loading((here as f32 / SIZE as f32).min(1.0))))?;
        if !ok {
            return Err(io::Error::other("the download stopped; check the internet connection. Trying again carries on where it was"));
        }
        set(Step::Unpacking);
        if !good(&part) {
            let _ = std::fs::remove_file(&part);
            return Err(io::Error::other("the file arrived damaged, try again"));
        }
    }
    set(Step::Unpacking);
    let _ = std::fs::remove_dir_all(&new);
    std::fs::create_dir_all(&new)?;
    // tar comes with Windows and reads zips. By its full name: another tar on the PATH may not.
    let tar = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_default().join("System32").join("tar.exe");
    let done = Command::new(tar).arg("-xf").arg(&part).arg("-C").arg(&new).creation_flags(CREATE_NO_WINDOW).stdin(Stdio::null()).output()?;
    if !done.status.success() {
        return Err(io::Error::other(format!("unpacking failed: {}", String::from_utf8_lossy(&done.stderr).lines().next().unwrap_or("no reason given"))));
    }
    // Everything is in one folder named after the version: its licence, and `bin`.
    let inside = std::fs::read_dir(&new)?.flatten().map(|e| e.path()).find(|d| complete(&d.join("bin"))).ok_or_else(|| io::Error::other("the archive doesn't hold what it should"))?;
    // The programs last: with both there it counts as installed.
    let mut files: Vec<PathBuf> = std::fs::read_dir(inside.join("bin"))?.flatten().map(|e| e.path()).collect();
    files.sort_by_key(|f| f.extension().is_some_and(|e| e == "exe"));
    std::fs::create_dir_all(bin)?;
    for f in files {
        std::fs::rename(&f, bin.join(f.file_name().unwrap_or_default()))?;
    }
    let _ = std::fs::copy(inside.join("LICENSE"), home.join("LICENSE.txt"));
    let _ = std::fs::remove_dir_all(&new);
    let _ = std::fs::remove_file(&part);
    Ok(())
}

fn missing() -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, "this format needs FFmpeg: get it in Settings ▸ Downloads")
}

pub(crate) fn command(name: &str) -> io::Result<Command> {
    let mut c = Command::new(tool(name).ok_or_else(missing)?);
    c.creation_flags(CREATE_NO_WINDOW).stdin(Stdio::null());
    Ok(c)
}

/// What ffprobe found.
#[derive(Debug, Clone)]
pub struct Probe {
    pub info: Info,
    /// A single picture (photo, one-frame GIF) rather than a moving one.
    pub still: bool,
    pub codec: String,
    /// The YUV matrix to decode with (FFmpeg's name for it).
    pub matrix: &'static str,
}

fn ratio(s: Option<&str>) -> Option<(u32, u32)> {
    let (n, d) = s?.split_once('/')?;
    let (n, d) = (n.parse::<u32>().ok()?, d.parse::<u32>().ok()?);
    (n > 0 && d > 0).then_some((n, d))
}

pub fn probe(path: &Path) -> io::Result<Probe> {
    let out = command("ffprobe")?
        .args(["-v", "error", "-show_entries", "format=duration,format_name:stream=codec_type,codec_name,width,height,sample_aspect_ratio,color_space,avg_frame_rate,r_frame_rate,nb_frames:stream_disposition=attached_pic:stream_tags=rotate:stream_side_data=rotation", "-of", "json"])
        .arg(path)
        .output()?;
    if !out.status.success() {
        let msg = String::from_utf8_lossy(&out.stderr);
        return Err(io::Error::other(format!("FFmpeg can't read it: {}", msg.lines().last().unwrap_or("unknown format"))));
    }
    let j: serde_json::Value = serde_json::from_slice(&out.stdout).map_err(io::Error::other)?;
    let streams = j["streams"].as_array().cloned().unwrap_or_default();
    // Cover art in music files is a "video" stream too; it isn't a picture track.
    let video = streams.iter().find(|s| s["codec_type"] == "video" && s["disposition"]["attached_pic"] != 1);
    let has_audio = streams.iter().any(|s| s["codec_type"] == "audio");
    if video.is_none() && !has_audio {
        return Err(io::Error::other("no picture or sound in this file"));
    }
    let format = j["format"]["format_name"].as_str().unwrap_or("");
    let duration = j["format"]["duration"].as_str().and_then(|d| d.parse::<f64>().ok()).map(|d| (d * SEC as f64) as i64);
    let frames = video.and_then(|v| v["nb_frames"].as_str()).and_then(|n| n.parse::<u64>().ok());
    let image_format = format.ends_with("_pipe") || format.contains("image2") || format == "gif" && frames == Some(1);
    // Without a length it's a picture, unless it's named like a video (an unfinished recording, raw H.264): then that's 0.
    let endless = duration.is_none_or(|d| d <= 0) && !crate::decode::is_video(path);
    let still = video.is_some() && (image_format || endless || frames == Some(1) && !has_audio);
    let fps = video
        .and_then(|v| ratio(v["avg_frame_rate"].as_str()).or_else(|| ratio(v["r_frame_rate"].as_str())))
        .filter(|f| f.0 as f64 / f.1 as f64 <= 240.0)
        .unwrap_or((30, 1));
    let side = |k: &str| video.and_then(|v| v[k].as_u64()).unwrap_or(0) as u32;
    let stored = side("height");
    // As it's meant to be seen: pixels needn't be square, and phones store a picture on its side.
    let shape = video.and_then(|v| ratio(Some(&v["sample_aspect_ratio"].as_str()?.replace(':', "/")))).unwrap_or((1, 1));
    let (width, height) = (crate::mf::widened(side("width"), shape), stored);
    let turned = video.is_some_and(|v| {
        let of = |t: &serde_json::Value| t.as_f64().or_else(|| t.as_str()?.parse().ok());
        let data = v["side_data_list"].as_array().and_then(|l| l.iter().find_map(|d| of(&d["rotation"])));
        data.or_else(|| of(&v["tags"]["rotate"])).is_some_and(|r| (r / 90.0).round() as i64 % 2 != 0)
    });
    let (width, height) = if turned { (height, width) } else { (width, height) };
    let info = Info {
        width,
        height,
        fps: if still { (30, 1) } else { fps },
        duration: if still { STILL_LEN } else { duration.unwrap_or(0) },
        has_audio,
        still,
    };
    let codec = video.or(streams.first()).and_then(|s| s["codec_name"].as_str()).unwrap_or("?").to_string();
    // Untagged video follows the usual convention: BT.709 for HD and up, BT.601 for SD.
    let matrix = match video.and_then(|v| v["color_space"].as_str()).unwrap_or("") {
        "bt2020nc" | "bt2020c" => "bt2020",
        "bt709" => "bt709",
        "smpte170m" | "bt470bg" => "bt601",
        "smpte240m" => "smpte240m",
        "fcc" => "fcc",
        _ if stored >= 720 => "bt709",
        _ => "bt601",
    };
    Ok(Probe { info, still, codec, matrix })
}

type Known = HashMap<(PathBuf, Option<SystemTime>), Option<&'static str>>;
static KNOWN: Mutex<Option<Known>> = Mutex::new(None);

/// The colour matrix of a file, asked once (files are opened over and over). None without FFmpeg.
pub fn matrix(path: &Path) -> Option<&'static str> {
    let key = (path.to_path_buf(), std::fs::metadata(path).and_then(|m| m.modified()).ok());
    if let Some(m) = KNOWN.lock().unwrap().get_or_insert_default().get(&key) {
        return *m;
    }
    let m = probe(path).ok().filter(|p| p.info.width > 0).map(|p| p.matrix);
    KNOWN.lock().unwrap().get_or_insert_default().insert(key, m);
    m
}

/// How long a still lasts in the pool: it can be stretched this far on the timeline.
pub const STILL_LEN: i64 = 3600 * SEC;

/// Output pixel layout for video.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Pixels {
    Rgba,
    Nv12,
}

impl Pixels {
    pub fn bytes(self, w: u32, h: u32) -> usize {
        match self {
            Pixels::Rgba => (w * h * 4) as usize,
            Pixels::Nv12 => (w * h * 3 / 2) as usize,
        }
    }
    fn name(self) -> &'static str {
        match self {
            Pixels::Rgba => "rgba",
            Pixels::Nv12 => "nv12",
        }
    }
}

/// Decode the first picture of a file at `w`×`h`.
/// Scale to `w`×`h` and convert YUV with the file's own matrix, accurately (swscale's fast default is
/// several levels off). NV12 out is BT.709 limited range, what the encoder writes.
fn scale(w: u32, h: u32, px: Pixels, matrix: &str) -> String {
    let range = if px == Pixels::Nv12 { "tv" } else { "pc" };
    format!("scale={w}:{h}:flags=bicubic+accurate_rnd+full_chroma_int:in_color_matrix={matrix}:out_color_matrix=bt709:out_range={range}")
}

pub fn still(path: &Path, w: u32, h: u32, px: Pixels, matrix: &str) -> io::Result<Vec<u8>> {
    let out = command("ffmpeg")?
        .args(["-v", "error", "-i"])
        .arg(path)
        .args(["-frames:v", "1", "-vf", &scale(w, h, px, matrix), "-pix_fmt", px.name(), "-f", "rawvideo", "-"])
        .output()?;
    if out.stdout.len() < px.bytes(w, h) {
        return Err(io::Error::other(format!("FFmpeg couldn't decode the picture: {}", String::from_utf8_lossy(&out.stderr).trim())));
    }
    Ok(out.stdout[..px.bytes(w, h)].to_vec())
}

enum Kind {
    Video { w: u32, h: u32, px: Pixels, fps: (u32, u32), matrix: &'static str },
    Audio,
}

/// A running decode from some point onwards. Seeking restarts the process at the new point.
pub struct Reader {
    path: PathBuf,
    kind: Kind,
    child: Option<(Child, ChildStdout)>,
    /// Frame index (video) or PCM frame (audio) of the next read.
    next: i64,
}

impl Drop for Reader {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Reader {
    pub fn video(path: &Path, w: u32, h: u32, px: Pixels, fps: (u32, u32), matrix: &'static str) -> Self {
        Self { path: path.into(), kind: Kind::Video { w, h, px, fps, matrix }, child: None, next: 0 }
    }

    pub fn audio(path: &Path) -> Self {
        Self { path: path.into(), kind: Kind::Audio, child: None, next: 0 }
    }

    fn stop(&mut self) {
        if let Some((mut c, _)) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }

    /// Time of frame index `k` / index of the frame showing at `t`.
    fn frame_time(fps: (u32, u32), k: i64) -> i64 {
        k * SEC * fps.1 as i64 / fps.0 as i64
    }

    pub fn seek(&mut self, t: i64) {
        self.stop();
        self.next = match self.kind {
            Kind::Video { fps, .. } => (t.max(0) as i128 * fps.0 as i128 / (SEC as i128 * fps.1 as i128)) as i64,
            Kind::Audio => t.max(0) * RATE / SEC,
        };
    }

    fn start(&mut self) -> io::Result<()> {
        let (secs, mut c) = match self.kind {
            Kind::Video { fps, .. } => (Self::frame_time(fps, self.next), command("ffmpeg")?),
            Kind::Audio => (self.next * SEC / RATE, command("ffmpeg")?),
        };
        c.args(["-v", "error", "-nostdin"]);
        if matches!(self.kind, Kind::Video { .. }) {
            // GPU decode where the codec has it (AV1, HEVC, H.264); ProRes and DNxHR decode on the CPU.
            c.args(["-hwaccel", "auto"]);
        }
        c.args(["-ss", &format!("{:.6}", secs as f64 / SEC as f64), "-i"]).arg(&self.path);
        match self.kind {
            Kind::Video { w, h, px, fps, matrix } => c.args([
                "-map",
                "0:V:0?",
                "-an",
                "-sn",
                "-dn",
                "-vf",
                &format!("fps={}/{},{}", fps.0, fps.1, scale(w, h, px, matrix)),
                "-pix_fmt",
                px.name(),
                "-f",
                "rawvideo",
                "-",
            ]),
            Kind::Audio => c.args(["-map", "0:a:0", "-vn", "-sn", "-dn", "-af", "aresample=async=1:first_pts=0", "-ac", "2", "-ar", &RATE.to_string(), "-f", "s16le", "-"]),
        };
        let mut child = c.stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
        let out = child.stdout.take().unwrap();
        self.child = Some((child, out));
        Ok(())
    }

    /// The next frame or PCM chunk with its time and duration; None at the end.
    pub fn read(&mut self) -> io::Result<Option<(Vec<u8>, i64, i64)>> {
        if self.child.is_none() {
            self.start()?;
        }
        let out = &mut self.child.as_mut().unwrap().1;
        match self.kind {
            Kind::Video { w, h, px, fps, .. } => {
                let mut buf = vec![0u8; px.bytes(w, h)];
                match out.read_exact(&mut buf) {
                    Ok(()) => {}
                    Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
                    Err(e) => return Err(e),
                }
                let k = self.next;
                self.next += 1;
                let t = Self::frame_time(fps, k);
                Ok(Some((buf, t, Self::frame_time(fps, k + 1) - t)))
            }
            Kind::Audio => {
                // 100 ms chunks; the last one may be short.
                let mut buf = vec![0u8; RATE as usize / 10 * 4];
                let mut n = 0;
                while n < buf.len() {
                    match out.read(&mut buf[n..])? {
                        0 => break,
                        k => n += k,
                    }
                }
                buf.truncate(n - n % 4);
                if buf.is_empty() {
                    return Ok(None);
                }
                let at = self.next;
                self.next += (buf.len() / 4) as i64;
                Ok(Some((buf, at * SEC / RATE, (self.next - at) * SEC / RATE)))
            }
        }
    }
}

/// A running encode: raw frames go in through a pipe.
pub struct Writer {
    child: Child,
    input: Option<std::process::ChildStdin>,
    /// What FFmpeg complains about, read as it comes so its pipe never fills up.
    said: Option<std::thread::JoinHandle<String>>,
}

impl Writer {
    pub fn start(args: &[std::ffi::OsString]) -> io::Result<Self> {
        let mut child = command("ffmpeg")?.args(["-y", "-v", "error"]).args(args).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn()?;
        let (input, mut err) = (child.stdin.take(), child.stderr.take().unwrap());
        let said = std::thread::spawn(move || {
            let mut b = Vec::new();
            let _ = err.read_to_end(&mut b);
            String::from_utf8_lossy(&b).trim().to_string()
        });
        Ok(Self { child, input, said: Some(said) })
    }

    pub fn write(&mut self, data: &[u8]) -> io::Result<()> {
        // A broken pipe means it gave up: say why instead.
        match self.input.as_mut().unwrap().write_all(data) {
            Err(e) if e.kind() == io::ErrorKind::BrokenPipe => self.end().and(Err(e)),
            r => r,
        }
    }

    fn end(&mut self) -> io::Result<()> {
        self.input = None;
        let ok = self.child.wait()?.success();
        let said = self.said.take().and_then(|s| s.join().ok()).unwrap_or_default();
        if ok { Ok(()) } else { Err(io::Error::other(format!("FFmpeg: {}", said.lines().next().unwrap_or("it stopped without saying why")))) }
    }

    /// Close the pipe and wait for the file to be finished.
    pub fn finish(mut self) -> io::Result<()> {
        self.end()
    }

    /// FFmpeg is still at work (when nothing is piped in).
    pub fn running(&mut self) -> bool {
        self.input = None;
        matches!(self.child.try_wait(), Ok(None))
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Make a test file with ffmpeg's own generators. None when FFmpeg isn't installed.
    pub(crate) fn make(name: &str, args: &[&str]) -> Option<PathBuf> {
        tool("ffmpeg")?;
        let dir = std::env::temp_dir().join("rustcut-test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        let ok = command("ffmpeg").unwrap().args(["-v", "error", "-y"]).args(args).arg(&path).status().unwrap().success();
        assert!(ok, "ffmpeg failed to make {name}");
        Some(path)
    }

    /// From an archive to programs that run: only when it's the right file, and other files in the folder stay.
    #[test]
    fn the_download_is_checked_and_unpacked() {
        let Some(have) = tool("ffmpeg") else { return eprintln!("FFmpeg not installed: skipped") };
        let dir = std::env::temp_dir().join("rustcut-test").join("get ffmpeg");
        let _ = std::fs::remove_dir_all(&dir);
        let (inside, bin) = (dir.join("ffmpeg-1").join("bin"), dir.join("home").join("bin"));
        std::fs::create_dir_all(&inside).unwrap();
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("mine.txt"), "x").unwrap();
        std::fs::write(dir.join("ffmpeg-1").join("LICENSE"), "GPL").unwrap();
        // Small stand-ins: what's in them doesn't matter here.
        for f in ["ffmpeg.exe", "ffprobe.exe", "avcodec-63.dll"] {
            std::fs::write(inside.join(f), f).unwrap();
        }
        let zip = dir.join("ff.zip");
        let tar = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32").join("tar.exe");
        assert!(Command::new(tar).arg("-a").arg("-cf").arg(&zip).arg("-C").arg(&dir).arg("ffmpeg-1").status().unwrap().success());
        let (url, hash) = (format!("file:///{}", zip.display().to_string().replace('\\', "/").replace(' ', "%20")), crate::smart::sha256(&std::fs::read(&zip).unwrap()));

        let e = download(&url, &"0".repeat(64), &bin, &|_| ()).unwrap_err();
        assert!(e.to_string().contains("damaged") && !complete(&bin), "{e}");
        assert!(download(&url.replace("ff.zip", "none.zip"), &hash, &bin, &|_| ()).unwrap_err().to_string().contains("stopped"));

        let steps = Mutex::new(Vec::new());
        download(&url, &hash, &bin, &|s| steps.lock().unwrap().push(s)).unwrap();
        assert!(complete(&bin) && bin.join("avcodec-63.dll").exists() && bin.join("mine.txt").exists());
        assert_eq!(steps.lock().unwrap().last(), Some(&Step::Unpacking));
        let mut left: Vec<_> = std::fs::read_dir(dir.join("home")).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        left.sort();
        assert_eq!(left, ["LICENSE.txt", "bin"], "nothing is left lying around");
        assert_eq!(tool("ffmpeg"), Some(have));
    }

    /// The real download, into the folder RUSTCUT_FFMPEG names (run with --ignored --exact, by itself).
    #[test]
    #[ignore]
    fn ffmpeg_installs_from_the_internet() {
        let bin = std::env::var_os("RUSTCUT_FFMPEG").map(PathBuf::from).expect("set RUSTCUT_FFMPEG to an empty folder");
        assert!(!installed(), "{} already has it", bin.display());
        let start = std::time::Instant::now();
        get(&eframe::egui::Context::default());
        while *STEP.lock().unwrap() != Step::Idle {
            assert!(!matches!(*STEP.lock().unwrap(), Step::Failed(_)) && start.elapsed().as_secs() < 600, "{:?}", STEP.lock().unwrap());
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        std::thread::sleep(std::time::Duration::from_millis(1100)); // it looks again once a second
        assert_eq!(tool("ffmpeg"), Some(bin.join("ffmpeg.exe")));
        let list = String::from_utf8(command("ffmpeg").unwrap().args(["-hide_banner", "-encoders"]).output().unwrap().stdout).unwrap();
        for e in ["libx264", "libx265", "libsvtav1", "prores_ks", "dnxhd", "h264_nvenc", "hevc_qsv", "av1_amf", "libmp3lame", "flac"] {
            assert!(list.contains(&format!(" {e} ")), "{e} is missing");
        }
        eprintln!("installed in {:?}", start.elapsed());
    }

    #[test]
    fn reads_prores_and_ogg_from_any_point() {
        let Some(mov) = make("prores.mov", &["-f", "lavfi", "-i", "testsrc2=size=320x180:rate=25:duration=2", "-c:v", "prores_ks", "-profile:v", "2"]) else {
            return eprintln!("FFmpeg not installed: skipped");
        };
        let p = probe(&mov).unwrap();
        assert_eq!((p.info.width, p.info.height, p.info.fps, p.still, p.codec.as_str()), (320, 180, (25, 1), false, "prores"));
        let mut r = Reader::video(&mov, 160, 90, Pixels::Rgba, p.info.fps, p.matrix);
        r.seek(SEC); // frame 25
        let (px, t, d) = r.read().unwrap().unwrap();
        assert_eq!((px.len(), t, d), (160 * 90 * 4, SEC, SEC / 25));
        let n = std::iter::from_fn(|| r.read().unwrap()).count();
        assert_eq!(n, 24, "the rest of the clip");

        let ogg = make("tone.ogg", &["-f", "lavfi", "-i", "sine=frequency=440:duration=1", "-c:a", "libvorbis"]).unwrap();
        let p = probe(&ogg).unwrap();
        assert!(p.info.has_audio && p.info.width == 0 && !p.still);
        let mut r = Reader::audio(&ogg);
        r.seek(SEC / 2);
        let pcm: usize = std::iter::from_fn(|| r.read().unwrap()).map(|c| c.0.len() / 4).sum();
        assert!((pcm as i64 - RATE / 2).abs() < RATE / 50, "{pcm} PCM frames for the second half");
    }
}
