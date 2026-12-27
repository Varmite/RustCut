//! Media Foundation wrapper: GPU (DXVA / D3D11) decode and hardware-MFT encode.
//! Every thread that touches this module calls `init_thread` first.

use std::path::Path;
use std::ptr;

use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree};
use windows::core::{GUID, HSTRING, Interface, PWSTR, Result};

use crate::timeline::SEC;

pub const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
pub const AUDIO: u32 = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
/// Fixed project audio format: 48 kHz, stereo, s16.
pub const RATE: i64 = 48_000;
const BYTES_PER_FRAME: u32 = 4;

pub fn init_thread() -> Result<()> {
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        MFStartup(MF_VERSION, MFSTARTUP_FULL)
    }
}

/// A D3D11 device shared with MF so decoded frames stay on the GPU.
#[derive(Clone)]
pub struct Gpu {
    manager: IMFDXGIDeviceManager,
}

impl Gpu {
    pub fn new() -> Result<Self> {
        unsafe {
            let mut device = None;
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                None,
            )?;
            let device = device.unwrap();
            // MF uses the device from its own worker threads.
            let _ = device.GetImmediateContext()?.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);
            let (mut token, mut manager) = (0, None);
            MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
            let manager = manager.unwrap();
            manager.ResetDevice(&device, token)?;
            Ok(Self { manager })
        }
    }
}

/// Whether the graphics card the app works on is one by AMD.
pub fn on_amd() -> bool {
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
    static AMD: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    // The first one listed is what `Gpu::new` and FFmpeg take too.
    let vendor = || unsafe { CreateDXGIFactory1::<IDXGIFactory1>()?.EnumAdapters1(0)?.GetDesc1() }.map(|d| d.VendorId);
    *AMD.get_or_init(|| vendor() == Ok(0x1002))
}

fn pack(hi: u32, lo: u32) -> u64 {
    (hi as u64) << 32 | lo as u64
}

fn unpack(v: u64) -> (u32, u32) {
    ((v >> 32) as u32, v as u32)
}

fn attributes() -> Result<IMFAttributes> {
    let mut a = None;
    unsafe { MFCreateAttributes(&mut a, 4)? };
    Ok(a.unwrap())
}

fn video_type(subtype: GUID, w: u32, h: u32, fps: Option<(u32, u32)>) -> Result<IMFMediaType> {
    unsafe {
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        t.SetGUID(&MF_MT_SUBTYPE, &subtype)?;
        t.SetUINT64(&MF_MT_FRAME_SIZE, pack(w, h))?;
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
        if let Some((n, d)) = fps {
            t.SetUINT64(&MF_MT_FRAME_RATE, pack(n, d))?;
        }
        Ok(t)
    }
}

fn audio_type(subtype: GUID, avg_bytes: u32) -> Result<IMFMediaType> {
    unsafe {
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        t.SetGUID(&MF_MT_SUBTYPE, &subtype)?;
        t.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
        t.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, RATE as u32)?;
        t.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
        t.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, avg_bytes)?;
        if subtype == MFAudioFormat_PCM {
            t.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, BYTES_PER_FRAME)?;
        }
        Ok(t)
    }
}

fn pcm_type() -> Result<IMFMediaType> {
    audio_type(MFAudioFormat_PCM, RATE as u32 * BYTES_PER_FRAME)
}

fn string_attr(a: &IMFAttributes, key: &GUID) -> Option<String> {
    unsafe {
        let (mut p, mut n) = (PWSTR::null(), 0);
        a.GetAllocatedString(key, &mut p, &mut n).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as _));
        s
    }
}

/// Names of the MFTs in a reader/writer pipeline, hardware ones tagged.
fn describe(mut get: impl FnMut(u32) -> Result<IMFTransform>) -> String {
    let names: Vec<String> = (0..8)
        .map_while(|i| get(i).ok())
        .map(|t| {
            let Ok(a) = (unsafe { t.GetAttributes() }) else { return "MFT".into() };
            let name = string_attr(&a, &MFT_FRIENDLY_NAME_Attribute).unwrap_or_else(|| "Microsoft MFT".into());
            match string_attr(&a, &MFT_ENUM_HARDWARE_URL_Attribute) {
                Some(_) => format!("{name} [hardware]"),
                None => name,
            }
        })
        .collect();
    if names.is_empty() { "none".into() } else { names.join(" -> ") }
}

