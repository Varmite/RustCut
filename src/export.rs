//! Render the timeline to a file: decode the picture, make the frames that need work on every core at once
//! (`Feed`), mix the sound, and encode with the hardware encoder (Media Foundation) or FFmpeg.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use windows::Win32::Foundation::{E_ABORT, E_FAIL, E_INVALIDARG};
use windows::core::{Error, Result};

use crate::audio::{self, Source};
use crate::comp::{self, Img};
use crate::decode::{Decoder, Sample, VIDEO, VideoOut, is_generator};
use crate::ff;
use crate::mf::{self, EncodeSettings, Encoder, Gpu, RATE};
use crate::player::{Program, Reels};
use crate::timeline::{Format, SEC};

/// The output size for a first picture of `w`×`h`: same shape, within what encoders take (hardware ones
/// refuse under ~145 px wide; H.264 hardware allows 4096 a side and 36,864 macroblocks, i.e. the area of
/// 4096×2304; H.265 8192 a side and the area of 8192×4352), even sizes. No picture: 1920×1080.
pub fn export_size(w: u32, h: u32, hevc: bool) -> (u32, u32) {
    if w == 0 || h == 0 {
        return (1920, 1080);
    }
    let (wf, hf) = (w as f64, h as f64);
    let (side, blocks) = if hevc { (8192.0, 512 * 272) } else { (4096.0, 36_864) };
    let mut k = (side / wf).min(side / hf).min((blocks as f64 * 256.0 / (wf * hf)).sqrt()).min(1.0);
    if wf * k < 160.0 || hf * k < 64.0 {
        k = (160.0 / wf).max(64.0 / hf);
    }
    let even = |v: f64, lo: f64| ((v.round().clamp(lo, side) as u32) & !1).max(2);
    loop {
        let (ow, oh) = (even(wf * k, 160.0), even(hf * k, 64.0));
        // Encoders count whole 16×16 macroblocks.
        if ow.div_ceil(16) * oh.div_ceil(16) <= blocks || k < 0.01 {
            return (ow, oh);
        }
        k *= 0.995;
    }
}

#[derive(Clone, Copy, PartialEq, Debug, Default, Serialize, Deserialize)]
pub enum Codec {
    #[default]
    H264,
    H265,
    Av1,
    ProRes,
    DnxHr,
    /// Numbered pictures in a folder of their own; `profile` is 0 for PNG, 1 TIFF, 2 JPEG.
    // shortcut: 8 bits and no transparency; add 16 bits and alpha when someone composites elsewhere.
    Images,
    /// No picture.
    SoundOnly,
}

#[derive(Clone, Copy, PartialEq, Debug, Default, Serialize, Deserialize)]
pub enum Container {
    #[default]
    Mp4,
    Mov,
    Mkv,
}

#[derive(Clone, Copy, PartialEq, Debug, Default, Serialize, Deserialize)]
pub enum Rate {
    /// About `bitrate`, more for hard pictures.
    #[default]
    Variable,
    Constant,
    /// The same quality throughout, whatever it takes.
    Quality,
}

#[derive(Clone, Copy, PartialEq, Debug, Default, Serialize, Deserialize)]
pub enum Effort {
    Fast,
    #[default]
    Balanced,
    Best,
}

#[derive(Clone, Copy, PartialEq, Debug, Default, Serialize, Deserialize)]
pub enum Sound {
    None,
    #[default]
    Aac,
    Mp3,
    Flac,
    Pcm,
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub codec: Codec,
    pub container: Container,
    /// Encode on the processor (FFmpeg): slower, smaller files for the same quality.
    pub software: bool,
    pub rate: Rate,
    /// Bits a second.
    pub bitrate: u32,
    /// 1..100, for `Rate::Quality`.
    pub quality: u32,
    pub effort: Effort,
    /// Seconds between key frames; 0 leaves it to the encoder.
    pub key_secs: f32,
    /// H.264: 66, 77 or 100, 0 for the encoder's choice. ProRes and DNxHR: 0.. from the smallest files up.
    pub profile: u32,
    pub sound: Sound,
    /// AAC and MP3.
    pub sound_kbps: u32,
    /// Use half the processor, so other programs stay quick.
    pub gentle: bool,
    /// The size and rate to write (see `write`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<Format>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            codec: Codec::H264,
            container: Container::Mp4,
            software: false,
            rate: Rate::Variable,
            bitrate: 20_000_000,
            quality: 75,
            effort: Effort::Balanced,
            key_secs: 0.0,
            profile: 0,
            sound: Sound::Aac,
            sound_kbps: 192,
            gentle: false,
            format: None,
        }
    }
}

impl Settings {
    /// ProRes, DNxHR or pictures: big files with no bitrate to choose.
    pub fn master(&self) -> bool {
        matches!(self.codec, Codec::ProRes | Codec::DnxHr | Codec::Images)
    }

    pub fn images(&self) -> bool {
        self.codec == Codec::Images
    }

    /// FFmpeg makes the picture, rather than Windows (which uses the graphics card).
    fn picture_by_ffmpeg(&self) -> bool {
        self.master() || self.software
    }

    /// AMD's encoder through FFmpeg instead of Windows: only there it takes B-frames (AV1 has them from the RX 9000 on) and looks
    /// ahead. The fastest setting stays with Windows, where frames needn't leave the card.
    fn by_amf(&self) -> bool {
        matches!(self.codec, Codec::H264 | Codec::H265 | Codec::Av1) && !self.software && self.effort != Effort::Fast && mf::on_amd() && ff::installed()
    }

    /// Windows can write the whole file by itself.
    fn direct(&self) -> bool {
        !self.picture_by_ffmpeg() && self.container == Container::Mp4 && (self.sound == Sound::None || self.sound == Sound::Aac && self.sound_kbps <= 192)
    }

    pub fn needs_ffmpeg(&self) -> bool {
        if self.codec == Codec::SoundOnly { self.sound != Sound::Pcm } else { !self.direct() }
    }

    /// Up to 8192 a side; H.264 on graphics cards stops at 4096.
    pub fn big(&self) -> bool {
        self.codec != Codec::H264 || self.software
    }

    /// FFmpeg's AV1 encoder runs far over a constant bitrate.
    pub fn can_hold_rate(&self) -> bool {
        !(self.software && self.codec == Codec::Av1)
    }

    /// Put right what doesn't go together.
    pub fn fix(&mut self) {
        if self.master() && !self.images() && self.container == Container::Mp4 {
            self.container = Container::Mov;
        }
        let fits = match (self.codec, self.container) {
            (Codec::SoundOnly, _) => self.sound != Sound::None,
            (Codec::Images, _) => true, // they have none
            (_, Container::Mp4) => matches!(self.sound, Sound::None | Sound::Aac | Sound::Mp3),
            (_, Container::Mov) => matches!(self.sound, Sound::None | Sound::Aac | Sound::Pcm),
            (_, Container::Mkv) => true,
        };
        if !fits {
            self.sound = if self.codec == Codec::SoundOnly || self.master() { Sound::Pcm } else { Sound::Aac };
        }
        let ok = match self.codec {
            Codec::H264 => [0, 66, 77, 100].contains(&self.profile),
            Codec::ProRes => self.profile < 4,
            Codec::DnxHr | Codec::Images => self.profile < 3,
            _ => self.profile == 0,
        };
        if !ok {
            self.profile = if self.codec == Codec::ProRes { 2 } else { 0 };
        }
        if !self.can_hold_rate() && self.rate == Rate::Constant {
            self.rate = Rate::Variable;
        }
        // SVT-AV1 takes no more than 100 Mb/s.
        let most = if self.software && self.codec == Codec::Av1 { 100_000_000 } else { 800_000_000 };
        self.bitrate = self.bitrate.clamp(100_000, most);
        self.quality = self.quality.clamp(1, 100);
    }

