//! One decoder for every kind of file. Media Foundation goes first (GPU decode, the fast path), photos go
//! through Windows Imaging Component (JPEG, PNG, TIFF, HEIC, AVIF, camera RAW, JPEG XR ...), and FFmpeg
//! takes the rest (ProRes, DNxHR, AV1/HEVC without the Windows extensions, Ogg/Opus, AIFF, GIF, EXR, DPX, PSD ...).

use std::cell::RefCell;
use std::path::Path;
use std::sync::Arc;

use windows::Win32::Foundation::{E_FAIL, GENERIC_READ, GENERIC_WRITE};
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::Media::MediaFoundation::IMFSample;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::core::{Error, HSTRING, Result};

pub use crate::mf::{AUDIO, Info, VIDEO, VideoOut};
use crate::audio::{Decoders, Source, mix};
use crate::comp::Img;
use crate::ff::{self, Pixels, STILL_LEN};
use crate::mf::{self, Gpu, RATE};
use crate::nest::{self, Nest};
use crate::player::{self, Reels};
use crate::timeline::SEC;

pub const VIDEO_EXTS: &[&str] = &[
    "mp4", "mov", "qt", "m4v", "mkv", "avi", "wmv", "asf", "mts", "m2ts", "ts", "m2t", "mpg", "mpeg", "m2v", "vob", "mxf", "webm", "3gp", "3g2",
    "flv", "f4v", "ogv", "dv", "y4m", "ivf", "obu", "h264", "264", "hevc", "h265", "265", "av1", "rm", "rmvb", "nut", "divx", "apng",
];
pub const AUDIO_EXTS: &[&str] = &[
    "wav", "wave", "bwf", "rf64", "w64", "mp3", "mp2", "mpa", "m4a", "m4b", "aac", "adts", "flac", "alac", "ogg", "oga", "opus", "spx", "weba",
    "wma", "aif", "aiff", "aifc", "caf", "au", "snd", "ac3", "eac3", "ec3", "dts", "thd", "mlp", "truehd", "ape", "wv", "tta", "mka", "amr",
    "awb", "gsm", "dsf", "dff", "voc", "mpc", "ra", "tak", "ofr", "shn", "mod", "xm", "it", "s3m",
];
pub const IMAGE_EXTS: &[&str] = &[
    "png", "jpg", "jpeg", "jpe", "jfif", "bmp", "dib", "gif", "tif", "tiff", "webp", "heic", "heif", "hif", "avif", "jxl", "jp2", "j2k", "jpx",
    "jxr", "wdp", "hdp", "exr", "hdr", "pic", "dpx", "cin", "tga", "targa", "psd", "ico", "cur", "dds", "pbm", "pgm", "ppm", "pnm", "pam",
    "pfm", "qoi", "sgi", "rgb", "bw", "ras", "sun", "xbm", "xwd", "pcx", "dng", "cr2", "cr3", "crw", "nef", "nrw", "arw", "srf", "sr2", "orf",
    "rw2", "raf", "pef", "srw", "rwl", "3fr", "erf", "kdc", "mef", "mos", "mrw", "x3f", "iiq",
];

/// The path of the pool's hidden item behind titles, generators and adjustment clips: a clear picture that
/// their compositions draw on.
pub const GENERATOR: &str = "generator:";

pub fn is_generator(p: &Path) -> bool {
    p == Path::new(GENERATOR)
}

/// Made here: there's no file on disk (titles, generators, compound clips).
pub fn is_made(p: &Path) -> bool {
    is_generator(p) || nest::id(p).is_some()
}

pub fn generator_info() -> Info {
    Info { width: 1920, height: 1080, fps: (30, 1), duration: STILL_LEN, has_audio: false, still: true }
}

fn ext(p: &Path) -> String {
    p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()
}

/// Files the app imports: anything with a known picture, sound or photo extension.
pub fn is_media(p: &Path) -> bool {
    let e = ext(p);
    [VIDEO_EXTS, AUDIO_EXTS, IMAGE_EXTS].iter().any(|l| l.contains(&e.as_str()))
}

/// By its name: a moving picture.
pub fn is_video(p: &Path) -> bool {
    VIDEO_EXTS.contains(&ext(p).as_str())
}

fn fail(msg: impl std::fmt::Display) -> Error {
    Error::new(E_FAIL, msg.to_string())
}