/// A copy of a picture as a sample of its own (on the graphics card if it's there). The encoder works in the
/// background, so a sample already handed to it must not be re-timed to show the picture again: one of the two
/// frames would be lost.
pub fn copy_sample(s: &IMFSample) -> Result<IMFSample> {
    unsafe {
        let Ok(dx) = s.GetBufferByIndex(0).and_then(|b| b.cast::<IMFDXGIBuffer>()) else {
            let buf = s.ConvertToContiguousBuffer()?;
            let (mut p, mut len) = (ptr::null_mut(), 0);
            buf.Lock(&mut p, None, Some(&mut len))?;
            let out = sample_from_bytes(std::slice::from_raw_parts(p, len as usize));
            buf.Unlock()?;
            return out;
        };
        let mut raw: *mut core::ffi::c_void = ptr::null_mut();
        dx.GetResource(&ID3D11Texture2D::IID, &mut raw)?;
        let tex = ID3D11Texture2D::from_raw(raw);
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        tex.GetDesc(&mut desc);
        (desc.MipLevels, desc.ArraySize, desc.MiscFlags) = (1, 1, 0);
        desc.BindFlags &= !(D3D11_BIND_DECODER.0 as u32);
        let device = tex.GetDevice()?;
        let mut copy = None;
        device.CreateTexture2D(&desc, None, Some(&mut copy))?;
        let copy = copy.ok_or_else(windows::core::Error::empty)?;
        device.GetImmediateContext()?.CopySubresourceRegion(&copy, 0, 0, 0, 0, &tex, dx.GetSubresourceIndex()?, None);
        let buf = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, &copy, 0, false)?;
        buf.SetCurrentLength(buf.cast::<IMF2DBuffer>()?.GetContiguousLength()?)?;
        let out = MFCreateSample()?;
        out.AddBuffer(&buf)?;
        Ok(out)
    }
}

/// Wrap raw bytes in a system-memory sample.
pub fn sample_from_bytes(data: &[u8]) -> Result<IMFSample> {
    unsafe {
        let buf = MFCreateMemoryBuffer(data.len() as u32)?;
        let mut p = ptr::null_mut();
        buf.Lock(&mut p, None, None)?;
        ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
        buf.Unlock()?;
        buf.SetCurrentLength(data.len() as u32)?;
        let s = MFCreateSample()?;
        s.AddBuffer(&buf)?;
        Ok(s)
    }
}

/// The raw bytes of a sample (interleaved s16 for project PCM).
pub fn pcm_bytes(s: &IMFSample) -> Result<Vec<u8>> {
    unsafe {
        let buf = s.ConvertToContiguousBuffer()?;
        let (mut p, mut len) = (ptr::null_mut(), 0);
        buf.Lock(&mut p, None, Some(&mut len))?;
        let out = std::slice::from_raw_parts(p, len as usize).to_vec();
        buf.Unlock()?;
        Ok(out)
    }
}

pub fn pcm_frames(s: &IMFSample) -> Result<u32> {
    Ok(unsafe { s.GetTotalLength()? } / BYTES_PER_FRAME)
}

pub struct Sample {
    pub sample: IMFSample,
    pub time: i64,
    pub duration: i64,
}

/// What a media file holds. `width == 0` means sound only; a `still` is a photo (it lasts as long as it's asked to).
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Info {
    pub width: u32,
    pub height: u32,
    pub fps: (u32, u32),
    pub duration: i64,
    pub has_audio: bool,
    #[serde(default)]
    pub still: bool,
}

/// Settings ▸ Editing ▸ Standard still duration, in milliseconds.
pub static STILL_MS: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(5000);

impl Info {
    /// Length of the clip a whole-file edit lays down: photos get the standard still duration (they
    /// stretch up to `duration`).
    pub fn clip_len(&self) -> i64 {
        if self.still { (STILL_MS.load(std::sync::atomic::Ordering::Relaxed) * (SEC / 1000)).min(self.duration.max(SEC / 10)) } else { self.duration }
    }

    pub fn has_video(&self) -> bool {
        self.width > 0
    }
}

#[derive(Clone, Copy, Debug)]
pub enum VideoOut {
    /// RGBA for display, scaled down to at most this width.
    Rgb { max_width: u32 },
    /// That size, `n` times smaller.
    Small { max_width: u32, n: u32 },
    /// NV12 at exactly this size, for the encoder.
    Nv12 { width: u32, height: u32 },
    /// No video stream: audio-only reading.
    Off,
}

impl VideoOut {
    /// The size a picture `sw`×`sh` comes out at: RGB is scaled down to fit, with even sides.
    pub fn size(self, sw: u32, sh: u32) -> Option<(u32, u32)> {
        let w = match self {
            VideoOut::Rgb { max_width } => sw.min(max_width),
            VideoOut::Small { max_width, n } => sw.min(max_width) / n.max(1),
            VideoOut::Nv12 { width, height } => return Some((width, height)),
            VideoOut::Off => return None,
        }.max(2) & !1;
        Some((w, ((sh as u64 * w as u64 / sw.max(1) as u64) as u32).max(2) & !1))
    }
}

/// How to turn a decoder's own YUV output into RGB, for files Windows' converter gets wrong.
struct Raw {
    /// P010 (10-bit) rather than NV12.
    ten: bool,
    /// Luma weights of red and blue (the YUV matrix).
    k: [f32; 2],
    full: bool,
    /// Picture size inside the decoded (possibly padded) frame.
    src: (usize, usize),
    /// It comes upside down.
    over: bool,
}

impl Raw {
    fn rgba(&self, data: &[u8], pitch: usize, plane_h: usize, out: (usize, usize)) -> Vec<u8> {
        let from = (out.0.min(self.src.0), out.1.min(self.src.1));
        let mut px = yuv_to_rgba(data, pitch, plane_h, self.src, self.ten, self.k, self.full, from);
        if self.over {
            px.as_chunks_mut::<4>().0.reverse();
        }
        if from == out { px } else { stretch(&px, from, out) }
    }
}

