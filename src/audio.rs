//! Viewer audio: mixes the timeline's audio tracks and plays them through WASAPI (shared mode).
//! While playing, the frames the device has consumed are the master clock the video follows.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree};
use windows::core::Result;

use crate::clean::Clean;
use crate::afx::{Chain, Equalizer, cross_fade};
use crate::decode::{AUDIO, Decoder, VideoOut};
use crate::mf::{self, RATE};
use crate::player::Seg;
use crate::timeline::{Rate, SEC};

/// Silence is produced in blocks of at most this many PCM frames (50 ms).
const CHUNK: i64 = RATE / 20;
/// How much a scrub or frame step plays (80 ms).
const SCRUB: i64 = RATE * 2 / 25;

struct Play {
    tracks: Vec<Vec<Seg>>,
    t: i64,
    /// Stop after this many PCM frames (scrub snippets); i64::MAX for normal playback.
    limit: i64,
}

#[derive(Default)]
struct Cmd {
    generation: u64,
    play: Option<Play>,
    /// Counts `Audio::adjust`.
    adjusted: u64,
}

#[derive(Default)]
struct Shared {
    cmd: Mutex<Cmd>,
    cv: Condvar,
    /// Ticks the device has played since the last command.
    played: AtomicI64,
    ok: AtomicBool,
    /// f32 bits of the output gain.
    gain: AtomicU32,
    /// f32 bits of the last buffer's peak per channel (0..1, after gain).
    peaks: [AtomicU32; 2],
}

/// A handle to the output thread; clones share it.
#[derive(Clone)]
pub struct Audio {
    shared: Arc<Shared>,
}

impl Audio {
    pub fn new() -> Self {
        let shared = Arc::new(Shared::default());
        shared.gain.store(1f32.to_bits(), Ordering::Relaxed);
        let s = shared.clone();
        std::thread::spawn(move || {
            if let Err(e) = run(&s) {
                eprintln!("audio output stopped: {e}");
            }
            s.ok.store(false, Ordering::Relaxed);
        });
        Self { shared }
    }

    /// Start playing the tracks (mixed) from `t`.
    pub fn play(&self, tracks: Vec<Vec<Seg>>, t: i64) {
        self.command(Some(Play { tracks, t, limit: i64::MAX }));
    }

    /// Other levels or equalizers for what's playing (`same_but_levels`), without starting again.
    pub fn adjust(&self, tracks: Vec<Vec<Seg>>) {
        let mut c = self.shared.cmd.lock().unwrap();
        c.adjusted += 1;
        if let Some(p) = &mut c.play {
            p.tracks = tracks;
        }
    }

    /// Play a short snippet at `t`, for scrubbing and frame steps.
    pub fn scrub(&self, tracks: Vec<Vec<Seg>>, t: i64) {
        self.command(Some(Play { tracks, t, limit: SCRUB }));
    }

    pub fn stop(&self) {
        self.command(None);
    }

    fn command(&self, play: Option<Play>) {
        let mut c = self.shared.cmd.lock().unwrap();
        c.generation += 1;
        c.play = play;
        self.shared.played.store(0, Ordering::Relaxed);
        self.shared.cv.notify_one();
    }

    /// 0.0 (silent) to 1.0 (unchanged); takes effect within the ~100 ms device buffer.
    pub fn set_gain(&self, gain: f32) {
        self.shared.gain.store(gain.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }

    /// Peak level of the most recent output buffer, left and right, 0.0..=1.0.
    pub fn levels(&self) -> [f32; 2] {
        self.shared.peaks.each_ref().map(|p| f32::from_bits(p.load(Ordering::Relaxed)))
    }

    /// Time played since `play`, or None when there is no working output device.
    pub fn position(&self) -> Option<i64> {
        self.shared.ok.load(Ordering::Relaxed).then(|| self.shared.played.load(Ordering::Relaxed))
    }
}

/// Whether two mixes differ in nothing but clips' and tracks' levels and equalizers.
pub fn same_but_levels(a: &[Vec<Seg>], b: &[Vec<Seg>]) -> bool {
    let track = |a: &Seg, b: &Seg| match (&a.track, &b.track) {
        (Some(x), Some(y)) if x.fx == y.fx => Some(x.clone()),
        _ => b.track.clone(),
    };
    let same = |a: &Seg, b: &Seg| *a == Seg { track: track(a, b), volume: a.volume, volume_keys: a.volume_keys.clone(), pan: a.pan, eq: a.eq, ..b.clone() };
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b)))
}

fn default_device_id(devices: &IMMDeviceEnumerator) -> Result<String> {
    unsafe {
        let p = devices.GetDefaultAudioEndpoint(eRender, eConsole)?.GetId()?;
        let id = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as _));
        Ok(id)
    }
}

struct Output {
    client: IAudioClient,
    render: IAudioRenderClient,
    size: u32,
    id: String,
}

impl Output {
    fn open(devices: &IMMDeviceEnumerator) -> Result<Self> {
        unsafe {
            let id = default_device_id(devices)?;
            let client: IAudioClient = devices.GetDefaultAudioEndpoint(eRender, eConsole)?.Activate(CLSCTX_ALL, None)?;
            let format = WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_PCM as u16,
                nChannels: 2,
                nSamplesPerSec: RATE as u32,
                nAvgBytesPerSec: RATE as u32 * 4,
                nBlockAlign: 4,
                wBitsPerSample: 16,
                cbSize: 0,
            };
            // The engine converts from the project format to whatever the device mixes at.
            let flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, SEC / 10, 0, &format, None)?;
            Ok(Self { size: client.GetBufferSize()?, render: client.GetService()?, client, id })
        }
    }

    /// Frames queued in the device buffer but not yet played.
    fn padding(&self) -> Result<i64> {
        Ok(unsafe { self.client.GetCurrentPadding()? } as i64)
    }

    fn is_default(&self, devices: &IMMDeviceEnumerator) -> bool {
        default_device_id(devices).is_ok_and(|id| id == self.id)
    }

    fn halt(&self) {
        unsafe {
            let _ = self.client.Stop();
            let _ = self.client.Reset();
        }
    }
}