/// shortcut: transparency is dropped (pictures composite over black); keep alpha once nodes want it.
fn opaque(mut rgba: Vec<u8>) -> Vec<u8> {
    rgba.iter_mut().skip(3).step_by(4).for_each(|a| *a = 255);
    rgba
}

#[derive(Clone)]
enum Data {
    Mf(IMFSample),
    /// RGBA, NV12 or s16 PCM, as the decoder was asked for.
    Bytes(Arc<Vec<u8>>),
    /// A picture of a compound clip at this time: only made when it's asked for, as jumps read through many.
    Later(i64),
}

#[derive(Clone)]
pub struct Sample {
    data: Data,
    pub time: i64,
    pub duration: i64,
}

impl Sample {
    /// As a Media Foundation sample, for the encoder.
    pub fn to_mf(&self) -> Result<IMFSample> {
        match &self.data {
            Data::Mf(s) => Ok(s.clone()),
            Data::Bytes(b) => mf::sample_from_bytes(b),
            Data::Later(_) => Err(fail("compound clips are made as RGB")),
        }
    }

    /// Interleaved s16 stereo PCM of an audio sample.
    pub fn pcm(&self) -> Result<Vec<u8>> {
        match &self.data {
            Data::Mf(s) => mf::pcm_bytes(s),
            Data::Bytes(b) => Ok(b.to_vec()),
            Data::Later(_) => Err(fail("a picture has no sound")),
        }
    }
}

enum Inner {
    Mf(mf::Decoder),
    Ff { video: Option<ff::Reader>, audio: Option<ff::Reader>, codec: String, px: Pixels },
    /// One picture, handed out once per frame (30 fps) for as long as it's asked for.
    Still { frame: Arc<Vec<u8>>, next: i64, how: &'static str },
    /// A timeline: its next frame, and its next sample.
    Nest { nest: Arc<Nest>, reels: RefCell<Reels>, next: i64, sound: Vec<Source>, decoders: Vec<Decoders>, pcm: i64 },
}

pub struct Decoder {
    inner: Inner,
    pub info: Info,
    /// Output frame size (0 when there's no picture).
    pub width: u32,
    pub height: u32,
    /// True when sound is being decoded to project PCM.
    pub audio: bool,
}

impl Decoder {
    pub fn open(path: &Path, gpu: Option<&Gpu>, out: VideoOut, audio: bool) -> Result<Self> {
        if is_generator(path) {
            let info = generator_info();
            let (w, h, frame) = match out {
                VideoOut::Nv12 { width: w, height: h } => (w, h, Img::new(w as usize, h as usize).to_nv12(w as usize, h as usize)),
                _ => out.size(info.width, info.height).map_or((0, 0, Vec::new()), |(w, h)| (w, h, vec![0; (w * h * 4) as usize])),
            };
            return Ok(Self::still(info, w, h, frame, "generated"));
        }
        if nest::id(path).is_some() {
            let nest = nest::get(path).ok_or_else(|| fail("the timeline of this compound clip is missing"))?;
            let info = nest.info.clone();
            let (width, height) = match out {
                VideoOut::Nv12 { .. } => return Err(fail("compound clips are made as RGB")),
                _ => out.size(info.width, info.height).filter(|_| info.has_video()).unwrap_or_default(),
            };
            let reels = RefCell::new(Reels::new(gpu.cloned(), width.max(16)));
            let mut d = Self { audio: audio && info.has_audio, info, width, height, inner: Inner::Nest { nest, reels, next: 0, sound: Vec::new(), decoders: Vec::new(), pcm: 0 } };
            d.seek(0)?;
            return Ok(d);
        }
        let e = ext(path);
        let image = IMAGE_EXTS.contains(&e.as_str()) && e != "gif";
        let mut why = String::new();
        if image {
            match wic_load(path, out) {
                Ok((info, w, h, frame)) => return Ok(Self::still(info, w, h, frame, "Windows Imaging")),
                Err(err) => why = err.message(),
            }
        } else if e != "gif" {
            match mf::Decoder::open(path, gpu, out, audio) {
                // Sound Media Foundation can't turn into PCM (Opus in MKV, say) goes to FFmpeg instead.
                Ok(d) if !(audio && d.info.has_audio && !d.audio) => {
                    let (info, width, height, audio) = (d.info.clone(), d.width, d.height, d.audio);
                    return Ok(Self { inner: Inner::Mf(d), info, width, height, audio });
                }
                Ok(_) => why = "Windows can't decode its sound".into(),
                Err(err) => why = err.message(),
            }
        }
        let p = ff::probe(path).map_err(|err| fail(if why.is_empty() { err.to_string() } else { format!("{err} (Windows: {why})") }))?;
        if p.info.duration <= 0 {
            return Err(fail("the file doesn't say how long it is. Saving it as an MP4 or MKV in another program first helps"));
        }
        let (w, h, px) = match out {
            _ if p.info.width == 0 => (0, 0, Pixels::Rgba),
            VideoOut::Nv12 { width, height } => (width, height, Pixels::Nv12),
            _ => out.size(p.info.width, p.info.height).map_or((0, 0, Pixels::Rgba), |(w, h)| (w, h, Pixels::Rgba)),
        };
        if p.still {
            let frame = ff::still(path, w.max(2), h.max(2), px, p.matrix).map_err(fail)?;
            let frame = if px == Pixels::Rgba { opaque(frame) } else { frame };
            return Ok(Self::still(p.info, w, h, frame, "FFmpeg"));
        }
        let video = (w > 0).then(|| ff::Reader::video(path, w, h, px, p.info.fps, p.matrix));
        let sound = (audio && p.info.has_audio).then(|| ff::Reader::audio(path));
        let has_sound = sound.is_some();
        Ok(Self { inner: Inner::Ff { video, audio: sound, codec: p.codec, px }, info: p.info, width: w, height: h, audio: has_sound })
    }