/// A picture's width once its pixels (`shape`: how wide one is to its height) are square. A hair off is meant as square.
pub fn widened(w: u32, shape: (u32, u32)) -> u32 {
    let k = shape.0 as f64 / shape.1.max(1) as f64;
    if k <= 0.0 || (k - 1.0).abs() < 0.01 { w } else { (w as f64 * k / 2.0).round() as u32 * 2 }
}

/// A picture of `from` pixels made larger, to `to`.
fn stretch(px: &[u8], from: (usize, usize), to: (usize, usize)) -> Vec<u8> {
    let mut out = vec![0; to.0 * to.1 * 4];
    // Where a pixel of `to` lies in `from`: between which two, and how far.
    let at = |i: usize, from: usize, to: usize| {
        let at = ((i as f32 + 0.5) * from as f32 / to as f32 - 0.5).clamp(0.0, (from - 1) as f32);
        (at as usize, (at as usize + 1).min(from - 1), at.fract())
    };
    crate::comp::par_chunks(&mut out, to.0 * 4, |y, row| {
        let (a, b, ky) = at(y, from.1, to.1);
        for (x, p) in row.chunks_exact_mut(4).enumerate() {
            let (l, r, kx) = at(x, from.0, to.0);
            for c in 0..4 {
                let v = |x: usize, y: usize| px[(y * from.0 + x) * 4 + c] as f32;
                let mix = |y: usize| v(l, y) * (1.0 - kx) + v(r, y) * kx;
                p[c] = (if ky == 0.0 { mix(a) } else { mix(a) * (1.0 - ky) + mix(b) * ky } + 0.5) as u8;
            }
        }
    });
    out
}

pub struct Decoder {
    reader: IMFSourceReader,
    raw: Option<Raw>,
    /// A CPU-readable copy target for GPU frames, reused while the frame size and format stay the same.
    staging: std::cell::RefCell<Option<ID3D11Texture2D>>,
    pub info: Info,
    /// Output frame size.
    pub width: u32,
    pub height: u32,
    /// True when audio is selected and converted to the project PCM format.
    pub audio: bool,
    /// What to add to the times of pictures and of sound (`mp4::shifts`).
    shift: [i64; 2],
}