    /// The file name's ending; none for a folder of pictures.
    pub fn ext(&self) -> &'static str {
        match (self.codec, self.container) {
            (Codec::Images, _) => "",
            (Codec::SoundOnly, _) => match self.sound {
                Sound::Aac => "m4a",
                Sound::Mp3 => "mp3",
                Sound::Flac => "flac",
                _ => "wav",
            },
            (_, Container::Mp4) => "mp4",
            (_, Container::Mov) => "mov",
            (_, Container::Mkv) => "mkv",
        }
    }

    fn gop(&self, fps: (u32, u32)) -> Option<u32> {
        (self.key_secs > 0.0).then(|| (self.key_secs * fps.0 as f32 / fps.1 as f32).round().max(1.0) as u32)
    }

    fn tuning(&self, fps: (u32, u32)) -> mf::Tuning {
        mf::Tuning {
            av1: self.codec == Codec::Av1,
            quality: (self.rate == Rate::Quality).then_some(self.quality),
            constant: self.rate == Rate::Constant,
            effort: match self.effort {
                Effort::Fast => Some(0),
                Effort::Balanced => None,
                Effort::Best => Some(100),
            },
            gop: self.gop(fps),
            profile: (self.codec == Codec::H264 && self.profile > 0).then_some(self.profile),
            aac: Some(self.sound_kbps.min(192)),
        }
    }

    /// FFmpeg's arguments for the picture. `amf`: on an AMD card.
    fn picture_args(&self, fps: (u32, u32), amf: bool) -> Vec<String> {
        if self.images() {
            // What JPEG files mean by their colours, whatever the picture's size.
            let jpeg = "scale=flags=accurate_rnd+full_chroma_int:out_color_matrix=bt601:out_range=pc,format=yuvj444p";
            let v: &[&str] = match self.profile {
                0 => &["-c:v", "png", "-pix_fmt", "rgb24"],
                1 => &["-c:v", "tiff", "-compression_algo", "lzw", "-pix_fmt", "rgb24"],
                _ => &["-vf", jpeg, "-c:v", "mjpeg", "-q:v", "2"],
            };
            return v.iter().chain(&["-f", "image2", "-start_number", "1"]).map(|s| s.to_string()).collect();
        }
        let pick = |v: [&str; 3]| v[self.effort as usize].to_string();
        let mut a: Vec<String> = Vec::new();
        let mut add = |k: &str, v: String| a.extend([k.to_string(), v]);
        if self.master() {
            // Straight from RGB, so the colour keeps its 4:2:2 detail.
            let pix = if self.codec == Codec::ProRes { "yuv422p10le" } else { "yuv422p" };
            add("-vf", format!("scale=flags=accurate_rnd+full_chroma_int:out_color_matrix=bt709:out_range=tv,format={pix}"));
        }
        match self.codec {
            Codec::ProRes => {
                add("-c:v", "prores_ks".into());
                add("-profile:v", self.profile.to_string());
                add("-vendor", "apl0".into());
            }
            Codec::DnxHr => {
                add("-c:v", "dnxhd".into());
                add("-profile:v", ["dnxhr_lb", "dnxhr_sq", "dnxhr_hq"][self.profile.min(2) as usize].into());
            }
            // What an older card doesn't know of these, it leaves out.
            codec if amf => {
                let best = self.effort == Effort::Best;
                add("-c:v", match codec { Codec::H264 => "h264_amf", Codec::H265 => "hevc_amf", _ => "av1_amf" }.into());
                add("-usage", if best { "high_quality" } else { "transcoding" }.into());
                add("-quality", if best { "high_quality" } else { "quality" }.into());
                let b_frames = codec == Codec::Av1 || codec == Codec::H264 && self.profile != 66;
                if b_frames {
                    add("-bf", "2".into());
                }
                if self.rate == Rate::Quality {
                    // As the processor's quality scale; AV1 counts to 255.
                    let qp = if codec == Codec::Av1 { 4.0 * (60.0 - 0.45 * self.quality as f32) } else { 41.0 - 0.3 * self.quality as f32 };
                    add("-rc", "cqp".into());
                    for k in ["-qp_i", "-qp_p", "-qp_b"].into_iter().take(2 + b_frames as usize) {
                        add(k, format!("{qp:.0}"));
                    }
                } else {
                    let times = if self.rate == Rate::Constant { 1 } else { 2 };
                    add("-rc", if self.rate == Rate::Constant { "cbr" } else { "vbr_peak" }.into());
                    for (k, times) in [("-b:v", 1), ("-maxrate", times), ("-bufsize", times)] {
                        add(k, (self.bitrate * times).to_string());
                    }
                    if best {
                        for (k, v) in [("-preanalysis", "1"), ("-pa_lookahead_buffer_depth", "21"), ("-pa_taq_mode", "2"), ("-pa_paq_mode", "caq")] {
                            add(k, v.into());
                        }
                    }
                }
                if let Some(g) = self.gop(fps) {
                    add("-g", g.to_string());
                }
                if codec == Codec::H264 && self.profile > 0 {
                    add("-profile:v", match self.profile { 66 => "constrained_baseline", 77 => "main", _ => "high" }.into());
                }
                if codec == Codec::H265 && self.container != Container::Mkv {
                    add("-tag:v", "hvc1".into());
                }
            }
            codec => {
                let (name, preset) = match codec {
                    Codec::H264 => ("libx264", pick(["veryfast", "medium", "slow"])),
                    Codec::H265 => ("libx265", pick(["veryfast", "medium", "slow"])),
                    _ => ("libsvtav1", pick(["11", "8", "5"])),
                };
                add("-c:v", name.into());
                add("-preset", preset);
                add("-pix_fmt", "yuv420p".into());
                // The usual quality scales run the other way: lower is better.
                let crf = if codec == Codec::Av1 { 60.0 - 0.45 * self.quality as f32 } else { 41.0 - 0.3 * self.quality as f32 };
                match self.rate {
                    Rate::Quality => add("-crf", format!("{crf:.0}")),
                    Rate::Constant => {
                        for k in ["-b:v", "-minrate", "-maxrate", "-bufsize"] {
                            add(k, self.bitrate.to_string());
                        }
                    }
                    // Peaks up to twice the rate, or hard openings run far over it.
                    Rate::Variable if codec != Codec::Av1 => {
                        for (k, times) in [("-b:v", 1), ("-maxrate", 2), ("-bufsize", 2)] {
                            add(k, (self.bitrate * times).to_string());
                        }
                    }
                    _ => add("-b:v", self.bitrate.to_string()),
                }
                if let Some(g) = self.gop(fps) {
                    add("-g", g.to_string());
                }
                if codec == Codec::H264 && self.profile > 0 {
                    add("-profile:v", match self.profile { 66 => "baseline", 77 => "main", _ => "high" }.into());
                }
                if codec == Codec::H265 {
                    add("-x265-params", "log-level=error".into());
                    if self.container != Container::Mkv {
                        add("-tag:v", "hvc1".into()); // what Apple's players look for
                    }
                }
            }
        }
        a.extend(["-color_primaries", "bt709", "-color_trc", "bt709", "-colorspace", "bt709", "-color_range", "tv"].map(String::from));
        a
    }

    fn sound_args(&self) -> Vec<String> {
        let kbps = format!("{}k", self.sound_kbps);
        let v: &[&str] = match self.sound {
            Sound::None => &["-an"],
            Sound::Aac => &["-c:a", "aac", "-b:a", &kbps],
            Sound::Mp3 => &["-c:a", "libmp3lame", "-b:a", &kbps],
            Sound::Flac => &["-c:a", "flac"],
            Sound::Pcm => &["-c:a", "pcm_s16le"],
        };
        v.iter().map(|s| s.to_string()).collect()
    }
}