fn run(shared: &Shared) -> Result<()> {
    mf::init_thread()?;
    let devices: IMMDeviceEnumerator = unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)? };
    let mut out = Output::open(&devices).ok();
    shared.ok.store(out.is_some(), Ordering::Relaxed);
    let mut decoders: Vec<Decoders> = Vec::new();
    let mut begun = (0, Instant::now()); // the command that's playing, and since when
    loop {
        let (generation, mut adjusted, mut sources, limit, mut played) = {
            let mut c = shared.cmd.lock().unwrap();
            loop {
                if let Some(p) = &c.play {
                    // The same one again: there was no device, and the picture went on by the clock.
                    let played = if begun.0 == c.generation { (begun.1.elapsed().as_secs_f64() * RATE as f64) as i64 } else { 0 };
                    if played == 0 {
                        begun = (c.generation, Instant::now());
                    }
                    let sources: Vec<Source> = p.tracks.iter().map(|segs| Source::new(segs.clone(), p.t + played * SEC / RATE)).collect();
                    break (c.generation, c.adjusted, sources, p.limit, played);
                }
                c = shared.cv.wait(c).unwrap();
            }
        };
        // A file that couldn't be opened gets another try.
        decoders.iter_mut().for_each(|d| d.retain(|_, v| v.is_some()));
        // The clock says where it is before the picture goes by it.
        let open = |played: i64| {
            let out = Output::open(&devices).ok();
            let c = shared.cmd.lock().unwrap();
            if c.generation == generation {
                shared.played.store(played * SEC / RATE, Ordering::Relaxed);
            }
            shared.ok.store(out.is_some(), Ordering::Relaxed);
            out
        };
        // Follow the Windows default output (headphones plugged in, device picked in Settings).
        if out.as_ref().is_none_or(|o| !o.is_default(&devices)) {
            out = open(played);
        }
        while let Some(o) = &out {
            match pump(o, &devices, &mut sources, &mut decoders, shared, generation, &mut adjusted, limit, &mut played) {
                Ok(true) => break,
                // Device lost or no longer the default: carry on from the same spot on the new one.
                // Up to one buffer (100 ms) of sound queued on the old device is skipped, by the clock too.
                _ => {
                    o.halt();
                    std::thread::sleep(Duration::from_millis(50));
                    out = open(played);
                }
            }
        }
        // No device: look again twice a second while it plays.
        if out.is_none() {
            let mut c = shared.cmd.lock().unwrap();
            if c.generation == generation {
                if limit != i64::MAX {
                    c.play = None;
                } else {
                    drop(shared.cv.wait_timeout(c, Duration::from_millis(500)).unwrap());
                }
            }
        }
    }
}