impl Decoder {
    pub fn open(path: &Path, gpu: Option<&Gpu>, out: VideoOut, audio: bool) -> Result<Self> {
        unsafe {
            let a = attributes()?;
            a.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;
            a.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1)?;
            if let Some(g) = gpu {
                a.SetUnknown(&MF_SOURCE_READER_D3D_MANAGER, &g.manager)?;
            }
            let reader = MFCreateSourceReaderFromURL(&HSTRING::from(path.as_os_str()), &a)?;

            // Sound-only files have no video stream: size 0.
            let native = reader.GetNativeMediaType(VIDEO, 0).ok();
            let (sw, sh) = native.as_ref().and_then(|n| n.GetUINT64(&MF_MT_FRAME_SIZE).ok()).map_or((0, 0), unpack);
            // H.265 comes padded to whole blocks (1080p as 1088 rows); the display aperture is the real picture.
            let coded = (sw, sh);
            let mut area = [0u8; size_of::<MFVideoArea>()];
            let (sw, sh) = match native.as_ref().map(|n| n.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, &mut area, None)) {
                Some(Ok(())) => {
                    let size = |i: usize| i32::from_le_bytes(area[i..i + 4].try_into().unwrap()) as u32;
                    let (w, h) = (size(8), size(12));
                    if (1..=sw).contains(&w) && (1..=sh).contains(&h) { (w, h) } else { coded }
                }
                _ => coded,
            };
            let fps = native.as_ref().and_then(|n| n.GetUINT64(&MF_MT_FRAME_RATE).ok()).map(unpack).filter(|f| f.0 > 0 && f.1 > 0);
            let duration = reader
                .GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION)
                .ok()
                .and_then(|v: PROPVARIANT| u64::try_from(&v).ok())
                .unwrap_or(0) as i64;
            let has_audio = reader.GetNativeMediaType(AUDIO, 0).is_ok();
            // Phones store a picture on its side and say how it was held; older cameras have pixels that aren't square.
            let shape = native.as_ref().and_then(|n| n.GetUINT64(&MF_MT_PIXEL_ASPECT_RATIO).ok()).map(unpack).filter(|s| s.0 > 0 && s.1 > 0).unwrap_or((1, 1));
            let turn = native.as_ref().and_then(|n| n.GetUINT32(&MF_MT_VIDEO_ROTATION).ok()).filter(|t| [90, 180, 270].contains(t)).unwrap_or(0);
            let upright = if turn % 180 == 90 { (sh, widened(sw, shape)) } else { (widened(sw, shape), sh) };
            let info = Info { width: upright.0, height: upright.1, fps: fps.unwrap_or((30, 1)), duration, has_audio, still: false };

            let video = match out {
                _ if sw == 0 => None,
                VideoOut::Nv12 { width, height } => Some((width, height, MFVideoFormat_NV12)),
                _ => out.size(sw, sh).map(|(w, h)| (w, h, MFVideoFormat_RGB32)),
            };
            // Windows' YUV→RGB converter only knows BT.601/709: it would decode BT.2020 (Apple/Samsung Log, HDR)
            // with BT.709 maths, and untagged SD as BT.709 too. For those the GPU still decodes, but hands over
            // its own YUV (P010/NV12) and `yuv_to_rgba` converts with the right matrix.
            // It also overlooks a matrix named only inside the video stream (most MP4s): FFmpeg reads those.
            let matrix = native.as_ref().and_then(|n| n.GetUINT32(&MF_MT_YUV_MATRIX).ok()).or_else(|| match crate::ff::matrix(path)? {
                "bt709" => Some(MFVideoTransferMatrix_BT709.0 as u32),
                "bt601" => Some(MFVideoTransferMatrix_BT601.0 as u32),
                "bt2020" => Some(MFVideoTransferMatrix_BT2020_10.0 as u32),
                _ => None,
            });
            let bt2020 = matches!(matrix, Some(m) if m == MFVideoTransferMatrix_BT2020_10.0 as u32 || m == MFVideoTransferMatrix_BT2020_12.0 as u32);
            // Without a matrix it goes by the size alone and shifts colours, so only plain BT.709 HD is left to it.
            // Nor is turning and stretching left to it.
            let own = video.is_some() && (sh < 720 || turn != 0 || widened(sw, shape) != sw || matrix.is_some_and(|m| m != MFVideoTransferMatrix_BT709.0 as u32));
            reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
            let (mut width, mut height) = (0, 0);
            let mut raw = None;
            if own {
                reader.SetStreamSelection(VIDEO, true)?;
                // BT.2020 footage is 10-bit: keep all of it. SD is 8-bit (and some 8-bit decoders accept a
                // P010 request but leave its colour plane empty).
                // On the graphics card the output type must name the source's matrix and range, or the GPU's
                // processor re-encodes the YUV into BT.709 on the way. Software decoders must not be told:
                // naming it there makes their converter leave the colour plane empty. (Windows reports neither;
                // `decode::decoded_colours_are_accurate` checks all four cases.)
                let want = if bt2020 { MFVideoTransferMatrix_BT2020_10.0 as u32 } else { matrix.unwrap_or(if sh >= 720 { MFVideoTransferMatrix_BT709 } else { MFVideoTransferMatrix_BT601 }.0 as u32) };
                let range = native.as_ref().and_then(|n| n.GetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE).ok()).unwrap_or(MFNominalRange_16_235.0 as u32);
                let named = gpu.is_some();
                let request = |sub: &GUID| -> Result<IMFMediaType> {
                    // The graphics card stretches the picture (and shifts its contrast) to a padded size; software
                    // decoders hand over the padding and all.
                    let size = if named || turn != 0 { (sw, sh) } else { coded };
                    // Windows turns a sideways picture upright on the way: its size has to be asked for that way too.
                    // The pixels keep their shape, or it would stretch them.
                    let ((w, h), par) = if turn % 180 == 90 { ((size.1, size.0), (shape.1, shape.0)) } else { (size, shape) };
                    let t = video_type(*sub, w, h, None)?;
                    t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(par.0, par.1))?;
                    if named {
                        t.SetUINT32(&MF_MT_YUV_MATRIX, want)?;
                        t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, range)?;
                    }
                    Ok(t)
                };
                let ten = bt2020 && reader.SetCurrentMediaType(VIDEO, None, &request(&MFVideoFormat_P010)?).is_ok();
                if !ten {
                    reader.SetCurrentMediaType(VIDEO, None, &request(&MFVideoFormat_NV12)?)?;
                }
                // Convert with what actually comes out.
                let cur = reader.GetCurrentMediaType(VIDEO)?;
                let (cw, ch) = unpack(cur.GetUINT64(&MF_MT_FRAME_SIZE)?);
                let full = cur.GetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE).unwrap_or(range) == MFNominalRange_0_255.0 as u32;
                let k = match cur.GetUINT32(&MF_MT_YUV_MATRIX).unwrap_or(want) {
                    m if m == MFVideoTransferMatrix_BT709.0 as u32 => [0.2126, 0.0722],
                    m if m == MFVideoTransferMatrix_BT601.0 as u32 => [0.299, 0.114],
                    _ => [0.2627, 0.0593],
                };
                // Upside down at the same size, it may be left for us to turn: then it still says so.
                let over = turn == 180 && cur.GetUINT32(&MF_MT_VIDEO_ROTATION).is_ok_and(|t| t == 180);
                let (w, h) = if turn % 180 == 90 { (sh, sw) } else { (sw, sh) };
                raw = Some(Raw { ten, k, full, src: (w.min(cw) as usize, h.min(ch) as usize), over });
                // Same output size the Windows converter would have made (export asks for its width).
                let out = match out {
                    VideoOut::Nv12 { width, .. } => VideoOut::Rgb { max_width: width },
                    VideoOut::Off => VideoOut::Rgb { max_width: info.width },
                    out => out,
                };
                (width, height) = out.size(info.width, info.height).unwrap_or_default();
            } else if let Some((w, h, subtype)) = video {
                reader.SetStreamSelection(VIDEO, true)?;
                reader.SetCurrentMediaType(VIDEO, None, &video_type(subtype, w, h, None)?)?;
                (width, height) = unpack(reader.GetCurrentMediaType(VIDEO)?.GetUINT64(&MF_MT_FRAME_SIZE)?);
            }

            let mut audio_on = false;
            if audio && has_audio {
                reader.SetStreamSelection(AUDIO, true)?;
                audio_on = reader.SetCurrentMediaType(AUDIO, None, &pcm_type()?).is_ok();
                if !audio_on {
                    reader.SetStreamSelection(AUDIO, false)?;
                }
            }
            Ok(Self { reader, raw, staging: Default::default(), info, width, height, audio: audio_on, shift: crate::mp4::shifts(path) })
        }
    }

    pub fn seek(&mut self, t: i64) -> Result<()> {
        // With no stream selected (a sound-only file opened for its picture) the reader rejects seeks.
        if self.width == 0 && !self.audio {
            return Ok(());
        }
        // One position for both: the earlier one, readers skip what's before `t`.
        let at = [(self.width > 0, self.shift[0]), (self.audio, self.shift[1])].iter().filter(|s| s.0).map(|s| t - s.1).min().unwrap_or(t);
        // A sound decoder's first packet after a jump comes out softened: begin two earlier.
        let at = if self.width == 0 { at - SEC / 20 } else { at }.max(0);
        unsafe { self.reader.SetCurrentPosition(&GUID::zeroed(), &PROPVARIANT::from(at)) }
    }

    /// Next sample of `stream` (VIDEO or AUDIO), None at end of stream.
    pub fn read(&mut self, stream: u32) -> Result<Option<Sample>> {
        if (stream == VIDEO && self.width == 0) || (stream == AUDIO && !self.audio) {
            return Ok(None);
        }
        loop {
            let (mut flags, mut time, mut sample) = (0u32, 0i64, None);
            unsafe { self.reader.ReadSample(stream, 0, None, Some(&mut flags), Some(&mut time), Some(&mut sample))? };
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                return Ok(None);
            }
            if let Some(sample) = sample {
                let duration = unsafe { sample.GetSampleDuration() }.unwrap_or(0);
                return Ok(Some(Sample { sample, time: time + self.shift[(stream == AUDIO) as usize], duration }));
            }
        }
    }

    /// True when this decoder converts colour itself: its samples are YUV, so they always go through
    /// `to_rgba` (never straight to the encoder).
    pub fn own_colour(&self) -> bool {
        self.raw.is_some()
    }

    /// Copy a video sample to tightly packed, opaque RGBA.
    /// Read a GPU frame's pixels: copy its texture (one slice of the decoder's array) into a reusable
    /// staging texture and map that. Media Foundation's own route (`ConvertToContiguousBuffer` + `Lock2D`)
    /// is the same for most sizes, but for some (480×640 H.264) it took 400 ms a frame, too slow to play.
    /// `f` gets the mapped bytes, the row pitch and the texture's height (for NV12/P010: where the chroma
    /// plane starts). None if the sample isn't on the GPU.
    fn read_gpu<T>(&self, s: &IMFSample, f: impl FnOnce(&[u8], usize, usize) -> T) -> Result<Option<T>> {
        unsafe {
            let Ok(dx) = s.GetBufferByIndex(0).and_then(|b| b.cast::<IMFDXGIBuffer>()) else { return Ok(None) };
            let mut raw: *mut core::ffi::c_void = ptr::null_mut();
            dx.GetResource(&ID3D11Texture2D::IID, &mut raw)?;
            let tex = ID3D11Texture2D::from_raw(raw);
            let sub = dx.GetSubresourceIndex()?;
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            tex.GetDesc(&mut desc);
            let mut slot = self.staging.borrow_mut();
            let fits = slot.as_ref().is_some_and(|st| {
                let mut d = D3D11_TEXTURE2D_DESC::default();
                st.GetDesc(&mut d);
                (d.Width, d.Height, d.Format) == (desc.Width, desc.Height, desc.Format)
            });
            let device = tex.GetDevice()?;
            if !fits {
                let sd = D3D11_TEXTURE2D_DESC {
                    Width: desc.Width,
                    Height: desc.Height,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: desc.Format,
                    SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Usage: D3D11_USAGE_STAGING,
                    BindFlags: 0,
                    CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                    MiscFlags: 0,
                };
                let mut st = None;
                device.CreateTexture2D(&sd, None, Some(&mut st))?;
                *slot = st;
            }
            let st = slot.as_ref().unwrap();
            let ctx = device.GetImmediateContext()?;
            ctx.CopySubresourceRegion(st, 0, 0, 0, 0, &tex, sub, None);
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            ctx.Map(st, 0, D3D11_MAP_READ, 0, Some(&mut m))?;
            // NV12/P010 textures hold the chroma plane (half height) after the luma rows.
            let planar = desc.Format == windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_NV12 || desc.Format == windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_P010;
            let len = m.RowPitch as usize * desc.Height as usize * if planar { 3 } else { 2 } / 2;
            let out = f(std::slice::from_raw_parts(m.pData as *const u8, len), m.RowPitch as usize, desc.Height as usize);
            ctx.Unmap(st, 0);
            Ok(Some(out))
        }
    }

    pub fn to_rgba(&self, s: &IMFSample) -> Result<Vec<u8>> {
        if let Some(r) = &self.raw {
            if let Some(rgba) = self.read_gpu(s, |data, pitch, tex_h| r.rgba(data, pitch, tex_h, (self.width as usize, self.height as usize)))? {
                return Ok(rgba);
            }
            return unsafe {
                let buf = s.ConvertToContiguousBuffer()?;
                let b2 = buf.cast::<IMF2DBuffer2>()?;
                let (mut scan, mut pitch, mut start, mut len) = (ptr::null_mut(), 0, ptr::null_mut(), 0);
                b2.Lock2DSize(MF2DBuffer_LockFlags_Read, &mut scan, &mut pitch, &mut start, &mut len)?;
                // The frame may be padded below the picture: the chroma plane starts after all of its rows.
                let data = std::slice::from_raw_parts(scan as *const u8, len as usize - (scan as usize - start as usize));
                let plane_h = data.len() * 2 / 3 / pitch as usize;
                let rgba = r.rgba(data, pitch as usize, plane_h, (self.width as usize, self.height as usize));
                b2.Unlock2D()?;
                Ok(rgba)
            };
        }
        let (w, h) = (self.width as usize, self.height as usize);
        let mut out = vec![0u8; w * h * 4];
        let mut copy = |base: *const u8, pitch: isize| {
            for y in 0..h {
                let row = unsafe { std::slice::from_raw_parts(base.offset(y as isize * pitch), w * 4) };
                for (d, s) in out[y * w * 4..][..w * 4].chunks_exact_mut(4).zip(row.chunks_exact(4)) {
                    d.copy_from_slice(&[s[2], s[1], s[0], 255]);
                }
            }
        };
        if self.read_gpu(s, |data, pitch, _| copy(data.as_ptr(), pitch as isize))?.is_some() {
            return Ok(out);
        }
        unsafe {
            let buf = s.ConvertToContiguousBuffer()?;
            if let Ok(b2) = buf.cast::<IMF2DBuffer>() {
                // Lock2D gives the real pitch, which is negative for bottom-up RGB.
                let (mut p, mut pitch) = (ptr::null_mut(), 0);
                b2.Lock2D(&mut p, &mut pitch)?;
                copy(p, pitch as isize);
                b2.Unlock2D()?;
            } else {
                let mut p = ptr::null_mut();
                buf.Lock(&mut p, None, None)?;
                copy(p, (w * 4) as isize);
                buf.Unlock()?;
            }
        }
        Ok(out)
    }

    /// True when the sample lives in GPU memory (decoded by DXVA).
    pub fn on_gpu(s: &IMFSample) -> bool {
        unsafe { s.GetBufferByIndex(0).and_then(|b| b.cast::<IMFDXGIBuffer>()).is_ok() }
    }

    pub fn pipeline(&self) -> String {
        let Ok(ex) = self.reader.cast::<IMFSourceReaderEx>() else { return "unknown".into() };
        describe(|i| {
            let mut t = None;
            unsafe { ex.GetTransformForStream(VIDEO, i, None, &mut t)? };
            t.ok_or_else(windows::core::Error::empty)
        })
    }
}