/// The same file on disk, however the paths are written.
pub fn same_file(a: &Path, b: &Path) -> bool {
    a == b || matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

/// Move a finished render into place. Something else (a virus scanner, a preview) may have it open for a moment.
fn put(from: &Path, to: &Path) -> std::io::Result<()> {
    for _ in 0..12 {
        if std::fs::rename(from, to).is_ok() {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    std::fs::rename(from, to)
}

/// Render `p` to `out`. It's written next to it first and moved into place when it's whole, so a render that
/// fails or is stopped never harms a file already there. Refuses to replace one of the program's own sources.
pub fn export(p: &Program, out: &Path, s: &Settings, progress: &AtomicI64, stop: &AtomicBool) -> Result<String> {
    if crate::nest::files(p).iter().any(|src| same_file(src, out)) {
        return Err(Error::new(E_INVALIDARG, "that file is one of the clips on the timeline; pick another name"));
    }
    let mut s = s.clone();
    s.fix();
    if s.images() {
        if out.exists() {
            return Err(Error::new(E_INVALIDARG, "there's something by that name already; pick another one"));
        }
        s.sound = Sound::None;
        // `with_extension` would take the ".2" off "cut v1.2". One left behind by a crash stays: it may not be ours.
        let part = |n: u32| {
            let mut dir = out.as_os_str().to_owned();
            dir.push(if n == 1 { ".part".to_string() } else { format!(".part{n}") });
            std::path::PathBuf::from(dir)
        };
        let dir = (1..).map(part).find(|d| !d.exists()).unwrap();
        std::fs::create_dir(&dir).map_err(|e| fail(format!("{}: {e}", dir.display())))?;
        // For FFmpeg a % begins a number.
        let name = dir.join(out.file_name().unwrap_or_default()).to_string_lossy().replace('%', "%%");
        let pictures = format!("{name}_%06d.{}", ["png", "tif", "jpg"][s.profile.min(2) as usize]);
        let done = make(p, Path::new(&pictures), Path::new(""), Path::new(""), &s, progress, stop);
        if done.is_err() {
            let _ = std::fs::remove_dir_all(&dir); // made just now, by us
        }
        let how = done?;
        return put(&dir, out).map(|_| how).map_err(|e| fail(format!("the pictures are done, but still in {}: {e}", dir.display())));
    }
    let part = out.with_extension(format!("part.{}", s.ext()));
    // Sound for FFmpeg, and a picture it only has to pack, wait in files of their own.
    let (pcm, picture) = (out.with_extension("part.pcm"), out.with_extension("part.picture.mp4"));
    let done = make(p, &part, &pcm, &picture, &s, progress, stop);
    for f in [&pcm, &picture] {
        let _ = std::fs::remove_file(f);
    }
    if done.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    let how = done?;
    let Err(e) = put(&part, out) else { return Ok(how) };
    // The old file is open in a player, say. What took so long to make stays, by another name.
    let stem = out.file_stem().unwrap_or_default().to_string_lossy();
    let other = (2..).map(|n| out.with_file_name(format!("{stem} ({n}).{}", s.ext()))).find(|f| !f.exists()).unwrap();
    let at = if std::fs::rename(&part, &other).is_ok() { other } else { part };
    Err(fail(format!("the render is done, but {} is in use ({e}): it was saved as {}", out.display(), at.display())))
}

fn fail(e: impl std::fmt::Display) -> Error {
    Error::new(E_FAIL, e.to_string())
}

fn stopped(stop: &AtomicBool) -> Result<()> {
    if stop.load(Ordering::Relaxed) { Err(Error::new(E_ABORT, "stopped")) } else { Ok(()) }
}

fn make(p: &Program, part: &Path, pcm: &Path, picture: &Path, s: &Settings, progress: &AtomicI64, stop: &AtomicBool) -> Result<String> {
    mf::init_thread()?;
    if p.duration() <= 0 {
        return Err(Error::new(E_INVALIDARG, "the timeline is empty"));
    }
    if s.sound != Sound::None || s.codec == Codec::SoundOnly {
        // Players make silence of a file they can't open; a render has to say so.
        for f in crate::nest::sounds(&p.audio).iter().filter(|f| !crate::decode::is_generator(f)) {
            std::fs::File::open(f).map_err(|e| fail(format!("can't read the sound of {}: {e}", f.display())))?;
        }
        crate::clean::finish(&crate::clean::wants(&p.audio, 0), stop).map_err(|e| fail(format!("noise removal: {e}")))?;
        stopped(stop)?;
    }
    if s.codec == Codec::SoundOnly && s.sound == Sound::Pcm {
        write_sound(p, part, true, progress, stop)?;
        return Ok("WAV".into());
    }
    let amf = s.by_amf();
    if s.direct() && !amf {
        return write(p, part, s, None, progress, stop);
    }
    let sound = s.sound != Sound::None;
    if sound {
        write_sound(p, pcm, false, &AtomicI64::new(0), stop)?;
    }
    let text = |v: &[&str]| -> Vec<OsString> { v.iter().map(OsString::from).collect() };
    let sound_in = if sound { [text(&["-f", "s16le", "-ar", &RATE.to_string(), "-ac", "2", "-i"]), vec![pcm.into()]].concat() } else { Vec::new() };
    let tail = [s.sound_args().into_iter().map(OsString::from).collect(), vec![part.into()]].concat();
    if s.codec != Codec::SoundOnly && s.picture_by_ffmpeg() {
        return write(p, part, s, Some((sound_in, tail, false)), progress, stop);
    }
    if amf {
        match write(p, part, s, Some((sound_in.clone(), tail.clone(), true)), progress, stop) {
            // This card or driver can't: Windows' way, as on any other card.
            Err(_) if !stop.load(Ordering::Relaxed) => {
                progress.store(0, Ordering::Relaxed);
                if s.direct() {
                    return write(p, part, s, None, progress, stop);
                }
            }
            done => return done,
        }
    }
    // The graphics card makes the picture; FFmpeg packs it with the sound.
    let mut how = String::from("sound");
    let mut args = Vec::new();
    if s.codec != Codec::SoundOnly {
        how = write(p, picture, &Settings { sound: Sound::None, ..s.clone() }, None, progress, stop)?;
        args = [text(&["-i"]), vec![picture.into()]].concat();
    }
    args.extend(sound_in);
    if s.codec != Codec::SoundOnly {
        args.extend(text(&["-c:v", "copy"]));
    }
    args.extend(tail);
    let mut w = ff::Writer::start(&args).map_err(fail)?;
    while w.running() {
        stopped(stop)?;
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    w.finish().map_err(fail)?;
    Ok(how)
}

/// All the sound as plain samples, in a WAV file or without any header.
fn write_sound(p: &Program, out: &Path, wav: bool, progress: &AtomicI64, stop: &AtomicBool) -> Result<()> {
    let mut f = std::io::BufWriter::new(std::fs::File::create(out).map_err(fail)?);
    let frames = p.duration() * RATE / SEC;
    if wav {
        let Some(bytes) = u32::try_from(frames * 4).ok().filter(|b| *b < u32::MAX - 36) else {
            return Err(fail("a WAV file can't hold more than about 6 hours; pick FLAC"));
        };
        let (rate, n16, n32) = (RATE as u32, |v: u16| v.to_le_bytes().to_vec(), |v: u32| v.to_le_bytes().to_vec());
        let head = [b"RIFF".to_vec(), n32(bytes + 36), b"WAVEfmt ".to_vec(), n32(16), n16(1), n16(2), n32(rate), n32(rate * 4), n16(4), n16(16), b"data".to_vec(), n32(bytes)].concat();
        f.write_all(&head).map_err(fail)?;
    }
    let mut sources: Vec<Source> = p.audio.iter().map(|t| Source::new(t.clone(), 0)).collect();
    let (mut decoders, mut done) = (Vec::new(), 0);
    while done < frames {
        stopped(stop)?;
        let n = (frames - done).min(RATE / 10);
        f.write_all(&audio::mix(&mut sources, &mut decoders, n as usize)).map_err(fail)?;
        done += n;
        progress.store(done * SEC / RATE, Ordering::Relaxed);
    }
    f.flush().map_err(fail)
}

/// Where finished frames go.
enum Sink {
    Mf(Encoder),
    Ff(ff::Writer),
}

type Picture = std::result::Result<Vec<u8>, String>;
type Job = Box<dyn FnOnce() -> Vec<u8> + Send>;

/// Lays frames on the output's grid in order, with the sound in step. Pictures that need work are made by
/// other threads, many at once; they wait in `coming` for their turn.
struct Feed<'a> {
    sink: Sink,
    fps: (u32, u32),
    /// Slots handed out, and slots written.
    n: i64,
    written: i64,
    coming: VecDeque<(Receiver<Picture>, i64)>,
    ahead: usize,
    jobs: Sender<(Job, Sender<Picture>)>,
    black: Vec<u8>,
    sources: Vec<Source>,
    decoders: Vec<audio::Decoders>,
    pcm: i64,
    /// Where the sound ends; 0 without any.
    sound_end: i64,
    progress: &'a AtomicI64,
    stop: &'a AtomicBool,
}

/// A slot starting within a rounding error of a frame's end isn't its own.
const ROUNDING: i64 = SEC / 1000;

impl Feed<'_> {
    /// Slot times come from the frame number, so they don't drift.
    fn slot(&self, n: i64) -> i64 {
        n * SEC * self.fps.1 as i64 / self.fps.0 as i64
    }

    /// How many slots there are from the next one up to `t`.
    fn slots_until(&self, t: i64) -> i64 {
        (0..).find(|k| self.slot(self.n + k) + ROUNDING >= t).unwrap_or(0)
    }

    /// The next slot is written: its sound too, so the muxer never holds a pile of frames.
    fn step(&mut self) -> Result<()> {
        self.progress.store(self.slot(self.written), Ordering::Relaxed);
        self.written += 1;
        self.sound_to(self.slot(self.written))
    }

    fn sound_to(&mut self, t: i64) -> Result<()> {
        let end = t.min(self.sound_end) * RATE / SEC;
        while let Sink::Mf(enc) = &self.sink
            && self.pcm < end
        {
            let n = (end - self.pcm).min(RATE / 10);
            let pcm = audio::mix(&mut self.sources, &mut self.decoders, n as usize);
            self.pcm += enc.write_pcm(&mf::sample_from_bytes(&pcm)?, self.pcm)?;
        }
        Ok(())
    }

    fn put(&mut self, bytes: &[u8], count: i64) -> Result<()> {
        for _ in 0..count {
            stopped(self.stop)?;
            let (t, frame) = (self.slot(self.written), self.slot(1));
            match &mut self.sink {
                Sink::Mf(enc) => enc.write(enc.video, &mf::sample_from_bytes(bytes)?, t, frame)?,
                Sink::Ff(w) => w.write(bytes).map_err(fail)?,
            }
            self.step()?;
        }
        Ok(())
    }

    /// Write what's coming until at most `keep` pictures are left on their way.
    fn drain(&mut self, keep: usize) -> Result<()> {
        while self.coming.len() > keep {
            let (picture, count) = self.coming.pop_front().unwrap();
            let bytes = loop {
                stopped(self.stop)?;
                match picture.recv_timeout(std::time::Duration::from_millis(100)) {
                    Ok(b) => break b.map_err(fail)?,
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => return Err(fail("a frame could not be made")),
                }
            };
            self.put(&bytes, count)?;
        }
        Ok(())
    }

    /// `job` makes the picture of the next `count` slots.
    fn make(&mut self, job: Job, count: i64) -> Result<()> {
        let (tx, rx) = channel();
        self.jobs.send((job, tx)).map_err(fail)?;
        self.coming.push_back((rx, count));
        self.n += count;
        self.drain(self.ahead)
    }

    /// A decoded sample as it is, for the next `count` slots.
    fn sample(&mut self, s: &Sample, count: i64) -> Result<()> {
        self.drain(0)?;
        let Sink::Mf(_) = &self.sink else { return Err(fail("this encoder takes no samples")) };
        for k in 0..count {
            stopped(self.stop)?;
            // Never re-time a sample already given to the encoder.
            let sample = if k > 0 { mf::copy_sample(&s.to_mf()?)? } else { s.to_mf()? };
            let (t, frame) = (self.slot(self.written), self.slot(1));
            if let Sink::Mf(enc) = &self.sink {
                enc.write(enc.video, &sample, t, frame)?;
            }
            self.n += 1;
            self.step()?;
        }
        Ok(())
    }

    fn black_until(&mut self, t: i64) -> Result<()> {
        let count = self.slots_until(t);
        if count > 0 {
            self.drain(0)?;
            let black = std::mem::take(&mut self.black);
            self.n += count;
            let r = self.put(&black, count);
            self.black = black;
            r?;
        }
        Ok(())
    }
}

/// Returns a description of the encode/decode pipelines used.
/// `progress` receives the timeline time written so far; setting `stop` ends it with an error.
/// `format`: the timeline's size and rate; None takes the first picture's. Every source is fitted to the
/// size (black bars for other shapes) and conformed to the rate (frames repeated or dropped).
/// `ffmpeg`: encode there instead, with these arguments for the sound's input and for the output; on an AMD card or the processor.
fn write(p: &Program, out: &Path, set: &Settings, ffmpeg: Option<(Vec<OsString>, Vec<OsString>, bool)>, progress: &AtomicI64, stop: &AtomicBool) -> Result<String> {
    let gpu = Gpu::new().ok();
    // The output takes the size and rate of the first picture on the timeline.
    let first = p.paths()
        .find(|p| !is_generator(p))
        .or_else(|| p.paths().next())
        .ok_or_else(|| Error::new(E_INVALIDARG, "the timeline is empty"))?;
    let first = Decoder::open(first, None, VideoOut::Rgb { max_width: 16 }, false)?.info;
    let (width, height) = match set.format {
        Some(f) => export_size(f.width, f.height, set.big()),
        None => export_size(first.width, first.height, set.big()),
    };
    // A still or sound has no rate of its own: 30 fps.
    let fps = match set.format {
        Some(f) if f.fps.0 > 0 && f.fps.1 > 0 => f.fps,
        _ if first.fps.0 == 0 || first.fps.1 == 0 || !first.has_video() || first.still => (30, 1),
        _ => first.fps,
    };
    let (w, h) = (width as usize, height as usize);
    // Editing codecs keep more colour than the encoder's usual 4:2:0, so they get RGB.
    let rgb = set.master();
    let busy = ffmpeg.as_ref().is_some_and(|f| !f.2);
    let sink = match ffmpeg {
        Some((sound_in, tail, amf)) => {
            // Name the colours going in too, or FFmpeg converts from what it guesses.
            let raw: &[&str] = if rgb { &["-pix_fmt", "rgba"] } else { &["-pix_fmt", "nv12", "-colorspace", "bt709", "-color_range", "tv"] };
            let (size, rate) = (format!("{width}x{height}"), format!("{}/{}", fps.0, fps.1));
            let mut a: Vec<OsString> = ["-f", "rawvideo"].into_iter().chain(raw.iter().copied()).chain(["-s", &size, "-r", &rate, "-i", "pipe:0"]).map(OsString::from).collect();
            a.extend(sound_in);
            a.extend(set.picture_args(fps, amf).into_iter().map(OsString::from));
            a.extend(tail);
            Sink::Ff(ff::Writer::start(&a).map_err(fail)?)
        }
        None => {
            let e = EncodeSettings { width, height, fps, bitrate: set.bitrate, hevc: set.codec == Codec::H265, audio: set.sound != Sound::None, tune: set.tuning(fps) };
            Sink::Mf(Encoder::create(out, gpu.as_ref(), &e).map_err(|e| match (set.codec, width.max(height)) {
                (Codec::Av1, _) => Error::new(e.code(), format!("this PC has no AV1 encoder for {width} × {height}; turn on Encode on the processor ({})", e.message())),
                (_, 4097..) => Error::new(e.code(), format!("this PC's H.265 encoder can't write {width} × {height}; pick a smaller resolution ({})", e.message())),
                _ => e,
            })?)
        }
    };

    // Pictures made at once: one per core, as memory allows (about 100 bytes a pixel while one is being made).
    let mut cores = comp::cores();
    if set.gentle || busy {
        cores = (cores / 2).max(1); // FFmpeg's encoder needs the rest
    }
    let layers = p.video.iter().filter_map(|s| s.stack.as_ref()).flat_map(|s| &s.layers);
    let bigger = layers.flat_map(|l| std::iter::once(l).chain(l.from.as_deref().map(|f| &f.0))).any(|l| l.seg.upscale);
    let area = if bigger { (w * h).max(crate::enhance::MOST as usize) } else { w * h };
    let room = crate::cache::memory().1 as f64 * 0.5 * (1u64 << 30) as f64 / (area * 100) as f64;
    let workers = (room as usize).clamp(1, cores);
    let quit = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let (jobs, queue) = channel::<(Job, Sender<Picture>)>();
        let queue = Arc::new(Mutex::new(queue));
        for _ in 0..workers {
            let (queue, quit) = (queue.clone(), &quit);
            scope.spawn(move || {
                comp::set_threads((cores / workers).max(1));
                loop {
                    let next = queue.lock().unwrap().recv();
                    let Ok((job, to)) = next else { break };
                    if !quit.load(Ordering::Relaxed) {
                        let made = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job)).map_err(|_| "a frame could not be made".to_string());
                        let _ = to.send(made);
                    }
                }
            });
        }
        let feed = Feed {
            sink,
            fps,
            n: 0,
            written: 0,
            coming: VecDeque::new(),
            ahead: workers + workers / 2,
            jobs,
            black: if rgb { [0, 0, 0, 255].repeat(w * h) } else { [vec![16u8; w * h], vec![128u8; w * h / 2]].concat() },
            sources: p.audio.iter().map(|t| Source::new(t.clone(), 0)).collect(),
            decoders: Vec::new(),
            pcm: 0,
            sound_end: if set.sound == Sound::None { 0 } else { p.duration() },
            progress,
            stop,
        };
        let r = crate::enhance::finished(|| frames(p, feed, gpu.as_ref(), (w, h), rgb));
        quit.store(true, Ordering::Relaxed);
        r
    })
}