    fn still(info: Info, width: u32, height: u32, frame: Vec<u8>, how: &'static str) -> Self {
        Self { inner: Inner::Still { frame: Arc::new(frame), next: 0, how }, info, width, height, audio: false }
    }

    pub fn seek(&mut self, t: i64) -> Result<()> {
        match &mut self.inner {
            Inner::Mf(d) => d.seek(t),
            Inner::Ff { video, audio, .. } => {
                video.iter_mut().chain(audio.iter_mut()).for_each(|r| r.seek(t));
                Ok(())
            }
            Inner::Still { next, .. } => {
                *next = t.max(0) * 30 / SEC;
                Ok(())
            }
            Inner::Nest { nest, next, sound, pcm, .. } => {
                let t = t.max(0);
                (*next, *pcm) = (nest.fps.frame_of(t), t * RATE / SEC);
                *sound = nest.program.audio.iter().filter(|_| self.audio).map(|s| Source::new(s.clone(), t)).collect();
                Ok(())
            }
        }
    }

    /// Next sample of `stream` (VIDEO or AUDIO), None at the end or when there's no such stream.
    pub fn read(&mut self, stream: u32) -> Result<Option<Sample>> {
        match &mut self.inner {
            Inner::Mf(d) => Ok(d.read(stream)?.map(|s| Sample { data: Data::Mf(s.sample), time: s.time, duration: s.duration })),
            Inner::Ff { video, audio, px, .. } => {
                let rgba = stream == VIDEO && *px == Pixels::Rgba;
                let r = if stream == VIDEO { video } else { audio };
                let Some(r) = r else { return Ok(None) };
                Ok(r.read().map_err(fail)?.map(|(b, time, duration)| Sample { data: Data::Bytes(Arc::new(if rgba { opaque(b) } else { b })), time, duration }))
            }
            Inner::Still { frame, next, .. } => {
                let time = *next * SEC / 30;
                if stream != VIDEO || time >= self.info.duration {
                    return Ok(None);
                }
                *next += 1;
                Ok(Some(Sample { data: Data::Bytes(frame.clone()), time, duration: SEC / 30 }))
            }
            Inner::Nest { nest, next, sound, decoders, pcm, .. } => {
                if stream == VIDEO {
                    let time = nest.fps.time_of(*next);
                    if self.width == 0 || time >= self.info.duration {
                        return Ok(None);
                    }
                    *next += 1;
                    return Ok(Some(Sample { data: Data::Later(time), time, duration: nest.fps.time_of(*next) - time }));
                }
                let n = (self.info.duration * RATE / SEC - *pcm).min(4800);
                if !self.audio || n <= 0 {
                    return Ok(None);
                }
                // Rounded up, so it comes back to the same sample.
                let time = (*pcm * SEC + RATE - 1) / RATE;
                *pcm += n;
                Ok(Some(Sample { data: Data::Bytes(Arc::new(mix(sound, decoders, n as usize))), time, duration: n * SEC / RATE }))
            }
        }
    }