/// NV12 / P010 (`ten`) to RGBA at `out` size. Each output pixel averages the source pixels under it, so
/// this also downscales cleanly. `k` is the matrix's red and blue luma weights; `full` is full range.
pub fn yuv_to_rgba(data: &[u8], pitch: usize, plane_h: usize, src: (usize, usize), ten: bool, k: [f32; 2], full: bool, out: (usize, usize)) -> Vec<u8> {
    let ((sw, sh), (ow, oh)) = (src, out);
    let mut rgba = vec![255u8; ow * oh * 4];
    if sw == 0 || sh == 0 || ow == 0 || oh == 0 {
        return rgba;
    }
    let bytes = if ten { 2 } else { 1 };
    let at = |off: usize| if ten { (u16::from_le_bytes([data[off], data[off + 1]]) >> 6) as f32 } else { data[off] as f32 };
    // Code values → Y' 0..1 and Cb/Cr −0.5..0.5. 10-bit levels are the 8-bit ones times 4 (64–940, 512).
    let (s, max) = if ten { (4.0, 1023.0) } else { (1.0, 255.0) };
    let (y0, ys, cs) = if full { (0.0, max, max) } else { (16.0 * s, 219.0 * s, 224.0 * s) };
    let mid = 128.0 * s;
    let [kr, kb] = k;
    let uv = pitch * plane_h;
    let threads = crate::comp::threads().min(oh);
    let rows = oh.div_ceil(threads);
    std::thread::scope(|scope| {
        for (n, chunk) in rgba.chunks_mut(rows * ow * 4).enumerate() {
            scope.spawn(move || {
                for (dy, line) in chunk.chunks_exact_mut(ow * 4).enumerate() {
                    let oy = n * rows + dy;
                    let (ya, yb) = (oy * sh / oh, ((oy + 1) * sh / oh).max(oy * sh / oh + 1).min(sh));
                    for (ox, p) in line.chunks_exact_mut(4).enumerate() {
                        let (xa, xb) = (ox * sw / ow, ((ox + 1) * sw / ow).max(ox * sw / ow + 1).min(sw));
                        let mut luma = 0.0;
                        for y in ya..yb {
                            for x in xa..xb {
                                luma += at(y * pitch + x * bytes);
                            }
                        }
                        luma /= ((yb - ya) * (xb - xa)) as f32;
                        // Chroma is half size both ways; Cb and Cr sit side by side.
                        let (cya, cyb, cxa, cxb) = (ya / 2, (yb.div_ceil(2)).max(ya / 2 + 1), xa / 2, (xb.div_ceil(2)).max(xa / 2 + 1));
                        let (mut cb, mut cr) = (0.0, 0.0);
                        for y in cya..cyb {
                            for x in cxa..cxb {
                                let off = uv + y * pitch + x * 2 * bytes;
                                cb += at(off);
                                cr += at(off + bytes);
                            }
                        }
                        let count = ((cyb - cya) * (cxb - cxa)) as f32;
                        let (yv, cb, cr) = ((luma - y0) / ys, (cb / count - mid) / cs, (cr / count - mid) / cs);
                        let r = yv + 2.0 * (1.0 - kr) * cr;
                        let b = yv + 2.0 * (1.0 - kb) * cb;
                        let g = (yv - kr * r - kb * b) / (1.0 - kr - kb);
                        for (o, v) in p.iter_mut().zip([r, g, b]) {
                            *o = (v * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
                        }
                    }
                }
            });
        }
    });
    rgba
}

#[derive(Default)]
pub struct EncodeSettings {
    pub width: u32,
    pub height: u32,
    pub fps: (u32, u32),
    pub bitrate: u32,
    /// H.265 instead of H.264.
    pub hevc: bool,
    /// False: no sound track (`write_pcm` does nothing).
    pub audio: bool,
    pub tune: Tuning,
}

/// Finer encoder settings; None leaves them to the encoder.
#[derive(Clone, Copy, Default, Debug)]
pub struct Tuning {
    pub av1: bool,
    /// 1..100 instead of a bitrate.
    pub quality: Option<u32>,
    /// Hold the bitrate steady rather than spend more on hard pictures.
    pub constant: bool,
    /// 0 fastest .. 100 best.
    pub effort: Option<u32>,
    /// Frames between key frames.
    pub gop: Option<u32>,
    /// H.264: 66 Baseline, 77 Main, 100 High.
    pub profile: Option<u32>,
    /// AAC kb/s: 96, 128, 160 or 192 (None).
    pub aac: Option<u32>,
}

/// H.264 or H.265 + AAC into MP4, through hardware encoder MFTs when the GPU has them.
pub struct Encoder {
    writer: IMFSinkWriter,
    pub video: u32,
    audio: Option<u32>,
}

impl Encoder {
    pub fn create(path: &Path, gpu: Option<&Gpu>, s: &EncodeSettings) -> Result<Self> {
        unsafe {
            let a = attributes()?;
            a.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;
            a.SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_MPEG4)?;
            if let Some(g) = gpu {
                a.SetUnknown(&MF_SINK_WRITER_D3D_MANAGER, &g.manager)?;
            }
            let writer = MFCreateSinkWriterFromURL(&HSTRING::from(path.as_os_str()), None, &a)?;

            // Tagged BT.709 video range (what `Img::to_nv12` writes), so players don't have to guess.
            let tag = |t: IMFMediaType| -> Result<IMFMediaType> {
                t.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
                t.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
                t.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
                t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
                Ok(t)
            };
            let out = tag(video_type(if s.tune.av1 { MFVideoFormat_AV1 } else if s.hevc { MFVideoFormat_HEVC } else { MFVideoFormat_H264 }, s.width, s.height, Some(s.fps))?)?;
            out.SetUINT32(&MF_MT_AVG_BITRATE, s.bitrate)?;
            if let Some(p) = s.tune.profile {
                out.SetUINT32(&MF_MT_MPEG2_PROFILE, p)?;
            }
            let video = writer.AddStream(&out)?;
            let t = &s.tune;
            let set = attributes()?;
            let mode = if t.quality.is_some() { eAVEncCommonRateControlMode_Quality } else if t.constant { eAVEncCommonRateControlMode_CBR } else { eAVEncCommonRateControlMode_UnconstrainedVBR };
            set.SetUINT32(&CODECAPI_AVEncCommonRateControlMode, mode.0 as u32)?;
            set.SetUINT32(&CODECAPI_AVEncCommonMeanBitRate, s.bitrate)?;
            for (key, v) in [(&CODECAPI_AVEncCommonQuality, t.quality), (&CODECAPI_AVEncCommonQualityVsSpeed, t.effort), (&CODECAPI_AVEncMPVGOPSize, t.gop)] {
                if let Some(v) = v {
                    set.SetUINT32(key, v)?;
                }
            }
            let input = tag(video_type(MFVideoFormat_NV12, s.width, s.height, Some(s.fps))?)?;
            // An encoder that doesn't know one of the settings refuses them all: better its own than none.
            if writer.SetInputMediaType(video, &input, &set).is_err() {
                writer.SetInputMediaType(video, &input, None)?;
            }

            let audio = s.audio.then(|| writer.AddStream(&audio_type(MFAudioFormat_AAC, s.tune.aac.unwrap_or(192) * 125)?)).transpose()?;
            if let Some(a) = audio {
                writer.SetInputMediaType(a, &pcm_type()?, None)?;
            }

            writer.BeginWriting()?;
            Ok(Self { writer, video, audio })
        }
    }

    pub fn write(&self, stream: u32, sample: &IMFSample, time: i64, duration: i64) -> Result<()> {
        unsafe {
            sample.SetSampleTime(time)?;
            sample.SetSampleDuration(duration)?;
            self.writer.WriteSample(stream, sample)
        }
    }

    /// Write PCM frames as audio starting at frame `at`; returns frames written.
    pub fn write_pcm(&self, sample: &IMFSample, at: i64) -> Result<i64> {
        let n = pcm_frames(sample)? as i64;
        if let Some(a) = self.audio {
            self.write(a, sample, at * SEC / RATE, n * SEC / RATE)?;
        }
        Ok(n)
    }

    pub fn pipeline(&self) -> String {
        let Ok(ex) = self.writer.cast::<IMFSinkWriterEx>() else { return "unknown".into() };
        describe(|i| {
            let mut t = None;
            unsafe { ex.GetTransformForStream(self.video, i, None, &mut t)? };
            t.ok_or_else(windows::core::Error::empty)
        })
    }

    pub fn finish(self) -> Result<()> {
        unsafe { self.writer.Finalize() }
    }
}

