//! FFmpeg as a helper process: the decoder for everything Media Foundation can't read (ProRes, DNxHR,
//! Ogg/Opus, AIFF, GIF, EXR, DPX, PSD ...). Frames and PCM come back as raw bytes over a pipe.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

use crate::mf::{Info, RATE};
use crate::timeline::SEC;

/// Keeps a console window from flashing up for each helper process.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// `ffmpeg.exe` or `ffprobe.exe`: DANVINCI_FFMPEG (a folder), next to the app, the app's data folder,
/// PATH, then winget's links folder (PATH may predate the install).
pub fn tool(name: &str) -> Option<PathBuf> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    let dir = DIR.get_or_init(|| {
        let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
        let path = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect::<Vec<_>>()).unwrap_or_default();
        std::env::var_os("DANVINCI_FFMPEG")
            .map(PathBuf::from)
            .into_iter()
            .chain(std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf)))
            .chain(local.as_ref().map(|l| l.join("Danvinci Dissolve").join("ffmpeg").join("bin")))
            .chain(path)
            .chain(local.map(|l| l.join("Microsoft").join("WinGet").join("Links")))
            .find(|d| d.join("ffmpeg.exe").exists() && d.join("ffprobe.exe").exists())
    });
    dir.as_ref().map(|d| d.join(format!("{name}.exe")))
}

fn missing() -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, "this format needs FFmpeg: put ffmpeg.exe and ffprobe.exe next to the app or install it (winget install Gyan.FFmpeg)")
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
        .args(["-v", "error", "-show_entries", "format=duration,format_name:stream=codec_type,codec_name,width,height,color_space,avg_frame_rate,r_frame_rate,nb_frames:stream_disposition=attached_pic", "-of", "json"])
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
    let still = video.is_some() && (image_format || duration.is_none_or(|d| d <= 0) || frames == Some(1) && !has_audio);
    let fps = video
        .and_then(|v| ratio(v["avg_frame_rate"].as_str()).or_else(|| ratio(v["r_frame_rate"].as_str())))
        .filter(|f| f.0 as f64 / f.1 as f64 <= 240.0)
        .unwrap_or((30, 1));
    let info = Info {
        width: video.and_then(|v| v["width"].as_u64()).unwrap_or(0) as u32,
        height: video.and_then(|v| v["height"].as_u64()).unwrap_or(0) as u32,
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
        _ if info.height >= 720 => "bt709",
        _ => "bt601",
    };
    Ok(Probe { info, still, codec, matrix })
}

/// The colour matrix of a file, asked once (files are opened over and over). None without FFmpeg.
pub fn matrix(path: &Path) -> Option<&'static str> {
    type Known = HashMap<(PathBuf, Option<SystemTime>), Option<&'static str>>;
    static KNOWN: Mutex<Option<Known>> = Mutex::new(None);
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
            Kind::Audio => c.args(["-map", "0:a:0", "-vn", "-sn", "-dn", "-ac", "2", "-ar", &RATE.to_string(), "-f", "s16le", "-"]),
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
        let dir = std::env::temp_dir().join("danvinci-test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        let ok = command("ffmpeg").unwrap().args(["-v", "error", "-y"]).args(args).arg(&path).status().unwrap().success();
        assert!(ok, "ffmpeg failed to make {name}");
        Some(path)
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