/// Decode every segment and hand its frames to `feed`.
fn frames(p: &Program, mut feed: Feed, gpu: Option<&Gpu>, (w, h): (usize, usize), rgb: bool) -> Result<String> {
    // What the encoder takes, from finished RGBA or from a picture.
    let pack = move |rgba: Vec<u8>, rw: usize, rh: usize| match (rgb, (rw, rh) == (w, h)) {
        (true, true) => rgba,
        (true, false) => Img::from_rgba(&rgba, rw, rh).fit(w, h).to_rgba(),
        (false, true) => comp::rgba_to_nv12(&rgba, w, h),
        (false, false) => Img::from_rgba(&rgba, rw, rh).to_nv12(w, h),
    };
    let mut pipeline = String::new();
    let mut offset = 0; // timeline time where this segment starts
    // Output frames sit on one grid from 0; each source frame fills the grid slots it covers (repeated or
    // dropped when the rates differ), and anything without a picture is black.
    let mut reels = Reels::new(gpu.cloned(), w as u32);
    for seg in &p.video {
        let len = seg.src_out - seg.src_in;
        let end = offset + len;
        // Layers, titles and transitions: decoded here, put together by the workers.
        if let Some(stack) = &seg.stack {
            for _ in 0..feed.slots_until(end) {
                stopped(feed.stop)?;
                let t = seg.src_in + (feed.slot(feed.n) - offset).max(0);
                let (stack, shots) = (stack.clone(), stack.fetch(&mut reels, t).map_err(fail)?);
                feed.make(
                    Box::new(move || {
                        if let Some(mut rgba) = stack.flat(&shots, t, w, h) {
                            rgba.chunks_exact_mut(4).for_each(|p| p[3] = 255);
                            return pack(rgba, w, h);
                        }
                        let img = stack.layered(&shots, t, w, h);
                        if rgb { img.to_rgba() } else { img.to_nv12(w, h) }
                    }),
                    1,
                )?;
            }
            if pipeline.is_empty() {
                pipeline = "layers".into();
            }
            offset = end;
            continue;
        }
        let Some(path) = &seg.path else {
            feed.black_until(end)?;
            offset = end;
            continue;
        };
        // Clips with a look are decoded to RGB, processed on the CPU and converted back to NV12, and so are
        // sources of another size: the GPU scaler would stretch other shapes, and shrinking NV12 with it changes
        // the contrast (71 → 54, 182 → 198 on an RTX 4060), while its RGB output is exact. The rest go GPU
        // decoder → GPU encoder untouched.
        let comp = seg.comp.clone().filter(|c| !c.is_passthrough(None));
        let grade = seg.grade.clone().filter(|g| !g.is_identity());
        let info = Decoder::open(path, None, VideoOut::Rgb { max_width: 16 }, false)?.info;
        let work = comp.is_some() || grade.is_some() || (info.width as usize, info.height as usize) != (w, h) || matches!(feed.sink, Sink::Ff(_));
        let out = if work { VideoOut::Rgb { max_width: w as u32 } } else { VideoOut::Nv12 { width: w as u32, height: h as u32 } };
        let mut dec = Decoder::open(path, gpu, out, false)?;
        // A decoder that fixes colours itself (BT.2020 sources) hands over RGB, never raw samples.
        let cpu = work || dec.own_colour();
        if seg.src_in > 0 {
            dec.seek(seg.src_in)?;
        }
        while let Some(s) = dec.read(VIDEO)? {
            if s.time >= seg.src_out {
                break;
            }
            let t = offset + s.time - seg.src_in;
            let d = if s.duration > 0 { s.duration } else { feed.slot(1) };
            let count = feed.slots_until((t + d).min(end));
            if count == 0 {
                stopped(feed.stop)?;
                continue; // before the in point, or dropped for a slower timeline rate
            }
            if pipeline.is_empty() {
                let gpu_note = if Decoder::on_gpu(&s) { "GPU frames" } else { "CPU frames" };
                pipeline = format!("{} ({gpu_note})", dec.pipeline());
            }
            if cpu {
                let (rgba, dw, dh, at) = (dec.to_rgba(&s)?, dec.width as usize, dec.height as usize, s.time);
                let (comp, grade) = (comp.clone(), grade.clone());
                feed.make(Box::new(move || pack(comp::process(rgba.into(), dw, dh, at, comp.as_deref(), None, grade.as_deref()), dw, dh)), count)?;
            } else {
                feed.sample(&s, count)?;
            }
        }
        // Sound longer than its picture: the last frame stays, as in the viewer.
        let left = feed.slots_until(end);
        if left > 0 && info.has_video() {
            reels.rest();
            if let (Some(f), at, _) = reels.present(path, seg.src_out - 1).map_err(fail)? {
                feed.make(Box::new(move || pack(comp::process(f.rgba.into(), f.width, f.height, at, comp.as_deref(), None, grade.as_deref()), f.width, f.height)), left)?;
            }
        }
        feed.black_until(end)?;
        offset = end;
    }
    // Sound that runs past the last picture (or a timeline with no picture) gets black frames under it.
    let total = p.duration();
    feed.black_until(total)?;
    feed.drain(0)?;
    feed.sound_to(total)?;
    match feed.sink {
        Sink::Mf(enc) => {
            let report = format!("encode: {} | decode: {pipeline}", enc.pipeline());
            enc.finish()?;
            Ok(report)
        }
        Sink::Ff(w) => {
            w.finish().map_err(fail)?;
            Ok(format!("encode: FFmpeg | decode: {pipeline}"))
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn export(p: &Program, out: &Path, bitrate: u32, format: Option<Format>, progress: &AtomicI64) -> Result<String> {
        super::export(p, out, &Settings { bitrate, format, ..Default::default() }, progress, &AtomicBool::new(false))
    }

    #[test]
    fn hevc_without_sound_and_safe_outputs() {
        let dir = std::env::temp_dir().join("rustcut-test").join("queue");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("in.mp4");
        make_clip(&src, 1);
        let ramp = std::env::temp_dir().join("rustcut-test").join("ramp.mp4");
        let enc = Encoder::create(&ramp, None, &EncodeSettings { width: 1280, height: 720, fps: (30, 1), bitrate: 8_000_000, hevc: false, audio: false, ..Default::default() }).unwrap();
        let nv12: Vec<u8> = (0..1280 * 720).map(|i| (16 + i / 1280 * 200 / 720) as u8).chain(vec![128; 1280 * 360]).collect();
        for f in 0..15 {
            enc.write(enc.video, &mf::sample_from_bytes(&nv12).unwrap(), f * SEC / 30, SEC / 30).unwrap();
        }
        enc.finish().unwrap();
        let seg = Seg { path: Some(src.clone()), src_in: 0, src_out: SEC, ..Seg::default() };
        let p = Program { video: vec![seg.clone()], audio: vec![vec![seg]] };
        let (progress, go) = (AtomicI64::new(0), AtomicBool::new(false));
        let s = Settings { bitrate: 6_000_000, format: Some(Format { width: 640, height: 360, fps: (30, 1) }), codec: Codec::H265, sound: Sound::None, ..Default::default() };
        let out = dir.join("out.mp4");
        super::export(&p, &out, &s, &progress, &go).unwrap();
        let (info, frames, _) = count_video_frames(&out);
        assert_eq!((info.width, info.height, info.has_audio, frames), (640, 360, false, 30));
        if crate::ff::tool("ffprobe").is_some() {
            assert_eq!(crate::ff::probe(&out).unwrap().codec, "hevc");
        }
        // With sound, at twice the source's rate (every frame repeats), nothing is lost and the picture isn't
        // padded or squashed: the frame matches the source's, top to bottom.
        for hevc in [false, true] {
            let s = Settings { bitrate: 8_000_000, format: Some(Format { width: 640, height: 360, fps: (60, 1) }), codec: if hevc { Codec::H265 } else { Codec::H264 }, ..Default::default() };
            let twice = dir.join("twice.mp4");
            super::export(&p, &twice, &s, &progress, &go).unwrap();
            let (info, frames, _) = count_video_frames(&twice);
            assert_eq!((info.width, info.height, frames), (640, 360, 60), "H.265: {hevc}");
            // The same for a picture that gets brighter downwards: each row keeps its level.
            super::export(&Program { video: vec![Seg { path: Some(ramp.clone()), src_in: 0, src_out: SEC / 2, ..Seg::default() }], audio: vec![] }, &twice, &s, &progress, &go).unwrap();
            // And again from that file, at its own size.
            let again = dir.join("again.mp4");
            super::export(&Program { video: vec![Seg { path: Some(twice.clone()), src_in: 0, src_out: SEC / 2, ..Seg::default() }], audio: vec![] }, &again, &s, &progress, &go).unwrap();
            for (path, gpu) in [&twice, &again].into_iter().flat_map(|p| [(p, None), (p, Gpu::new().ok())]) {
                let mut d = Decoder::open(path, gpu.as_ref(), VideoOut::Rgb { max_width: 640 }, false).unwrap();
                let s = d.read(VIDEO).unwrap().unwrap();
                let px = d.to_rgba(&s).unwrap();
                assert_eq!((d.width, d.height), (640, 360));
                for y in [2, 100, 180, 300, 357] {
                    let (got, want) = (px[(y * 640 + 320) * 4] as f32, (y as f32 / 360.0 * 200.0) * 255.0 / 219.0);
                    assert!((got - want).abs() < 5.0, "{}, H.265 {hevc}, GPU {}, row {y}: {got} instead of {want}", path.display(), gpu.is_some());
                }
            }
            std::fs::remove_file(&again).unwrap();
            std::fs::remove_file(&twice).unwrap();
        }
        // A stopped render leaves the finished file from before alone, and nothing half-written behind.
        let before = std::fs::read(&out).unwrap();
        assert!(super::export(&p, &out, &s, &progress, &AtomicBool::new(true)).is_err());
        assert!(std::fs::read(&out).unwrap() == before);
        // A source is never overwritten, however its path is spelled.
        let source = std::fs::read(&src).unwrap();
        assert!(super::export(&p, &dir.join("..").join("queue").join("in.mp4"), &s, &progress, &go).is_err());
        assert!(std::fs::read(&src).unwrap() == source);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2, "just the source and the render");
    }
    use crate::comp::{Comp, Op};
    use crate::grade::Grade;
    use crate::player::Seg;
    use std::sync::Arc;

    /// Synthetic 1280x720 30 fps clip with a 440 Hz tone, written through the real encoder.
    pub(crate) fn make_clip(path: &Path, seconds: i64) -> String {
        mf::init_thread().unwrap();
        let gpu = Gpu::new().ok();
        let (w, h) = (1280usize, 720usize);
        let enc = Encoder::create(path, gpu.as_ref(), &EncodeSettings { width: w as u32, height: h as u32, fps: (30, 1), bitrate: 8_000_000, hevc: false, audio: true, ..Default::default() }).unwrap();
        let frame = SEC / 30;
        let pcm_per_frame = (RATE / 30) as usize;
        for f in 0..seconds * 30 {
            let mut nv12 = vec![128u8; w * h * 3 / 2];
            for (i, y) in nv12[..w * h].iter_mut().enumerate() {
                *y = ((i % w) as i64 + f * 8) as u8;
            }
            enc.write(enc.video, &mf::sample_from_bytes(&nv12).unwrap(), f * frame, frame).unwrap();
            let pcm: Vec<u8> = (0..pcm_per_frame)
                .flat_map(|i| {
                    let t = (f as usize * pcm_per_frame + i) as f32 / RATE as f32;
                    let v = ((t * 440.0 * std::f32::consts::TAU).sin() * 8000.0) as i16;
                    [v.to_le_bytes(), v.to_le_bytes()].concat()
                })
                .collect();
            enc.write_pcm(&mf::sample_from_bytes(&pcm).unwrap(), f * pcm_per_frame as i64).unwrap();
        }
        let report = enc.pipeline();
        enc.finish().unwrap();
        report
    }

    fn count_video_frames(path: &Path) -> (mf::Info, usize, bool) {
        let gpu = Gpu::new().ok();
        let mut d = Decoder::open(path, gpu.as_ref(), VideoOut::Rgb { max_width: 640 }, false).unwrap();
        let (mut n, mut on_gpu) = (0, false);
        while let Some(s) = d.read(VIDEO).unwrap() {
            if n == 0 {
                on_gpu = Decoder::on_gpu(&s);
                let rgba = d.to_rgba(&s).unwrap();
                assert_eq!(rgba.len(), (d.width * d.height * 4) as usize);
            }
            n += 1;
        }
        (d.info.clone(), n, on_gpu)
    }

    #[test]
    fn export_sizes_fit_the_encoder() {
        let export_size = |w, h| super::export_size(w, h, false);
        assert_eq!(export_size(1920, 1080), (1920, 1080));
        assert_eq!(export_size(1081, 1921), (1080, 1920), "odd sizes round down to even");
        let (w, h) = export_size(6000, 4000);
        assert!(w.div_ceil(16) * h.div_ceil(16) <= 36_864 && (w as f64 / h as f64 - 1.5).abs() < 0.01, "too big: scaled down, same shape: {w}x{h}");
        assert_eq!(export_size(3840, 2160), (3840, 2160), "4K UHD fits");
        assert_eq!(export_size(101, 75), (160, 118), "too small: scaled up, same shape");
        assert_eq!(export_size(0, 0), (1920, 1080), "sound only");
        for size in [(7680, 4320), (8192, 4320), (4320, 7680)] {
            assert_eq!(super::export_size(size.0, size.1, true), size, "H.265 takes 8K");
            assert!(export_size(size.0, size.1).0.max(export_size(size.0, size.1).1) <= 4096);
        }
        let (w, h) = export_size(10_000, 10);
        assert!((160..=4096).contains(&w) && (64..=4096).contains(&h) && w % 2 == 0 && h % 2 == 0);
    }

    /// FFmpeg takes every option for AMD's encoders. Without such a card they stop later, when they look for its driver.
    #[test]
    fn amd_encoder_options_are_understood() {
        if !ff::installed() {
            return eprintln!("FFmpeg not installed: skipped");
        }
        for codec in [Codec::H264, Codec::H265, Codec::Av1] {
            for rate in [Rate::Variable, Rate::Constant, Rate::Quality] {
                for effort in [Effort::Balanced, Effort::Best] {
                    for profile in if codec == Codec::H264 { &[0, 66, 77, 100][..] } else { &[0] } {
                        let s = Settings { codec, rate, effort, profile: *profile, key_secs: 1.0, ..Settings::default() };
                        let args = s.picture_args((30, 1), true);
                        let o = ff::command("ffmpeg").unwrap().args(["-v", "error", "-f", "lavfi", "-i", "color=s=640x360:r=30:d=0.2,format=nv12"]).args(&args).args(["-f", "null", "-"]).output().unwrap();
                        let said = String::from_utf8_lossy(&o.stderr);
                        assert!(o.status.success() || said.contains("amfrt64.dll") && !said.contains("option"), "{args:?}: {said}");
                    }
                }
            }
        }
    }

    /// 8K at 120 fps, with a real encoder: a clip fitted up to it, and a title's worth of layers.
    #[test]
    fn exports_8k_at_120() {
        let dir = std::env::temp_dir().join("rustcut-test");
        std::fs::create_dir_all(&dir).unwrap();
        let (src, out) = (dir.join("8k-source.mp4"), dir.join("8k.mp4"));
        make_clip(&src, 1);
        let clip = Seg { path: Some(src), src_out: SEC / 20, ..Seg::default() };
        let stack = crate::player::Stack { size: (7680, 4320), fps: crate::monitor::Fps(120, 1), phase: 0, layers: vec![crate::player::Layer { seg: clip.clone(), ..Default::default() }] };
        let layered = Seg { src_out: SEC / 60, stack: Some(std::sync::Arc::new(stack)), ..Seg::default() };
        let p = Program { video: vec![clip, layered], audio: vec![] };
        let s = Settings { bitrate: 100_000_000, format: Some(Format { width: 7680, height: 4320, fps: (120, 1) }), codec: Codec::H265, sound: Sound::None, ..Default::default() };
        let how = super::export(&p, &out, &s, &AtomicI64::new(0), &AtomicBool::new(false)).unwrap();
        println!("{how}");
        let mut d = Decoder::open(&out, None, VideoOut::Rgb { max_width: 640 }, false).unwrap();
        assert_eq!((d.info.width, d.info.height, d.info.fps.0 / d.info.fps.1), (7680, 4320, 120));
        let mut n = 0;
        while d.read(VIDEO).unwrap().is_some() {
            n += 1;
        }
        assert_eq!(n, 8);
    }

    /// Timelines whose first picture can't be encoded as-is: an odd-sized photo, a photo too big for
    /// H.264, and sound with no picture at all.
    #[test]
    fn exports_awkward_timelines() {
        let Some(_) = crate::ff::tool("ffmpeg") else { return eprintln!("FFmpeg not installed: skipped") };
        let dir = std::env::temp_dir().join("rustcut-test");
        let progress = AtomicI64::new(0);
        let odd = crate::ff::tests::make("odd.png", &["-f", "lavfi", "-i", "color=c=blue:size=101x75", "-frames:v", "1"]).unwrap();
        let huge = crate::ff::tests::make("huge.png", &["-f", "lavfi", "-i", "color=c=blue:size=6000x4000", "-frames:v", "1"]).unwrap();
        let tone = crate::ff::tests::make("tone2.wav", &["-f", "lavfi", "-i", "sine=frequency=440:duration=1"]).unwrap();
        for (name, path, video, want) in [("odd", odd, true, Some((160, 118))), ("huge", huge, true, None), ("sound", tone, false, Some((1920, 1080)))] {
            let seg = Seg { path: Some(path), src_in: 0, src_out: SEC / 2, ..Seg::default() };
            let program = if video { Program { video: vec![seg], audio: vec![] } } else { Program { video: vec![], audio: vec![vec![seg]] } };
            let out = dir.join(format!("awkward-{name}.mp4"));
            let r = export(&program, &out, 4_000_000, None, &progress);
            assert!(r.is_ok(), "{name}: {r:?}");
            let d = Decoder::open(&out, None, VideoOut::Rgb { max_width: 64 }, false).unwrap();
            let size = (d.info.width, d.info.height);
            assert!(size.0 > 0 && size.0 <= 4096 && size.1 <= 4096 && size.0 % 2 == 0 && size.1 % 2 == 0, "{name}: {size:?}");
            if let Some(w) = want {
                assert_eq!(size, w, "{name}");
            }
        }
    }

    #[test]
    fn encode_split_export_roundtrip() {
        let dir = std::env::temp_dir().join("rustcut-test");
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("source.mp4");
        let enc_report = make_clip(&src, 3);
        println!("source encoder: {enc_report}");

        let (info, frames, on_gpu) = count_video_frames(&src);
        println!("source: {info:?}, {frames} frames, decoded on GPU: {on_gpu}");
        assert_eq!((info.width, info.height), (1280, 720));
        assert!(info.has_audio);
        assert!((88..=92).contains(&frames), "{frames}");

        // 0-1 s, then a 1 s gap (black, silent), then 2-3 s.
        let seg = |a, b| Seg { path: Some(src.clone()), src_in: a, src_out: b, ..Seg::default() };
        let gap = Seg { path: None, src_in: 0, src_out: SEC, ..Seg::default() };
        let track = vec![seg(0, SEC), gap, seg(2 * SEC, 3 * SEC)];
        let program = Program { video: track.clone(), audio: vec![track] };
        let out = dir.join("export.mp4");
        let progress = AtomicI64::new(0);
        let report = export(&program, &out, 8_000_000, None, &progress).unwrap();
        println!("export: {report}");

        let (info, frames, _) = count_video_frames(&out);
        println!("export: {info:?}, {frames} frames");
        assert!(info.has_audio);
        assert!((88..=92).contains(&frames), "{frames}");
        assert!((info.duration - 3 * SEC).abs() < SEC / 10, "{}", info.duration);

        // A composition (solid red over the clip) and a grade (gain 0.5) come out in the render.
        let mut c = Comp::new();
        let red = c.add(Op::Background { color: [1.0, 0.0, 0.0, 1.0] }, [0.0, 0.0]);
        c.connect(red, c.output().unwrap(), 0);
        let grade = Grade { gain: [0.0, 0.0, 0.0, -0.5], ..Grade::default() };
        let looked = Seg { comp: Some(Arc::new(c)), grade: Some(Arc::new(grade)), ..seg(0, SEC / 2) };
        let program = Program { video: vec![looked], audio: vec![] };
        let out = dir.join("export-look.mp4");
        export(&program, &out, 8_000_000, None, &progress).unwrap();
        let mut d = Decoder::open(&out, None, VideoOut::Rgb { max_width: 640 }, false).unwrap();
        let s = d.read(VIDEO).unwrap().unwrap();
        let rgba = d.to_rgba(&s).unwrap();
        let mid = (d.height as usize / 2 * d.width as usize + d.width as usize / 2) * 4;
        let px = &rgba[mid..mid + 3];
        assert!((110..=145).contains(&px[0]) && px[1] < 20 && px[2] < 20, "half-bright red, got {px:?}");

        // An exact colour comes back exactly, and the file says it's BT.709 so other players agree.
        let mut c = Comp::new();
        let bg = c.add(Op::Background { color: [200.0 / 255.0, 60.0 / 255.0, 120.0 / 255.0, 1.0] }, [0.0, 0.0]);
        c.connect(bg, c.output().unwrap(), 0);
        let program = Program { video: vec![Seg { comp: Some(Arc::new(c)), ..seg(0, SEC / 2) }], audio: vec![] };
        let out = dir.join("export-colour.mp4");
        export(&program, &out, 8_000_000, None, &progress).unwrap();
        let mut d = Decoder::open(&out, None, VideoOut::Rgb { max_width: 640 }, false).unwrap();
        let s = d.read(VIDEO).unwrap().unwrap();
        let rgba = d.to_rgba(&s).unwrap();
        let px = &rgba[mid..mid + 3];
        assert!(px.iter().zip([200u8, 60, 120]).all(|(a, b)| a.abs_diff(b) <= 3), "exported colour {px:?}");
        // A BT.2020 10-bit clip (how Apple and Samsung Log are stored), no look: decoded on the GPU, converted
        // with the BT.2020 matrix, written as BT.709 YUV — the same RGB comes out.
        if crate::ff::tool("ffmpeg").is_some() {
            let src = crate::ff::tests::make("export-2020.mov", &["-f", "lavfi", "-i", "color=c=0xC83C78:size=1280x720:duration=1", "-vf", "scale=out_color_matrix=bt2020:out_range=tv", "-c:v", "libx265", "-tag:v", "hvc1", "-pix_fmt", "yuv420p10le", "-colorspace", "bt2020nc", "-color_primaries", "bt2020", "-color_trc", "bt709"]).unwrap();
            let program = Program { video: vec![Seg { path: Some(src.clone()), src_in: 0, src_out: SEC / 2, ..Seg::default() }], audio: vec![] };
            let out = dir.join("export-2020.mp4");
            export(&program, &out, 8_000_000, None, &progress).unwrap();
            let rgb_of = |p: &std::path::Path| {
                let mut d = Decoder::open(p, None, VideoOut::Rgb { max_width: 640 }, false).unwrap();
                let s = d.read(VIDEO).unwrap().unwrap();
                let rgba = d.to_rgba(&s).unwrap();
                let mid = (d.height as usize / 2 * d.width as usize + d.width as usize / 2) * 4;
                [rgba[mid], rgba[mid + 1], rgba[mid + 2]]
            };
            let (a, b) = (rgb_of(&src), rgb_of(&out));
            assert!(a.iter().zip(b).all(|(x, y)| x.abs_diff(y) <= 3), "BT.2020 source {a:?}, export {b:?}");
        }
        // A vertical 25 fps timeline: the 30 fps landscape clip is letterboxed (black above and below,
        // picture in the middle) and conformed to 25 frames a second.
        let program = Program { video: vec![seg(0, SEC)], audio: vec![] };
        let vout = dir.join("export-vertical.mp4");
        export(&program, &vout, 8_000_000, Some(Format { width: 720, height: 1280, fps: (25, 1) }), &progress).unwrap();
        let (info, frames, _) = count_video_frames(&vout);
        assert_eq!((info.width, info.height, info.fps), (720, 1280, (25, 1)));
        assert!((24..=26).contains(&frames), "{frames} frames at 25 fps");
        let mut d = Decoder::open(&vout, None, VideoOut::Rgb { max_width: 720 }, false).unwrap();
        let s = d.read(VIDEO).unwrap().unwrap();
        let rgba = d.to_rgba(&s).unwrap();
        let row = |y: usize| &rgba[(y * d.width as usize + d.width as usize / 2) * 4..][..3];
        assert!(row(100).iter().all(|&v| v < 24), "black bar at the top: {:?}", row(100));
        assert!(row(d.height as usize / 2).iter().any(|&v| v > 40), "picture in the middle");
        if crate::ff::tool("ffprobe").is_some() {
            let tags = crate::ff::command("ffprobe").unwrap().args(["-v", "error", "-select_streams", "v:0", "-show_entries", "stream=color_space,color_primaries,color_transfer,color_range", "-of", "csv=p=0"]).arg(&out).output().unwrap().stdout;
            assert_eq!(String::from_utf8_lossy(&tags).trim(), "tv,bt709,bt709,bt709", "colour tags");
        }
    }

    /// `cargo test --release render_speed -- --ignored --nocapture`: frames a second for the usual kinds of timeline.
    #[test]
    #[ignore]
    fn render_speed() {
        use crate::comp::{Comp, Op};
        use crate::player::{Layer, Stack};
        use std::sync::Arc;
        let make = |name: &str, size: &str| crate::ff::tests::make(name, &["-f", "lavfi", "-i", &format!("testsrc2=size={size}:rate=30:duration=8"), "-f", "lavfi", "-i", "sine=duration=8", "-c:v", "libx264", "-preset", "veryfast", "-b:v", "20M", "-pix_fmt", "yuv420p"]).unwrap();
        let (hd, uhd) = (make("speed-hd.mp4", "1920x1080"), make("speed-4k.mp4", "3840x2160"));
        let clip = |p: &std::path::Path| Seg { path: Some(p.into()), src_out: 8 * SEC, ..Seg::default() };
        let grade = Arc::new(crate::grade::Grade { saturation: 1.3, contrast: 1.2, ..Default::default() });
        let mut blur = Comp::new();
        blur.add_effect(Op::Fx(crate::fx::Fx::named("Film Damage")));
        let title = |p: &std::path::Path, size| {
            let mut c = Comp::new();
            let (id, out) = (c.add(Op::Text(Default::default()), [0.0; 2]), c.output().unwrap());
            c.connect(id, out, 0);
            let t = Seg { path: Some(crate::decode::GENERATOR.into()), src_out: 8 * SEC, comp: Some(Arc::new(c)), ..Seg::default() };
            Seg { src_out: 8 * SEC, stack: Some(Arc::new(Stack { size, fps: crate::monitor::Fps(30, 1), phase: 0, layers: [clip(p), t].map(|seg| Layer { seg, ..Default::default() }).into() })), ..Seg::default() }
        };
        let hd_format = Format { width: 1920, height: 1080, fps: (30, 1) };
        for (name, seg, format) in [
            ("1080p plain", clip(&hd), None),
            ("1080p graded", Seg { grade: Some(grade.clone()), ..clip(&hd) }, None),
            ("1080p with an effect", Seg { comp: Some(Arc::new(blur)), ..clip(&hd) }, None),
            ("1080p with a title", title(&hd, (1920, 1080)), Some(hd_format)),
            ("4K plain", clip(&uhd), None),
            ("4K down to 1080p", clip(&uhd), Some(hd_format)),
            ("4K graded", Seg { grade: Some(grade), ..clip(&uhd) }, None),
            ("4K with a title", title(&uhd, (3840, 2160)), Some(Format { width: 3840, height: 2160, fps: (30, 1) })),
        ] {
            // Slow ones on a shorter piece: the rate is what counts.
            let p = Program { video: vec![seg], audio: vec![vec![clip(&hd)]] }.range(0, if name.contains("plain") { 6 * SEC } else { 2 * SEC });
            let t = std::time::Instant::now();
            export(&p, &std::env::temp_dir().join("rustcut-test").join("speed.mp4"), 20_000_000, format, &AtomicI64::new(0)).unwrap();
            println!("{name:24} {:6.0} fps", p.duration() as f64 / SEC as f64 * 30.0 / t.elapsed().as_secs_f64());
        }
    }

    /// Every setting offered makes a file that really has it, with the right frames, colours and sound.
    /// Pictures in a folder: as many as there are frames, in order, in the right colours; nothing is overwritten or left over.
    #[test]
    fn image_sequences_come_out_whole() {
        let Some(src) = crate::ff::tests::make("pictures.mp4", &["-f", "lavfi", "-i", "color=red:s=640x360:r=30:d=1,format=yuv420p[a];color=blue:s=640x360:r=30:d=1,format=yuv420p[b];[a][b]concat,scale=out_color_matrix=bt709:out_range=tv", "-c:v", "libx264", "-bf", "0", "-colorspace", "bt709", "-color_range", "tv"]) else {
            return eprintln!("FFmpeg not installed: skipped");
        };
        let p = Program { video: vec![Seg { path: Some(src), src_out: 2 * SEC, ..Seg::default() }], audio: Vec::new() };
        let dir = std::env::temp_dir().join("rustcut-test").join("pictures 100% v1.2");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let run = |out: &Path, s: &Settings, stop: bool| super::export(&p, out, s, &AtomicI64::new(0), &AtomicBool::new(stop));
        for (profile, ext) in [(0, "png"), (1, "tif"), (2, "jpg")] {
            let s = Settings { codec: Codec::Images, profile, ..Default::default() };
            let out = dir.join(format!("{ext} 50% v2.1"));
            run(&out, &s, false).unwrap_or_else(|e| panic!("{ext}: {}", e.message()));
            assert_eq!(std::fs::read_dir(&out).unwrap().count(), 60, "{ext}");
            for (n, want) in [(1, [254, 0, 0]), (30, [254, 0, 0]), (31, [0, 0, 255]), (60, [0, 0, 255])] {
                let file = out.join(format!("{ext} 50% v2.1_{n:06}.{ext}"));
                let mut d = crate::decode::Decoder::open(&file, None, crate::decode::VideoOut::Rgb { max_width: 640 }, false).unwrap();
                let s = d.read(crate::decode::VIDEO).unwrap().unwrap();
                let f = d.to_rgba(&s).unwrap();
                let px = &f[(180 * 640 + 320) * 4..][..3];
                assert!((d.width, d.height) == (640, 360) && px.iter().zip(want).all(|(a, b)| (*a as i32 - b).abs() <= 3), "{ext} {n}: {px:?}");
            }
            assert!(run(&out, &s, false).is_err() && out.exists());
        }
        // One left behind by a crash is in nobody's way.
        std::fs::create_dir(dir.join("again.part")).unwrap();
        run(&dir.join("again"), &Settings { codec: Codec::Images, ..Default::default() }, false).unwrap();
        assert!(dir.join("again.part").exists() && !dir.join("again.part2").exists());
        assert!(run(&dir.join("stopped"), &Settings { codec: Codec::Images, ..Default::default() }, true).is_err());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 5);
    }

    #[test]
    fn every_render_setting_works() {
        // Red for a second, then blue: order, count and colour all show.
        let Some(src) = crate::ff::tests::make("settings.mp4", &["-f", "lavfi", "-i", "color=red:s=640x360:r=30:d=1,format=yuv420p[a];color=blue:s=640x360:r=30:d=1,format=yuv420p[b];[a][b]concat,scale=out_color_matrix=bt709:out_range=tv", "-f", "lavfi", "-i", "sine=duration=2", "-c:v", "libx264", "-colorspace", "bt709", "-color_range", "tv"]) else {
            return eprintln!("FFmpeg not installed: skipped");
        };
        let seg = Seg { path: Some(src), src_out: 2 * SEC, ..Seg::default() };
        let p = Program { video: vec![seg.clone()], audio: vec![vec![seg]] };
        let probe = |f: &Path, args: &[&str]| {
            let o = ff::command("ffprobe").unwrap().args(["-v", "error"]).args(args).args(["-of", "csv=p=0"]).arg(f).output().unwrap();
            String::from_utf8_lossy(&o.stdout).trim().replace('\r', "")
        };
        let d = Settings { bitrate: 3_000_000, ..Default::default() };
        let small = Some(Format { width: 320, height: 240, fps: (24, 1) });
        use {Codec::*, Container::*};
        let cases = [
            ("plain", d.clone(), "h264", "aac"),
            ("h265", Settings { codec: H265, rate: Rate::Constant, effort: Effort::Fast, ..d.clone() }, "hevc", "aac"),
            ("av1", Settings { codec: Av1, ..d.clone() }, "av1", "aac"),
            ("quality", Settings { rate: Rate::Quality, quality: 60, effort: Effort::Best, profile: 77, key_secs: 0.5, ..d.clone() }, "h264", "aac"),
            ("baseline", Settings { profile: 66, sound: Sound::None, ..d.clone() }, "h264", ""),
            ("mkv", Settings { container: Mkv, sound: Sound::Flac, ..d.clone() }, "h264", "flac"),
            ("mov", Settings { container: Mov, sound: Sound::Pcm, codec: H265, ..d.clone() }, "hevc", "pcm_s16le"),
            ("mp3", Settings { sound: Sound::Mp3, sound_kbps: 320, ..d.clone() }, "h264", "mp3"),
            ("x264", Settings { software: true, key_secs: 0.5, format: small, ..d.clone() }, "h264", "aac"),
            ("x265", Settings { software: true, codec: H265, rate: Rate::Quality, effort: Effort::Fast, ..d.clone() }, "hevc", "aac"),
            ("svtav1", Settings { software: true, codec: Av1, rate: Rate::Quality, effort: Effort::Fast, ..d.clone() }, "av1", "aac"),
            ("prores", Settings { codec: ProRes, container: Mov, profile: 3, sound: Sound::Pcm, ..d.clone() }, "prores", "pcm_s16le"),
            ("dnxhr", Settings { codec: DnxHr, container: Mov, profile: 2, sound: Sound::Pcm, ..d.clone() }, "dnxhd", "pcm_s16le"),
            ("wav", Settings { codec: SoundOnly, sound: Sound::Pcm, ..d.clone() }, "", "pcm_s16le"),
            ("m4a", Settings { codec: SoundOnly, sound_kbps: 256, ..d.clone() }, "", "aac"),
            ("mp3 only", Settings { codec: SoundOnly, sound: Sound::Mp3, ..d.clone() }, "", "mp3"),
        ];
        for (name, s, video, sound) in cases {
            let mut fixed = s.clone();
            fixed.fix();
            assert_eq!(fixed, s, "{name}");
            let out = std::env::temp_dir().join("rustcut-test").join(format!("set-{name}.{}", s.ext()));
            let t = std::time::Instant::now();
            let how = super::export(&p, &out, &s, &AtomicI64::new(0), &AtomicBool::new(false));
            let how = match how {
                Err(e) if name == "av1" => {
                    eprintln!("no AV1 encoder here: {}", e.message());
                    continue;
                }
                r => r.unwrap_or_else(|e| panic!("{name}: {}", e.message())),
            };
            println!("{name:9} {:5.2} s  {how}", t.elapsed().as_secs_f32());
            assert_eq!(probe(&out, &["-select_streams", "a", "-show_entries", "stream=codec_name"]), sound, "{name} sound");
            if !sound.is_empty() {
                let secs: f64 = probe(&out, &["-select_streams", "a", "-show_entries", "format=duration"]).parse().unwrap();
                assert!((secs - 2.0).abs() < 0.08, "{name}: {secs} s");
            }
            assert_eq!(probe(&out, &["-select_streams", "v", "-show_entries", "stream=codec_name"]), video, "{name} picture");
            if video.is_empty() {
                continue;
            }
            let (w, h, n) = s.format.map_or((640, 360, 60), |f| (f.width, f.height, 48));
            assert_eq!(probe(&out, &["-select_streams", "v", "-count_frames", "-show_entries", "stream=width,height,nb_read_frames"]), format!("{w},{h},{n}"), "{name}");
            if s.profile > 0 && s.codec == H264 {
                let got = probe(&out, &["-select_streams", "v", "-show_entries", "stream=profile"]);
                assert!(got.contains(if s.profile == 66 { "Baseline" } else { "Main" }), "{name}: {got}");
            }
            if s.key_secs > 0.0 {
                let keys = probe(&out, &["-select_streams", "v", "-skip_frame", "nokey", "-show_entries", "frame=pts_time"]).lines().count();
                assert!((4..=6).contains(&keys), "{name}: {keys} key frames in 2 s");
            }
            // The middle pixel of the first and last frames, by the file's own tags.
            let px = ff::command("ffmpeg").unwrap().args(["-v", "error", "-i"]).arg(&out)
                .args(["-vf", &format!("select=eq(n\\,0)+eq(n\\,{}),crop=2:2,scale=in_color_matrix=bt709:in_range=tv,format=rgb24", n - 1), "-fps_mode", "passthrough", "-f", "rawvideo", "-"]).output().unwrap().stdout;
            let (a, b) = (&px[..3], &px[px.len() - 3..]);
            assert!(a[0] > 240 && a[1] < 14 && a[2] < 14 && b[2] > 240 && b[0] < 14 && b[1] < 14, "{name}: {a:?} {b:?}");
        }
    }

    /// Unchanged clips go from decoder to encoder without passing through RGB; the colours must still be the file's own.
    #[test]
    fn plain_clips_keep_their_colours() {
        let red = |f: &Path, matrix: &str, range: &str| {
            let vf = format!("select=eq(n\\,5),crop=2:2,scale=in_color_matrix={matrix}:in_range={range},format=rgb24");
            let px = ff::command("ffmpeg").unwrap().args(["-v", "error", "-i"]).arg(f).args(["-vf", &vf, "-frames:v", "1", "-f", "rawvideo", "-"]).output().unwrap().stdout;
            [px[0], px[1], px[2]]
        };
        let mut bad = Vec::new();
        for (name, size, matrix, range, tags) in [
            ("sd-matrix", "640x360", "bt709", "tv", &["-colorspace", "bt709"][..]),
            ("sd-all", "640x360", "bt709", "tv", &["-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "bt709"]),
            ("sd-601", "640x360", "bt601", "tv", &["-colorspace", "smpte170m"]),
            ("sd-601-all", "640x360", "bt601", "tv", &["-colorspace", "smpte170m", "-color_primaries", "smpte170m", "-color_trc", "smpte170m"]),
            ("hd-none", "1280x720", "bt709", "tv", &[]),
            ("hd-matrix", "1280x720", "bt709", "tv", &["-colorspace", "bt709"]),
            ("hd-all", "1920x1080", "bt709", "tv", &["-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "bt709"]),
            ("hd-601", "1280x720", "bt601", "tv", &["-colorspace", "smpte170m"]),
            ("hd-srgb", "1280x720", "bt709", "tv", &["-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "iec61966-2-1"]),
            ("hd-full", "1280x720", "bt709", "pc", &["-colorspace", "bt709", "-color_range", "pc"]),
        ] {
            let vf = format!("scale=out_color_matrix={matrix}:out_range={range},format=yuv420p");
            let input = format!("color=0xC83C28:s={size}:r=30:d=0.5,format=rgb24");
            let args: Vec<&str> = [&["-f", "lavfi", "-i"][..], &[&input, "-vf", &vf, "-c:v", "libx264", "-qp", "4"], tags].concat();
            let Some(src) = crate::ff::tests::make(&format!("tag-{name}.mp4"), &args) else { return };
            let p = Program { video: vec![Seg { path: Some(src.clone()), src_out: SEC / 2, ..Seg::default() }], audio: vec![] };
            let out = src.with_file_name(format!("tag-{name}-out.mp4"));
            super::export(&p, &out, &Settings { sound: Sound::None, ..Default::default() }, &AtomicI64::new(0), &AtomicBool::new(false)).unwrap();
            let (a, b) = (red(&src, matrix, range), red(&out, "bt709", "tv"));
            println!("{name:11} {a:?} -> {b:?}");
            if (0..3).any(|i| a[i].abs_diff(b[i]) > 3) {
                bad.push((name, a, b));
            }
        }
        assert!(bad.is_empty(), "{bad:?}");
    }

    /// An encoder that refused a setting would quietly use its own: file sizes tell.
    #[test]
    fn quality_and_bitrate_take_effect_and_stopping_cleans_up() {
        let Some(src) = crate::ff::tests::make("busy.mp4", &["-f", "lavfi", "-i", "testsrc2=size=1280x720:rate=30:duration=2,noise=alls=40:allf=t", "-c:v", "libx264", "-preset", "ultrafast", "-b:v", "60M", "-pix_fmt", "yuv420p"]) else { return };
        let p = Program { video: vec![Seg { path: Some(src.clone()), src_out: 2 * SEC, ..Seg::default() }], audio: vec![] };
        let size = |s: Settings, name: &str| {
            let out = src.with_file_name(format!("busy-{name}.{}", s.ext()));
            super::export(&p, &out, &s, &AtomicI64::new(0), &AtomicBool::new(false)).map(|_| std::fs::metadata(&out).unwrap().len() as f64).ok()
        };
        for (codec, software) in [(Codec::H264, false), (Codec::H265, false), (Codec::Av1, false), (Codec::H264, true), (Codec::H265, true), (Codec::Av1, true)] {
            let s = Settings { codec, software, sound: Sound::None, effort: Effort::Fast, ..Default::default() };
            let name = format!("{codec:?}-{software}");
            let quality = |quality| size(Settings { rate: Rate::Quality, quality, ..s.clone() }, &name);
            let (Some(low), Some(high)) = (quality(20), quality(90)) else {
                assert_eq!(codec, Codec::Av1, "{name}");
                continue;
            };
            let mbps = |rate, bitrate| size(Settings { rate, bitrate, ..s.clone() }, &name).unwrap() * 8.0 / 2e6;
            let (v, c) = (mbps(Rate::Variable, 6_000_000), mbps(Rate::Constant, 12_000_000));
            println!("{name:12} quality 20: {:5.2} MB, 90: {:5.2} MB; 6 Mb/s: {v:4.1}, 12 constant: {c:4.1}", low / 1e6, high / 1e6);
            assert!(high > low * 1.8, "{name}: quality");
            if !s.can_hold_rate() {
                continue; // it needs a longer clip to settle on a rate
            }
            assert!((3.0..10.0).contains(&v) && (8.0..17.0).contains(&c), "{name}: {v} {c}");
        }
        let dir = src.with_file_name("stopped");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for s in [Settings::default(), Settings { software: true, ..Default::default() }, Settings { container: Container::Mkv, ..Default::default() }] {
            assert!(super::export(&p, &dir.join("x.out"), &s, &AtomicI64::new(0), &AtomicBool::new(true)).is_err());
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0, "nothing left behind");
        }
    }

    #[test]
    fn missing_sound_and_too_high_a_bitrate_are_noticed() {
        let out = std::env::temp_dir().join("rustcut-test").join("silent.wav");
        let _ = std::fs::remove_file(&out);
        let p = Program { video: vec![], audio: vec![vec![Seg { path: Some("no-such.wav".into()), src_out: SEC, ..Seg::default() }]] };
        let s = Settings { codec: Codec::SoundOnly, sound: Sound::Pcm, ..Default::default() };
        let e = super::export(&p, &out, &s, &AtomicI64::new(0), &AtomicBool::new(false)).unwrap_err();
        assert!(e.message().contains("no-such.wav") && !out.exists(), "{e}");
        for (codec, software, most) in [(Codec::Av1, true, 100), (Codec::Av1, false, 800), (Codec::H265, true, 800)] {
            let mut s = Settings { codec, software, bitrate: 2_000_000_000, ..Default::default() };
            s.fix();
            assert_eq!(s.bitrate, most * 1_000_000);
        }
    }

    /// Sound that goes on after the last picture is all there, with the picture held or black.
    #[test]
    fn sound_outlasting_the_picture_is_kept() {
        let dir = std::env::temp_dir().join("rustcut-test");
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("outlasted.mp4");
        make_clip(&src, 3);
        let seg = |secs: i64| Seg { path: Some(src.clone()), src_in: 0, src_out: secs * SEC, ..Seg::default() };
        let out = dir.join("outlasting.mp4");
        export(&Program { video: vec![seg(1)], audio: vec![vec![seg(3)]] }, &out, 4_000_000, None, &AtomicI64::new(0)).unwrap();
        let (info, frames, _) = count_video_frames(&out);
        assert!((info.duration - 3 * SEC).abs() < SEC / 10 && (89..=91).contains(&frames), "{} {frames}", info.duration);
    }
}