/// Feed one device until the command changes or `limit` frames have played (Ok(true)),
/// or the device should be replaced (Ok(false) or Err). `played` counts the frames given to devices, all of them.
#[allow(clippy::too_many_arguments)]
fn pump(
    o: &Output,
    devices: &IMMDeviceEnumerator,
    sources: &mut [Source],
    decoders: &mut Vec<Decoders>,
    shared: &Shared,
    generation: u64,
    adjusted: &mut u64,
    limit: i64,
    played: &mut i64,
) -> Result<bool> {
    let (mut started, mut tick) = (false, 0u32);
    loop {
        tick += 1;
        let free = o.size as i64 - o.padding()?;
        if free > 0 {
            let mut pcm = mix(sources, decoders, free as usize);
            apply_gain(&mut pcm, f32::from_bits(shared.gain.load(Ordering::Relaxed)));
            for (ch, p) in peaks(&pcm).into_iter().enumerate() {
                shared.peaks[ch].store(p.to_bits(), Ordering::Relaxed);
            }
            #[cfg(test)]
            pcm.fill(0); // tests aren't heard
            unsafe {
                let p = o.render.GetBuffer(free as u32)?;
                std::ptr::copy_nonoverlapping(pcm.as_ptr(), p, pcm.len());
                o.render.ReleaseBuffer(free as u32, 0)?;
            }
            *played += free;
        }
        // The device has plenty now: a good time to open the file after the next cut.
        if tick % 10 == 0 {
            sources.iter().zip(decoders.iter_mut()).any(|(s, d)| s.open_next(d));
        }
        if !started {
            unsafe { o.client.Start()? }; // after the first fill, so playback starts without a gap
            started = true;
        }
        let heard = *played - o.padding()?;
        {
            let mut c = shared.cmd.lock().unwrap();
            if c.generation != generation {
                o.halt();
                silence_meters(shared);
                return Ok(true);
            }
            if c.adjusted != *adjusted && let Some(p) = &c.play {
                *adjusted = c.adjusted;
                sources.iter_mut().zip(&p.tracks).for_each(|(s, new)| s.segs = new.clone());
            }
            shared.played.store(heard * SEC / RATE, Ordering::Relaxed);
            if heard >= limit {
                c.play = None;
                o.halt();
                silence_meters(shared);
                return Ok(true);
            }
        }
        if tick % 100 == 0 && !o.is_default(devices) {
            return Ok(false); // checked about twice a second
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn silence_meters(shared: &Shared) {
    shared.peaks.iter().for_each(|p| p.store(0, Ordering::Relaxed));
}

/// Peak of each channel of interleaved stereo s16 PCM, 0.0..=1.0.
fn peaks(pcm: &[u8]) -> [f32; 2] {
    let mut out = [0i32; 2];
    for (i, s) in pcm.chunks_exact(2).enumerate() {
        let v = (i16::from_le_bytes([s[0], s[1]]) as i32).abs();
        out[i % 2] = out[i % 2].max(v);
    }
    out.map(|v| v as f32 / 32768.0)
}

/// Scale interleaved s16 PCM in place.
fn apply_gain(pcm: &mut [u8], gain: f32) {
    if gain == 1.0 {
        return;
    }
    for s in pcm.chunks_exact_mut(2) {
        let v = (i16::from_le_bytes([s[0], s[1]]) as f32 * gain) as i16;
        s.copy_from_slice(&v.to_le_bytes());
    }
}

/// Open audio decoders by file, for one track (tracks seek independently, so each has its own).
pub(crate) type Decoders = HashMap<PathBuf, Option<Decoder>>;

/// The next `frames` PCM frames of every track, summed and clipped to s16.
pub(crate) fn mix(sources: &mut [Source], decoders: &mut Vec<Decoders>, frames: usize) -> Vec<u8> {
    if decoders.len() < sources.len() {
        decoders.resize_with(sources.len(), HashMap::new);
    }
    let mut sum = vec![0i32; frames * 2];
    for (s, d) in sources.iter_mut().zip(decoders.iter_mut()) {
        for (acc, b) in sum.iter_mut().zip(s.take(frames, d).chunks_exact(2)) {
            *acc += i16::from_le_bytes([b[0], b[1]]) as i32;
        }
    }
    sum.into_iter().flat_map(|v| (v.clamp(i16::MIN as i32, i16::MAX as i32) as i16).to_le_bytes()).collect()
}

/// A file's sound from anywhere in it, keeping the last few seconds read.
#[derive(Default)]
pub(crate) struct Reader {
    /// Read the cleaned sound of this file instead, where it's ready.
    clean: Option<(PathBuf, Clean)>,
    /// Position (in PCM frames) of the first one kept.
    at: i64,
    /// From here to `at` it's silent: the file's sound starts late.
    low: i64,
    pcm: Vec<[f32; 2]>,
    /// Read, but starting after a gap (time in PCM frames).
    held: Option<(i64, Vec<u8>)>,
    open: bool,
    eos: bool,
}

/// Times in files are rounded: a gap shorter than this (10 ms) isn't one.
const GAP: i64 = RATE / 100;

impl Reader {
    /// `n` frames from `from` on; silence outside the file.
    pub(crate) fn get(&mut self, d: &mut Decoder, from: i64, n: usize) -> Vec<[f32; 2]> {
        if let Some(v) = self.clean.as_ref().and_then(|(path, c)| crate::clean::get(path, c, from, n)) {
            return v;
        }
        let to = from + n as i64;
        let end = |r: &Self| r.at + r.pcm.len() as i64;
        if !self.open || from.max(0) < self.low || from > end(self) + RATE {
            // Going backwards: read a second more, so the next few asks are covered.
            let start = if self.open && from < self.low { from - RATE } else { from }.max(0);
            *self = Reader { at: start, low: start, open: true, eos: d.seek(start * SEC / RATE).is_err(), clean: self.clean.take(), ..Reader::default() };
        }
        while !self.eos && end(self) < to {
            let (time, pcm) = match self.held.take() {
                Some(h) => h,
                None => {
                    let Ok(Some(s)) = d.read(AUDIO) else {
                        self.eos = true;
                        break;
                    };
                    let Ok(pcm) = s.pcm() else { continue };
                    (s.time * RATE / SEC, pcm)
                }
            };
            if self.pcm.is_empty() {
                // It may begin before what was asked for, but the first moment after a jump is too soft to use: `low` stays.
                self.at = time;
            }
            let gap = time - end(self);
            if gap > GAP {
                self.pcm.resize(self.pcm.len() + gap.min(RATE) as usize, [0.0; 2]);
                self.held = Some((time, pcm));
                continue;
            }
            let v = |b: &[u8]| i16::from_le_bytes([b[0], b[1]]) as f32;
            self.pcm.extend(pcm.chunks_exact(4).map(|f| [v(f), v(&f[2..])]));
        }
        let old = (from - 2 * RATE - self.at).clamp(0, self.pcm.len() as i64);
        if old > 2 * RATE {
            self.pcm.drain(..old as usize);
            self.at += old;
            self.low = self.at;
        }
        (from..to).map(|t| usize::try_from(t - self.at).ok().and_then(|i| self.pcm.get(i)).copied().unwrap_or_default()).collect()
    }
}

/// How much sound `Stretch` makes at a time: 20 ms.
const HOP: usize = (RATE / 50) as usize;

/// Sound at another speed, or backwards. At the pitch that speed gives it (`tape`), or at its own: 40 ms pieces of the file laid over each other half by half,
/// each moved a little to where it fits the one before it best (WSOLA).
#[derive(Default)]
struct Stretch {
    reader: Reader,
    /// How the last piece goes on: the next one has to fade in over it.
    tail: Vec<[f32; 2]>,
}

impl Stretch {
    /// `n` (up to `HOP`) frames from `at`, in frames of the time the clip plays.
    fn next(&mut self, d: &mut Decoder, rate: &Rate, at: i64, n: usize) -> Vec<u8> {
        if !rate.keep_pitch {
            return self.tape(d, rate, at, n);
        }
        const LOOK: usize = HOP / 2;
        let first = (rate.travel(at as f64 * SEC as f64 / RATE as f64) * RATE as f64 / SEC as f64) as i64 - LOOK as i64;
        let len = 2 * HOP + 2 * LOOK;
        let near = self.way(d, rate, first, len);
        let mut best = LOOK;
        if !self.tail.is_empty() {
            // How alike two stretches are, whatever their loudness.
            let fit = |o: usize, step: usize| {
                let (mut dot, mut power) = (0.0, 1.0);
                for (a, b) in self.tail.iter().zip(&near[o..]).step_by(step) {
                    let (a, b) = (a[0] + a[1], b[0] + b[1]);
                    dot += a * b;
                    power += b * b;
                }
                dot / power.sqrt()
            };
            let pick = |of: &mut dyn Iterator<Item = usize>, step: usize| of.map(|o| (fit(o, step), o)).max_by(|a, b| a.0.total_cmp(&b.0)).map_or(LOOK, |b| b.1);
            let rough = pick(&mut (0..=2 * LOOK).step_by(6), 4);
            best = pick(&mut (rough.saturating_sub(5)..=(rough + 5).min(2 * LOOK)), 2);
        }
        let piece = &near[best..best + 2 * HOP];
        let mut out = Vec::with_capacity(n * 4);
        for i in 0..n {
            let k = if self.tail.is_empty() { 1.0 } else { i as f32 / HOP as f32 };
            for c in 0..2 {
                let old = self.tail.get(i).map_or(0.0, |t| t[c]);
                out.extend(((old + (piece[i][c] - old) * k) as i16).to_le_bytes());
            }
        }
        self.tail = piece[HOP..].to_vec();
        out
    }

    /// `len` frames of the file the way it plays, `first` frames on from where played time 0 is.
    fn way(&mut self, d: &mut Decoder, rate: &Rate, first: i64, len: usize) -> Vec<[f32; 2]> {
        let from = rate.from * RATE / SEC;
        if rate.speed >= 0.0 {
            return self.reader.get(d, from + first, len);
        }
        let mut v = self.reader.get(d, from - first - len as i64, len);
        v.reverse();
        v
    }

    /// As `next`, like a tape running faster or slower: the file read at other places than its own frames (windowed sinc).
    /// What gets too high to be heard is left out, or it would come back as a whistle.
    fn tape(&mut self, d: &mut Decoder, rate: &Rate, at: i64, n: usize) -> Vec<u8> {
        let place = |t: i64| rate.travel(t as f64 * SEC as f64 / RATE as f64) * RATE as f64 / SEC as f64;
        let (a, b) = (place(at), place(at + n as i64));
        let step = (b - a) / n.max(1) as f64;
        let wide = step.max(1.0);
        let reach = 8.0 * wide;
        let first = (a - reach).floor() as i64;
        let near = self.way(d, rate, first, ((b + reach).ceil() as i64 - first + 1) as usize);
        let mut out = Vec::with_capacity(n * 4);
        for i in 0..n {
            let x = a + step * i as f64 - first as f64;
            let (mut sum, mut all) = ([0.0f32; 2], 0.0f32);
            for (j, s) in near.iter().enumerate().take((x + reach) as usize + 1).skip((x - reach).ceil() as usize) {
                let o = (j as f64 - x) as f32;
                let p = std::f32::consts::PI * o / wide as f32;
                let k = if p.abs() < 1e-4 { 1.0 } else { p.sin() / p } * (0.5 + 0.5 * (p / 8.0).cos());
                sum = [sum[0] + s[0] * k, sum[1] + s[1] * k];
                all += k;
            }
            sum.iter().for_each(|s| out.extend(((s / all).round() as i16).to_le_bytes()));
        }
        out
    }
}

/// One track's audio as a continuous 48 kHz stereo s16 stream.
pub(crate) struct Source {
    segs: Vec<Seg>,
    /// Timeline position of the next PCM frame to produce.
    pos: i64,
    /// Segment the decoder is positioned in, and the source time to trim up to after a seek.
    cur: Option<usize>,
    want: Option<i64>,
    eos: bool,
    pending: Vec<u8>,
    /// Sound of the current segment that starts later than what's wanted next, and its time.
    held: Option<(i64, Vec<u8>)>,
    /// The current segment's sound effects.
    fx: Option<Chain>,
    eq: Equalizer,
    /// For segments that don't play at normal speed.
    stretch: Stretch,
    /// The track's own effects; unlike a clip's they run on through gaps, so echoes ring out.
    /// shortcut: a track with a cross fade plays as two of these, so a compressor reacts to each half by itself.
    track: Option<(Chain, Equalizer)>,
}

impl Source {
    pub(crate) fn new(segs: Vec<Seg>, t: i64) -> Self {
        let track = segs.iter().find_map(|s| s.track.as_ref()).map(|t| (Chain::new(&t.fx), Equalizer::default()));
        Self { track, segs, pos: t * RATE / SEC, cur: None, want: None, eos: false, pending: Vec::new(), held: None, fx: None, eq: Equalizer::default(), stretch: Stretch::default() }
    }

    /// Open a file that's heard within the next 3 seconds, if one isn't yet: at the cut itself the sound would have to wait for it.
    fn open_next(&self, decoders: &mut Decoders) -> bool {
        let (now, mut at) = (self.pos * SEC / RATE, 0);
        for s in &self.segs {
            if at > now + 3 * SEC {
                break;
            }
            if at > now && let Some(p) = s.path.as_ref().filter(|p| !decoders.contains_key(*p)) {
                decoders.insert(p.clone(), Decoder::open(p, None, VideoOut::Off, true).ok().filter(|d| d.audio));
                return true;
            }
            at += s.src_out - s.src_in;
        }
        false
    }

    /// Exactly `frames` PCM frames; silence where there is no audio or past the end.
    fn take(&mut self, frames: usize, decoders: &mut Decoders) -> Vec<u8> {
        while self.pending.len() < frames * 4 {
            let mut chunk = self.next_chunk(decoders);
            // Read again for each chunk: the segments are swapped when a knob turns (`same_but_levels`).
            if let (Some((fx, eq)), Some(t)) = (&mut self.track, self.segs.iter().find_map(|s| s.track.as_ref())) {
                fx.run(&mut chunk);
                eq.set(t.eq);
                level(&mut chunk, eq, t.volume, t.pan, |_| 1.0);
            }
            self.pos += (chunk.len() / 4) as i64;
            self.pending.extend(chunk);
        }
        self.pending.drain(..frames * 4).collect()
    }

    fn next_chunk(&mut self, decoders: &mut Decoders) -> Vec<u8> {
        let (mut start, mut ticks) = (0, 0);
        let mut found = None;
        for (i, s) in self.segs.iter().enumerate() {
            // Rounded from the total, so many short clips don't add up to drift.
            ticks += s.src_out - s.src_in;
            let end = ticks * RATE / SEC;
            if self.pos < end {
                found = Some((i, start, end));
                break;
            }
            start = end;
        }
        let Some((i, start, end)) = found else { return silence(CHUNK) };
        let room = end - self.pos;
        let src_in = self.segs[i].src_in;
        let Some(path) = &self.segs[i].path else {
            self.cur = Some(i);
            return silence(room.min(CHUNK)); // a gap
        };
        // A compound clip that was edited: its older versions won't be heard again.
        if let Some(id) = crate::nest::id(path).filter(|_| !decoders.contains_key(path)) {
            decoders.retain(|p, _| crate::nest::id(p) != Some(id));
        }
        let dec = decoders
            .entry(path.clone())
            .or_insert_with(|| Decoder::open(path, None, VideoOut::Off, true).ok().filter(|d| d.audio));
        if self.cur != Some(i) {
            self.cur = Some(i);
            self.held = None;
            // shortcut: echo and reverb stop with the clip; let their tails ring on if that's missed.
            self.eq = Equalizer::default();
            self.fx = self.segs[i].sound_fx.as_ref().map(|f| Chain::new(f));
            let clean = self.segs[i].clean.map(|c| (path.clone(), c));
            self.stretch = Stretch { reader: Reader { clean, ..Reader::default() }, ..Stretch::default() };
            let t = src_in + (self.pos - start) * SEC / RATE;
            self.want = Some(t);
            self.eos = dec.as_mut().is_none_or(|d| d.seek(t).is_err());
        }
        let rate = self.segs[i].rate.clone();
        if !rate.is_normal() {
            let at = src_in * RATE / SEC + self.pos - start;
            let mut out = match dec {
                Some(d) if rate.speed != 0.0 => self.stretch.next(d, &rate, at, room.min(HOP as i64) as usize),
                _ => silence(room.min(CHUNK)),
            };
            self.finish(i, &mut out, at * SEC / RATE);
            return out;
        }
        if self.segs[i].clean.is_some() && let Some(d) = dec {
            let at = src_in * RATE / SEC + self.pos - start;
            let mut out: Vec<u8> = self.stretch.reader.get(d, at, room.min(CHUNK) as usize).into_iter().flatten().flat_map(|v| (v as i16).to_le_bytes()).collect();
            self.finish(i, &mut out, at * SEC / RATE);
            return out;
        }
        if !self.eos && let Some(d) = dec {
            let due = src_in + (self.pos - start) * SEC / RATE;
            loop {
                let (time, pcm) = match self.held.take() {
                    Some(h) => h,
                    None => {
                        let Ok(Some(s)) = d.read(AUDIO) else { break };
                        let Ok(pcm) = s.pcm() else { continue };
                        (s.time, pcm)
                    }
                };
                // Sound that starts later than the picture, or stops for a while: silence until it goes on.
                let gap = (time - due) * RATE / SEC;
                if gap > if self.want.is_some() { RATE / 1000 } else { GAP } {
                    self.held = Some((time, pcm));
                    let mut out = silence(gap.min(room).min(CHUNK));
                    self.finish(i, &mut out, due);
                    return out;
                }
                let n = (pcm.len() / 4) as i64;
                // After a seek the decoder starts a little early: drop what's before the wanted time.
                let head = self.want.map_or(0, |_| ((due - time) * RATE / SEC).clamp(0, n));
                if head == n {
                    continue;
                }
                self.want = None;
                let tail = (head + room).min(n);
                let mut out = pcm[head as usize * 4..tail as usize * 4].to_vec();
                self.finish(i, &mut out, time + head * SEC / RATE);
                return out;
            }
            self.eos = true; // audio shorter than the clip, or a read error: silence to the clip's end
        }
        let mut out = silence(room.min(CHUNK));
        if self.fx.is_some() {
            self.finish(i, &mut out, src_in + (self.pos - start) * SEC / RATE); // an echo carries on
        }
        out
    }

    /// Effects, level and fades of segment `i` on its sound from source time `t0`.
    fn finish(&mut self, i: usize, pcm: &mut [u8], t0: i64) {
        let seg = &self.segs[i];
        if let Some(fx) = &mut self.fx {
            fx.run(pcm);
        }
        self.eq.set(seg.eq);
        if seg.fade == [0; 4] && seg.cross == [None, None] && seg.volume_keys.is_empty() {
            return level(pcm, &mut self.eq, seg.volume, seg.pan, |_| 1.0);
        }
        level(pcm, &mut self.eq, seg.volume, seg.pan, |k| {
            let t = t0 + k as i64 * SEC / RATE;
            let mut g = crate::timeline::fade_gain(t, seg.fade);
            if let Some(db) = seg.volume_keys.value(t) {
                g *= 10f32.powf(db.clamp(-60.0, 20.0) / 20.0);
            }
            for (side, c) in seg.cross.iter().enumerate() {
                if let Some((kind, a, b)) = c {
                    g *= cross_fade(kind, (t - a) as f32 / (b - a).max(1) as f32)[1 - side];
                }
            }
            g
        });
    }
}

/// Equalizer, volume (dB), balance and the gain of each frame, on stereo s16 PCM. All at once, so a loud band or
/// fader doesn't clip what a keyframe or fade then turns down. Another volume or pan than last time is reached over
/// 10 ms: a sudden step is heard as a click.
fn level(pcm: &mut [u8], eq: &mut Equalizer, db: f32, pan: f32, gain: impl Fn(usize) -> f32) {
    let g = 10f32.powf(db / 20.0);
    let lr = [g * (1.0 - pan).min(1.0), g * (1.0 + pan).min(1.0)];
    let was = eq.gains.replace(lr).unwrap_or(lr);
    let ramp = (pcm.len() / 4).clamp(1, RATE as usize / 100) as f32;
    for (k, f) in pcm.chunks_exact_mut(4).enumerate() {
        let (g, left) = (gain(k), (1.0 - k as f32 / ramp).max(0.0));
        for (ch, (s, side)) in f.chunks_exact_mut(2).zip(lr).enumerate() {
            let side = side + (was[ch] - side) * left;
            let v = (eq.run(ch, i16::from_le_bytes([s[0], s[1]]) as f32) * side * g) as i16; // the cast saturates
            s.copy_from_slice(&v.to_le_bytes());
        }
    }
}

fn silence(frames: i64) -> Vec<u8> {
    vec![0; frames as usize * 4]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn loudness(pcm: &[u8]) -> f64 {
        let n = pcm.len() / 2;
        let sum: f64 = pcm.chunks_exact(2).map(|b| (i16::from_le_bytes([b[0], b[1]]) as f64).powi(2)).sum();
        (sum / n.max(1) as f64).sqrt()
    }

    /// Slow, fast and backwards sound keeps its loudness and its pitch, wherever playback starts.
    #[test]
    fn other_speeds_keep_the_pitch() {
        let dir = std::env::temp_dir().join("rustcut-test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("speed-tone.mp4");
        crate::export::tests::make_clip(&path, 3);
        mf::init_thread().unwrap();
        let play = |rate: Rate, len: i64, from: i64| {
            let seg = Seg { path: Some(path.clone()), src_in: 0, src_out: len, rate, ..Seg::default() };
            mix(&mut [Source::new(vec![seg], from)], &mut Vec::new(), RATE as usize / 2)
        };
        // How often it crosses zero in half a second: twice per wave.
        let pitch = |pcm: &[u8]| {
            let v: Vec<i16> = pcm.chunks_exact(4).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
            v.windows(2).filter(|w| (w[0] < 0) != (w[1] < 0)).count() as f64
        };
        let normal = play(Rate::default(), 3 * SEC, SEC / 2);
        for (speed, from) in [(0.5, 0), (2.0, 0), (1.3, 0), (-1.0, 3 * SEC), (-2.0, 3 * SEC), (-0.4, 3 * SEC)] {
            for start in [SEC / 2, SEC / 2 + 12_345] {
                let out = play(Rate { speed, from, keep_pitch: true, ..Rate::default() }, 5 * SEC, start);
                assert!((loudness(&out) / loudness(&normal) - 1.0).abs() < 0.1, "{speed}: {} against {}", loudness(&out), loudness(&normal));
                assert!((pitch(&out) / pitch(&normal) - 1.0).abs() < 0.03, "{speed}: {} against {}", pitch(&out), pitch(&normal));
            }
        }
        assert_eq!(loudness(&play(Rate { speed: 0.0, from: SEC, ..Rate::default() }, 3 * SEC, 0)), 0.0);
        for back in [false, true] {
            let out = play(Rate { keep_pitch: true, ..Rate::ramp(back, 3 * SEC, &[(SEC, 0.6), (2 * SEC, 1.8)], true, false) }, 3 * SEC, SEC);
            assert!((loudness(&out) / loudness(&normal) - 1.0).abs() < 0.1 && (pitch(&out) / pitch(&normal) - 1.0).abs() < 0.03, "a ramp keeps the pitch too");
        }
        assert_eq!(loudness(&play(Rate { speed: 2.0, ..Rate::default() }, 5 * SEC, 2 * SEC)), 0.0, "nothing past the file's end");

        // Without that the pitch goes with the speed, smoothly from one piece of sound to the next.
        for (speed, from) in [(0.5, 0), (2.0, 0), (1.3, 0), (-1.0, 3 * SEC), (-2.0, 3 * SEC), (-0.4, 3 * SEC)] {
            let out = play(Rate { speed, from, ..Rate::default() }, 5 * SEC, SEC / 2 + 12_345);
            assert!((loudness(&out) / loudness(&normal) - 1.0).abs() < 0.1, "{speed}: {} against {}", loudness(&out), loudness(&normal));
            assert!((pitch(&out) / pitch(&normal) / f64::abs(speed) - 1.0).abs() < 0.03, "{speed}: {} against {}", pitch(&out), pitch(&normal));
            let v: Vec<f64> = out.chunks_exact(4).map(|b| i16::from_le_bytes([b[0], b[1]]) as f64).collect();
            let jump = v.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0, f64::max);
            let top = v.iter().fold(0.0, |a: f64, b| a.max(b.abs()));
            assert!(jump < top * std::f64::consts::TAU * 440.0 * f64::abs(speed) / RATE as f64 * 1.3, "{speed}: a click of {jump}");
        }
        let ramp = Rate::ramp(false, 3 * SEC, &[(0, 0.5), (3 * SEC, 2.0)], false, false);
        let (slow, fast) = (pitch(&play(ramp.clone(), 3 * SEC, SEC / 4)), pitch(&play(ramp, 3 * SEC, 3 * SEC / 2)));
        assert!(fast > slow * 1.5, "a ramp glides: {slow} to {fast}");
    }

    #[test]
    fn clip_volume_and_pan_scale_each_side() {
        let mut pcm: Vec<u8> = [1000i16, 1000].iter().flat_map(|v| v.to_le_bytes()).collect();
        level(&mut pcm, &mut Equalizer::default(), -6.0206, 0.5, |_| 1.0); // half as loud, then the left side halved again
        let s: Vec<i16> = pcm.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
        assert_eq!(s, [250, 500]);
    }

    /// A fader moved under the running sound glides there: no step in the wave, which would be heard as a click.
    #[test]
    fn faders_move_without_clicks() {
        let dir = std::env::temp_dir().join("rustcut-test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("fader-tone.wav");
        let tone: Vec<f32> = (0..96_000).map(|i| (i as f32 * 97.0 / 48_000.0 * std::f32::consts::TAU).sin() * 0.5).collect();
        crate::clean::tests::write_wav(&path, &tone, &tone);
        mf::init_thread().unwrap();
        let clip = |volume: f32| vec![Seg { path: Some(path.clone()), src_in: 0, src_out: 2 * SEC, volume, ..Seg::default() }];
        let track = |volume: f32| vec![Seg { track: Some(Arc::new(crate::timeline::TrackSound { fx: Vec::new(), eq: None, volume, pan: 0.0 })), ..clip(0.0).remove(0) }];
        for (what, of) in [("clip", &clip as &dyn Fn(f32) -> Vec<Seg>), ("track", &track)] {
            let (mut sources, mut decoders, mut pcm) = ([Source::new(of(0.0), 0)], Vec::new(), Vec::new());
            for db in [0.0, 0.0, -3.0, -6.0, -40.0, 0.0, 0.0, 6.0, 0.0] {
                sources[0].segs = of(db);
                pcm.extend(mix(&mut sources, &mut decoders, 7001));
            }
            let v: Vec<i32> = pcm.chunks_exact(4).map(|b| i16::from_le_bytes([b[0], b[1]]) as i32).collect();
            let step = v.windows(2).map(|w| (w[1] - w[0]).abs()).max().unwrap();
            // At +6 dB the tone itself moves by 415 from one sample to the next.
            assert!(step < 520, "{what}: a jump of {step}");
        }
    }

    #[test]
    fn source_streams_each_segment_then_silence() {
        let dir = std::env::temp_dir().join("rustcut-test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("audio.mp4");
        crate::export::tests::make_clip(&path, 2);
        // 0.5 s from the middle of the clip, then 0.25 s from its start: 0.75 s in all.
        let segs = vec![
            Seg { path: Some(path.clone()), src_in: SEC / 2, src_out: SEC, ..Seg::default() },
            Seg { path: Some(path.clone()), src_in: 0, src_out: SEC / 4, ..Seg::default() },
        ];
        let mut decoders = HashMap::new();
        let mut src = Source::new(segs.clone(), 0);
        let frames = (RATE * 3 / 4) as usize;
        let pcm = src.take(frames, &mut decoders);
        assert_eq!(pcm.len(), frames * 4);
        let first = &pcm[..(RATE / 2) as usize * 4];
        let second_tail = &pcm[(RATE * 13 / 20) as usize * 4..]; // the last 0.1 s, clear of AAC priming
        assert!(loudness(first) > 3000.0, "{}", loudness(first));
        assert!(loudness(second_tail) > 3000.0, "{}", loudness(second_tail));
        assert_eq!(loudness(&src.take(4800, &mut decoders)), 0.0, "silence past the end");

        // Starting mid-timeline lands inside the second segment.
        let mut src = Source::new(segs, SEC * 6 / 10);
        let pcm = src.take((RATE / 20) as usize, &mut decoders);
        assert!(loudness(&pcm) > 3000.0);
    }

    #[test]
    fn mix_sums_tracks_and_gaps_are_silent() {
        let dir = std::env::temp_dir().join("rustcut-test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("mix.mp4");
        crate::export::tests::make_clip(&path, 2);
        let tone = Seg { path: Some(path.clone()), src_in: SEC / 2, src_out: SEC, ..Seg::default() };
        let gap = Seg { path: None, src_in: 0, src_out: SEC / 2, ..Seg::default() };
        let frames = (RATE / 4) as usize;
        let one = mix(&mut [Source::new(vec![tone.clone()], 0)], &mut Vec::new(), frames);
        let mut tracks = [Source::new(vec![tone.clone()], 0), Source::new(vec![tone.clone()], 0)];
        let two = mix(&mut tracks, &mut Vec::new(), frames);
        let ratio = loudness(&two) / loudness(&one);
        assert!((1.9..2.1).contains(&ratio), "two identical tracks should be twice as loud: {ratio}");
        // Volume keys: from 0 dB at the clip's start down to -40 dB at its end, so quieter all the way.
        let key = |t, v| crate::anim::Key { t, v, interp: crate::anim::Interp::Linear, bend: [None; 2] };
        let falling = Seg { volume_keys: crate::anim::Curve { keys: vec![key(SEC / 2, 0.0), key(SEC, -40.0)] }, ..tone.clone() };
        // A track's effects run over everything on it, and on through the gap after a clip.
        let on = |fx: &str| {
            let track = Some(std::sync::Arc::new(crate::timeline::TrackSound { fx: vec![crate::fx::Fx::named(fx)], eq: None, volume: -6.0206, pan: 0.0 }));
            let short = Seg { src_out: tone.src_in + SEC / 10, track: track.clone(), ..tone.clone() };
            mix(&mut [Source::new(vec![short, Seg { path: None, src_in: 0, src_out: SEC, track, ..Seg::default() }], 0)], &mut Vec::new(), RATE as usize)
        };
        let loud = |b: &[u8]| b.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]]).unsigned_abs()).max().unwrap();
        let (plain, echo) = (on("Limiter"), on("Echo"));
        let after = RATE as usize / 5 * 4;
        assert!(loud(&plain[after..]) < 10 && loud(&echo[after..]) > 100, "{} {}", loud(&plain[after..]), loud(&echo[after..]));
        let half = loud(&plain[..RATE as usize / 5]) as f32 / loud(&one) as f32;
        assert!((half - 0.5).abs() < 0.1, "the fader comes after them: {half}");

        // A track's fader and equalizer take effect under the running sound; its effects don't.
        let at = |volume: f32, eq: Option<crate::afx::Eq>, fx: Vec<crate::fx::Fx>| {
            let track = Some(std::sync::Arc::new(crate::timeline::TrackSound { fx, eq, volume, pan: 0.0 }));
            vec![Seg { track, ..tone.clone() }]
        };
        let mut deep = crate::afx::Eq::default();
        // The test tone is 440 Hz.
        deep.bands[2] = crate::afx::Band { on: true, shape: crate::afx::Shape::Bell, freq: 440.0, gain: -12.0, q: 1.0 };
        let (plain, low, cut) = (at(0.0, Some(crate::afx::Eq::default()), vec![]), at(-6.0206, Some(crate::afx::Eq::default()), vec![]), at(0.0, Some(deep), vec![]));
        assert!(same_but_levels(&[plain.clone()], &[low.clone()]) && same_but_levels(&[plain.clone()], &[cut.clone()]));
        assert!(!same_but_levels(&[plain.clone()], &[at(0.0, None, vec![crate::fx::Fx::named("Echo")])]) && !same_but_levels(&[plain.clone()], &[vec![tone.clone()]]));
        let (mut sources, mut decoders) = ([Source::new(plain, 0)], Vec::new());
        let part = RATE as usize / 12;
        let full = loudness(&mix(&mut sources, &mut decoders, part));
        for (segs, want) in [(low, 0.5), (cut, 0.25)] {
            sources[0].segs = segs;
            mix(&mut sources, &mut decoders, part / 2); // what was already decoded, and the filter settling
            let now = loudness(&mix(&mut sources, &mut decoders, part)) / full;
            assert!((now / want - 1.0).abs() < 0.1, "{now} for {want}");
        }

        let falling = mix(&mut [Source::new(vec![falling], 0)], &mut Vec::new(), frames * 2);
        let at = |from: usize| loudness(&falling[from * 4..(from + frames / 10) * 4]) / loudness(&one);
        let (start, middle) = (at(0), at(frames - frames / 20));
        assert!((0.75..1.0).contains(&start) && (0.09..0.11).contains(&middle), "{start} {middle}");
        let gapped = mix(&mut [Source::new(vec![gap, tone], 0)], &mut Vec::new(), (RATE / 2) as usize + frames);
        assert_eq!(loudness(&gapped[..(RATE / 2) as usize * 4]), 0.0, "the gap is silent");
        assert!(loudness(&gapped[(RATE / 2) as usize * 4..]) > 3000.0, "then the clip plays");
    }
}

#[cfg(test)]
mod device_tests {
    use super::*;

    #[test]
    fn gain_scales_and_mutes() {
        let mut pcm: Vec<u8> = [1000i16, -2000].iter().flat_map(|v| v.to_le_bytes()).collect();
        apply_gain(&mut pcm, 0.5);
        assert_eq!(pcm, [500i16, -1000].iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<_>>());
        assert_eq!(peaks(&pcm), [500.0 / 32768.0, 1000.0 / 32768.0]);
        apply_gain(&mut pcm, 0.0);
        assert!(pcm.iter().all(|&b| b == 0));
    }

    /// Uses the real default device but only ever plays silence (an empty timeline).
    #[test]
    fn device_clock_advances_and_scrub_stops_by_itself() {
        let audio = Audio::new();
        std::thread::sleep(Duration::from_millis(500));
        if audio.position().is_none() {
            eprintln!("no audio output device; skipping");
            return;
        }
        audio.play(Vec::new(), 0);
        std::thread::sleep(Duration::from_millis(600));
        let p = audio.position().unwrap();
        assert!(p > SEC / 4 && p < SEC, "played {p} ticks in 600 ms");
        audio.stop();
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(audio.position(), Some(0));

        // A scrub plays its 80 ms snippet, then stops on its own.
        audio.scrub(Vec::new(), 0);
        std::thread::sleep(Duration::from_millis(500));
        let p = audio.position().unwrap();
        let snippet = SCRUB * SEC / RATE;
        assert!(p >= snippet && p < snippet + SEC / 10, "scrub played {p} ticks");
        assert!(audio.shared.cmd.lock().unwrap().play.is_none(), "scrub cleared itself");
    }
}