    /// Tightly packed RGBA of a video sample (from an `Rgb` decoder): opaque, but for a compound clip's.
    pub fn to_rgba(&self, s: &Sample) -> Result<Vec<u8>> {
        match (&self.inner, &s.data) {
            (Inner::Mf(d), Data::Mf(m)) => d.to_rgba(m),
            (_, Data::Bytes(b)) => Ok(b.to_vec()),
            (Inner::Nest { nest, reels, .. }, Data::Later(t)) => {
                let img = player::picture(&nest.program, &mut reels.borrow_mut(), *t, (self.info.width, self.info.height), nest.fps, (self.width, self.height));
                Ok(img.map_err(fail)?.to_clear_rgba())
            }
            _ => Err(fail("sample from another decoder")),
        }
    }

    /// True when the sample lives in GPU memory (decoded by DXVA).
    pub fn on_gpu(s: &Sample) -> bool {
        matches!(&s.data, Data::Mf(m) if mf::Decoder::on_gpu(m))
    }

    /// True when frames must go through `to_rgba` (the decoder fixes their colours itself).
    pub fn own_colour(&self) -> bool {
        matches!(&self.inner, Inner::Mf(d) if d.own_colour())
    }

    pub fn pipeline(&self) -> String {
        match &self.inner {
            Inner::Mf(d) => d.pipeline(),
            Inner::Ff { codec, .. } => format!("FFmpeg ({codec})"),
            Inner::Still { how, .. } => format!("{how} (still)"),
            Inner::Nest { .. } => "compound clip".into(),
        }
    }
}

/// Write an opaque RGBA picture as PNG, JPEG or TIFF, by the file's ending. A failed write leaves no file, and an old one as it was.
pub fn save_picture(path: &Path, w: usize, h: usize, rgba: &[u8]) -> Result<()> {
    let kind = match path.extension().map(|e| e.to_string_lossy().to_lowercase()).as_deref() {
        Some("png") => GUID_ContainerFormatPng,
        Some("jpg" | "jpeg") => GUID_ContainerFormatJpeg,
        Some("tif" | "tiff") => GUID_ContainerFormatTiff,
        _ => return Err(Error::new(E_FAIL, "pictures are saved as .png, .jpg or .tif")),
    };
    let bgr: Vec<u8> = rgba.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0]]).collect();
    let part = path.with_extension("part");
    let write = || unsafe {
        let f: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let stream = f.CreateStream()?;
        stream.InitializeFromFilename(&HSTRING::from(part.as_os_str()), GENERIC_WRITE.0)?;
        let enc = f.CreateEncoder(&kind, std::ptr::null())?;
        enc.Initialize(&stream, WICBitmapEncoderNoCache)?;
        let mut frame = None;
        enc.CreateNewFrame(&mut frame, std::ptr::null_mut())?;
        let frame = frame.ok_or_else(|| Error::from(E_FAIL))?;
        frame.Initialize(None)?;
        frame.SetSize(w as u32, h as u32)?;
        let mut format = GUID_WICPixelFormat24bppBGR;
        frame.SetPixelFormat(&mut format)?;
        frame.WritePixels(h as u32, w as u32 * 3, &bgr)?;
        frame.Commit()?;
        enc.Commit()
    };
    let done = write().and_then(|_| std::fs::rename(&part, path).map_err(|e| Error::new(E_FAIL, e.to_string())));
    if done.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    done
}