#[cfg(test)]
mod tests {
    use super::yuv_to_rgba;

    /// A P010 frame `w`×`h` stored with extra pitch and padding rows, left half one colour, right half another.
    fn p010(w: usize, h: usize, pitch: usize, plane_h: usize, left: [u16; 3], right: [u16; 3]) -> Vec<u8> {
        let mut d = vec![0u8; pitch * plane_h * 3 / 2];
        let put = |d: &mut Vec<u8>, off: usize, v: u16| d[off..off + 2].copy_from_slice(&(v << 6).to_le_bytes());
        for y in 0..h {
            for x in 0..w {
                put(&mut d, y * pitch + x * 2, if x < w / 2 { left[0] } else { right[0] });
            }
        }
        for y in 0..h / 2 {
            for x in 0..w / 2 {
                let c = if x < w / 4 { left } else { right };
                put(&mut d, pitch * plane_h + y * pitch + x * 4, c[1]);
                put(&mut d, pitch * plane_h + y * pitch + x * 4 + 2, c[2]);
            }
        }
        d
    }

    #[test]
    fn yuv_conversion_handles_padding_matrix_and_downscaling() {
        // BT.2020 10-bit video range: white, and black, side by side; padded 64 px wider, 8 rows taller.
        let (w, h) = (64, 32);
        let d = p010(w, h, w * 2 + 128, h + 8, [940, 512, 512], [64, 512, 512]);
        let k = [0.2627, 0.0593];
        let full = yuv_to_rgba(&d, w * 2 + 128, h + 8, (w, h), true, k, false, (w, h));
        assert_eq!(&full[..4], &[255, 255, 255, 255]);
        assert_eq!(&full[(w - 1) * 4..w * 4], &[0, 0, 0, 255]);
        // Down to 2×1: each output pixel is the average of its half.
        let small = yuv_to_rgba(&d, w * 2 + 128, h + 8, (w, h), true, k, false, (2, 1));
        assert_eq!(small, vec![255, 255, 255, 255, 0, 0, 0, 255]);
        // Down to 1×1: half white, half black averages to mid grey.
        let one = yuv_to_rgba(&d, w * 2 + 128, h + 8, (w, h), true, k, false, (1, 1));
        assert!((one[0] as i32 - 128).abs() <= 1 && one[0] == one[1] && one[1] == one[2], "{one:?}");
    }

    /// Speed of a 4K P010 frame: `cargo test --release yuv_speed -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn yuv_speed() {
        let (w, h) = (3840, 2160);
        let d = p010(w, h, w * 2, h, [500, 400, 600], [300, 600, 450]);
        for out in [(960, 540), (1920, 1080), (3840, 2160)] {
            let t = std::time::Instant::now();
            for _ in 0..20 {
                std::hint::black_box(yuv_to_rgba(&d, w * 2, h, (w, h), true, [0.2627, 0.0593], false, out));
            }
            println!("4K P010 → {out:?}: {:.2} ms a frame", t.elapsed().as_secs_f64() * 1000.0 / 20.0);
        }
    }
}