/// A photo through Windows Imaging Component, turned upright (EXIF orientation) and scaled.
fn wic_load(path: &Path, out: VideoOut) -> Result<(Info, u32, u32, Vec<u8>)> {
    unsafe {
        let f: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let dec = f.CreateDecoderFromFilename(&HSTRING::from(path.as_os_str()), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand)?;
        let frame = dec.GetFrame(0)?;
        let orientation = frame.GetMetadataQueryReader().ok().and_then(|q| {
            ["/app1/ifd/{ushort=274}", "/ifd/{ushort=274}"].iter().find_map(|name| {
                let mut v = PROPVARIANT::default();
                q.GetMetadataByName(&HSTRING::from(*name), &mut v).ok()?;
                u16::try_from(&v).ok()
            })
        });
        let turn = match orientation.unwrap_or(1) {
            2 => WICBitmapTransformFlipHorizontal,
            3 => WICBitmapTransformRotate180,
            4 => WICBitmapTransformFlipVertical,
            5 => WICBitmapTransformOptions(WICBitmapTransformRotate90.0 | WICBitmapTransformFlipHorizontal.0),
            6 => WICBitmapTransformRotate90,
            7 => WICBitmapTransformOptions(WICBitmapTransformRotate270.0 | WICBitmapTransformFlipHorizontal.0),
            8 => WICBitmapTransformRotate270,
            _ => WICBitmapTransformRotate0,
        };
        let rot = f.CreateBitmapFlipRotator()?;
        rot.Initialize(&frame, turn)?;
        let (mut sw, mut sh) = (0, 0);
        rot.GetSize(&mut sw, &mut sh)?;
        let (w, h, nv12) = match out {
            VideoOut::Nv12 { width, height } => (width, height, true),
            _ => out.size(sw, sh).map_or((2, 2, false), |(w, h)| (w, h, false)),
        };
        let scaler = f.CreateBitmapScaler()?;
        scaler.Initialize(&rot, w, h, WICBitmapInterpolationModeFant)?;
        let conv = f.CreateFormatConverter()?;
        conv.Initialize(&scaler, &GUID_WICPixelFormat32bppRGBA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)?;
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        conv.CopyPixels(std::ptr::null(), w * 4, &mut rgba)?;
        let rgba = opaque(rgba);
        let info = Info { width: sw, height: sh, fps: (30, 1), duration: STILL_LEN, has_audio: false, still: true };
        let bytes = if nv12 { Img::from_rgba(&rgba, w as usize, h as usize).to_nv12(w as usize, h as usize) } else { rgba };
        let (w, h) = if matches!(out, VideoOut::Off) { (0, 0) } else { (w, h) };
        Ok((info, w, h, bytes))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ff::tests::make;

    fn first_frame(path: &Path, audio: bool) -> (Decoder, Option<Vec<u8>>) {
        first_frame_on(path, audio, None)
    }

    fn first_frame_on(path: &Path, audio: bool, gpu: Option<&mf::Gpu>) -> (Decoder, Option<Vec<u8>>) {
        mf::init_thread().unwrap();
        let mut d = Decoder::open(path, gpu, VideoOut::Rgb { max_width: 64 }, audio).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        if !audio && d.info.duration > 2 * SEC {
            d.seek(SEC).unwrap_or_else(|e| panic!("{}: {e}", path.display())); // as import does for its thumbnail
        }
        let s = d.read(VIDEO).unwrap();
        let rgba = s.map(|s| d.to_rgba(&s).unwrap());
        (d, rgba)
    }

    /// A solid colour encoded the ways cameras and phones write it comes back as the same RGB.
    #[test]
    fn decoded_colours_are_accurate() {
        let Some(_) = ff::tool("ffmpeg") else { return eprintln!("FFmpeg not installed: skipped") };
        const SRC: [u8; 3] = [200, 60, 120];
        // (file, size, YUV matrix used to encode, range, tag the file?, codec args)
        let cases: [(&str, &str, &str, &str, bool, &[&str]); 17] = [
            ("c709.mov", "1280x720", "bt709", "tv", true, &["-c:v", "libx264", "-pix_fmt", "yuv420p"]),
            ("c709.mp4", "1280x720", "bt709", "tv", true, &["-c:v", "libx265", "-tag:v", "hvc1", "-pix_fmt", "yuv420p"]),
            ("c709p.mov", "1280x720", "bt709", "tv", true, &["-c:v", "prores_ks"]),
            ("c709d.mov", "1280x720", "bt709", "tv", true, &["-c:v", "dnxhd", "-profile:v", "dnxhr_lb", "-pix_fmt", "yuv422p"]),
            ("c709a.mp4", "1280x720", "bt709", "tv", true, &["-c:v", "libsvtav1", "-svtav1-params", "log-level=0", "-pix_fmt", "yuv420p"]),
            ("c709v.webm", "1280x720", "bt709", "tv", true, &["-c:v", "libvpx-vp9", "-pix_fmt", "yuv420p"]),
            // Untagged: HD means BT.709, SD means BT.601 (the usual convention).
            ("u709.mov", "1280x720", "bt709", "tv", false, &["-c:v", "libx264", "-pix_fmt", "yuv420p"]),
            ("u709p.mov", "1280x720", "bt709", "tv", false, &["-c:v", "prores_ks"]),
            ("u601.mov", "640x480", "bt601", "tv", false, &["-c:v", "libx264", "-pix_fmt", "yuv420p"]),
            ("c601.mp4", "640x480", "bt601", "tv", true, &["-c:v", "libx264", "-pix_fmt", "yuv420p"]),
            // Tagged against the size's convention.
            ("s709.mp4", "640x480", "bt709", "tv", true, &["-c:v", "libx264", "-pix_fmt", "yuv420p"]),
            ("h601.mp4", "1280x720", "bt601", "tv", true, &["-c:v", "libx264", "-pix_fmt", "yuv420p"]),
            // H.265 pads this to 856 columns.
            ("p709h.mp4", "854x480", "bt709", "tv", true, &["-c:v", "libx265", "-tag:v", "hvc1", "-pix_fmt", "yuv420p"]),
            // Full range (many Android phones), and BT.2020 10-bit (Apple Log, Samsung Log, HDR).
            ("f709.mp4", "1280x720", "bt709", "pc", true, &["-c:v", "libx264", "-pix_fmt", "yuv420p"]),
            ("f709h.mp4", "1280x720", "bt709", "pc", true, &["-c:v", "libx265", "-tag:v", "hvc1", "-pix_fmt", "yuv420p"]),
            ("c2020.mov", "1920x1080", "bt2020", "tv", true, &["-c:v", "libx265", "-tag:v", "hvc1", "-pix_fmt", "yuv420p10le"]),
            ("c2020p.mov", "1920x1080", "bt2020", "tv", true, &["-c:v", "prores_ks", "-profile:v", "3"]),
        ];
        mf::init_thread().unwrap();
        let gpu = mf::Gpu::new().ok();
        let mut bad = Vec::new();
        for (name, size, matrix, range, tag, codec) in cases {
            let src = format!("color=c=0x{:02X}{:02X}{:02X}:size={size}:duration=1", SRC[0], SRC[1], SRC[2]);
            let enc = format!("scale=out_color_matrix={matrix}:out_range={range}");
            let (space, prim) = match matrix {
                "bt2020" => ("bt2020nc", "bt2020"),
                "bt601" => ("smpte170m", "smpte170m"),
                _ => ("bt709", "bt709"),
            };
            let tags: Vec<&str> = if tag { vec!["-colorspace", space, "-color_primaries", prim, "-color_trc", "bt709", "-color_range", range] } else { vec![] };
            let args = [&["-f", "lavfi", "-i", &src, "-vf", &enc][..], codec, &tags].concat();
            let p = make(name, &args).unwrap();
            // The right answer, worked out by hand from the YUV actually stored in the file.
            let yuv = ff::command("ffmpeg").unwrap().args(["-v", "error", "-i"]).arg(&p).args(["-frames:v", "1", "-vf", "format=yuv444p16le,crop=1:1:100:100", "-f", "rawvideo", "-"]).output().unwrap().stdout;
            let [y, cb, cr] = [0, 2, 4].map(|i| u16::from_le_bytes([yuv[i], yuv[i + 1]]) as f64 / 256.0);
            let (y, cb, cr) = if range == "pc" { (y / 255.0, (cb - 128.0) / 255.0, (cr - 128.0) / 255.0) } else { ((y - 16.0) / 219.0, (cb - 128.0) / 224.0, (cr - 128.0) / 224.0) };
            let (kr, kb) = match matrix {
                "bt2020" => (0.2627, 0.0593),
                "bt601" => (0.299, 0.114),
                _ => (0.2126, 0.0722),
            };
            let (r, b) = (y + 2.0 * (1.0 - kr) * cr, y + 2.0 * (1.0 - kb) * cb);
            let g = (y - kr * r - kb * b) / (1.0 - kr - kb);
            let want = [r, g, b].map(|v| (v * 255.0).round().clamp(0.0, 255.0) as u8);
            // Both ways Windows decodes: software, and on the graphics card (what playback uses).
            for gpu in [None, gpu.as_ref()] {
                let (d, rgba) = first_frame_on(&p, false, gpu);
                let px = rgba.expect("a picture");
                let got = [px[0], px[1], px[2]];
                if got.iter().zip(want).any(|(g, w)| g.abs_diff(w) > 1) {
                    bad.push(format!("{name} ({}, gpu {}): got {got:?}, want {want:?}", d.pipeline(), gpu.is_some()));
                }
            }
        }
        assert!(bad.is_empty(), "{}", bad.join("\n"));
    }

    #[test]
    fn opens_every_kind_of_file() {
        let Some(_) = ff::tool("ffmpeg") else { return eprintln!("FFmpeg not installed: skipped") };
        let red = ["-f", "lavfi", "-i", "color=c=red:size=256x144:duration=1"]; // DNxHR needs at least 256x120
        // Videos in codecs Windows can't decode: one picture track each, through FFmpeg.
        let videos: [(&str, &[&str]); 8] = [
            ("dnxhr.mov", &["-c:v", "dnxhd", "-profile:v", "dnxhr_lb", "-pix_fmt", "yuv422p"]),
            ("prores.mxf", &["-c:v", "prores_ks"]),
            ("anim.gif", &[]),
            ("av1.mp4", &["-c:v", "libsvtav1", "-svtav1-params", "log-level=0", "-pix_fmt", "yuv420p"]),
            ("av1.mkv", &["-c:v", "libaom-av1", "-cpu-used", "8", "-pix_fmt", "yuv420p"]),
            ("hevc.mov", &["-c:v", "libx265", "-tag:v", "hvc1", "-pix_fmt", "yuv420p"]),
            ("h264.mov", &["-c:v", "libx264", "-pix_fmt", "yuv420p"]),
            ("vp9.webm", &["-c:v", "libvpx-vp9", "-pix_fmt", "yuv420p"]),
        ];
        for (name, codec) in videos {
            // AV1/HEVC/H.264/VP9 go through Windows when its codecs are installed, else FFmpeg.
            let p = make(name, &[&red[..], codec].concat()).unwrap();
            let (d, rgba) = first_frame(&p, false);
            let px = rgba.expect("a picture");
            assert!(!d.info.still && d.info.width == 256, "{name}: {}", d.pipeline());
            assert!(px[0] > 200 && px[1] < 40 && px[3] == 255, "{name} is red: {:?}", &px[..4]);
        }
        // Photos: Windows decodes PNG/JPEG/TIFF itself; FFmpeg takes the ones it has no codec for (TGA, DPX, QOI ...).
        for name in ["photo.png", "photo.jpg", "photo.tiff", "photo.tga", "photo.dpx", "photo.qoi"] {
            let p = make(name, &["-f", "lavfi", "-i", "color=c=red:size=96x64", "-frames:v", "1"]).unwrap();
            let (mut d, rgba) = first_frame(&p, false);
            assert!(d.info.still && d.info.duration == STILL_LEN && (d.info.width, d.info.height) == (96, 64), "{name}");
            assert!(rgba.unwrap()[0] > 200, "{name} is red");
            d.seek(10 * SEC).unwrap();
            assert_eq!(d.read(VIDEO).unwrap().unwrap().time, 10 * SEC, "{name}: a still lasts as long as it's asked to");
        }
        // Sound only: Media Foundation for WAV/FLAC/MP3, FFmpeg for the rest. No picture, PCM out.
        for name in ["tone.wav", "tone.flac", "tone.mp3", "tone.m4a", "tone.aiff", "tone.opus", "tone.ogg", "tone.wv", "tone.ac3"] {
            let p = make(name, &["-f", "lavfi", "-i", "sine=frequency=440:duration=3"]).unwrap();
            // Opened for a thumbnail like import does: no picture, no error.
            let (_, rgba) = first_frame(&p, false);
            assert!(rgba.is_none(), "{name}");
            let (mut d, _) = first_frame(&p, true);
            assert!(rgba.is_none() && d.audio && d.info.has_audio && d.info.width == 0, "{name}");
            let pcm: usize = std::iter::from_fn(|| d.read(AUDIO).unwrap()).map(|s| s.pcm().unwrap().len() / 4).sum();
            assert!((pcm as i64 - 3 * crate::mf::RATE).abs() < crate::mf::RATE / 10, "{name}: {pcm} PCM frames for 3 s");
        }
    }

    /// Phones film sideways and note it, and some cameras store pixels that aren't square: both are shown as FFmpeg does.
    #[test]
    fn pictures_are_upright_and_in_shape() {
        let Some(tool) = ff::tool("ffmpeg") else { return eprintln!("FFmpeg not installed: skipped") };
        mf::init_thread().unwrap();
        let gpu = mf::Gpu::new().ok();
        // Red top left, green top right, blue bottom left, grey bottom right.
        let corners = "color=c=red:size=960x540:duration=1[a];color=c=0x00C000:size=960x540:duration=1[b];color=c=blue:size=960x540:duration=1[c];color=c=gray:size=960x540:duration=1[d];[a][b]hstack[t];[c][d]hstack[u];[t][u]vstack";
        let mut bad = Vec::new();
        for codec in ["libx264", "libx265", "prores_ks"] {
            let ext = if codec == "prores_ks" { "mov" } else { "mp4" };
            let mut args = vec!["-f", "lavfi", "-i", corners, "-c:v", codec];
            if ext == "mp4" {
                args.extend(["-pix_fmt", "yuv420p"]);
            }
            if codec == "libx265" {
                args.extend(["-tag:v", "hvc1"]);
            }
            let flat = ff::tests::make(&format!("flat1080-{codec}.{ext}"), &args).unwrap();
            let anamorphic = ff::tests::make(&format!("wide1080-{codec}.{ext}"), &[&args[..], &["-vf", "setsar=4/3"]].concat()).unwrap();
            let mut files = vec![(anamorphic, (2560, 1080))];
            for (turn, size) in [("90", (1080, 1920)), ("180", (1920, 1080)), ("270", (1080, 1920))] {
                files.push((ff::tests::make(&format!("turned{turn}-{codec}.{ext}"), &["-display_rotation", turn, "-i", flat.to_str().unwrap(), "-c", "copy"]).unwrap(), size));
            }
            for (path, size) in files {
                let (w, h) = (size.0 as usize / 8 * 2, size.1 as usize / 8 * 2);
                let out = std::process::Command::new(&tool).args(["-v", "error", "-i"]).arg(&path).args(["-frames:v", "1", "-vf", &format!("scale={w}:{h}"), "-f", "rawvideo", "-pix_fmt", "rgba", "-"]).output().unwrap();
                let want = out.stdout;
                assert_eq!(want.len(), w * h * 4, "{}", path.display());
                for g in [None, gpu.as_ref()] {
                    let mut d = Decoder::open(&path, g, VideoOut::Rgb { max_width: 4096 }, false).unwrap();
                    let s = d.read(VIDEO).unwrap().unwrap();
                    let (px, (dw, dh)) = (d.to_rgba(&s).unwrap(), (d.width as usize, d.height as usize));
                    let info = (d.info.width, d.info.height);
                    let off = [(1, 1), (3, 1), (1, 3), (3, 3)].iter().any(|&(x, y)| {
                        let at = |p: &[u8], w: usize, h: usize| -> [i32; 3] { std::array::from_fn(|c| p[(y * h / 4 * w + x * w / 4) * 4 + c] as i32) };
                        at(&px, dw, dh).iter().zip(at(&want, w, h)).any(|(a, b)| (a - b).abs() > 60) // (which matrix FFmpeg takes isn't what this is about)
                    });
                    if info != size || (dw, dh) != (size.0 as usize, size.1 as usize) || off {
                        let seen = |p: &[u8], w: usize, h: usize| [(1, 1), (3, 1), (1, 3), (3, 3)].map(|(x, y)| p[(y * h / 4 * w + x * w / 4) * 4..][..3].to_vec());
                        bad.push(format!("{} GPU {}: {info:?} {dw}x{dh} shows {:?}, not {:?}", path.file_name().unwrap().display(), g.is_some(), seen(&px, dw, dh), seen(&want, w, h)));
                    }
                }
            }
        }
        assert!(bad.is_empty(), "{}", bad.join("\n"));
    }
}
