//! Speech to text: Whisper (large-v3-turbo) run by FFmpeg's `whisper` filter, on the graphics card where it can.
//! Only stretches where something is heard go to it: it makes words up in silence, and its word times are loose
//! around pauses, so both ends of a word are put where the sound is.

use std::io::{BufRead, Read, Write};
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use serde::{Deserialize, Serialize};

use crate::player::Seg;
use crate::smart::SPEECH;
use crate::srt::Caption;
use crate::timeline::SEC;

#[derive(Clone, Debug, PartialEq)]
pub struct Word {
    pub start: i64,
    pub end: i64,
    pub text: String,
}

const HZ: usize = 16_000;
/// Sound levels are looked at in steps of 10 ms.
const STEP: usize = HZ / 100;
const TICKS: i64 = SEC / 100;
/// Whisper hears 30 s at a time; a block has at most this many steps of sound and is filled up with silence.
const BLOCK: usize = 3000;
const FULL: usize = 2800;

pub fn ready() -> bool {
    SPEECH.installed() && crate::ff::installed()
}

/// The words said in these audio tracks (`len` ticks long), in English. `report` gets how far it is, 0..1.
pub fn transcribe(tracks: Vec<Vec<Seg>>, len: i64, stop: &AtomicBool, report: &(dyn Fn(f32) + Sync)) -> Result<Vec<Word>, String> {
    crate::mf::init_thread().map_err(|e| e.message())?;
    crate::clean::finish(&crate::clean::wants(&tracks, 0), stop)?;
    let pcm = listen(tracks, len, stop, |p| report(p * 0.3));
    let levels = levels(&pcm);
    let blocks = pack(&levels);
    if blocks.is_empty() || stop.load(Ordering::Relaxed) {
        return Ok(Vec::new());
    }
    // Some drivers can't run it: then the processor does.
    let run = |blocks: &[Vec<Piece>], from: f32, to: f32| {
        let on = |gpu| recognize(&pcm, blocks, gpu, stop, &|p| report(from + (to - from) * p));
        on(true).or_else(|_| on(false))
    };
    let mut words = run(&blocks, 0.3, 0.9)?;
    // Now and then it stops early and leaves out the end of a block. Heard alone, that comes out.
    let missed = missed(&levels, &words);
    if !missed.is_empty() && !stop.load(Ordering::Relaxed) {
        let again = run(&missed, 0.9, 1.0)?;
        for b in &missed {
            let new: Vec<_> = again.iter().filter(|w| b[0].start as f32 <= w.0 && w.0 < b[0].end as f32).cloned().collect();
            let text: String = new.iter().flat_map(|w| w.2.chars()).filter(|c| c.is_alphabetic()).collect::<String>().to_lowercase();
            // What it says to noise.
            if !matches!(text.as_str(), "thankyou" | "you" | "thanksforwatching" | "bye") {
                words.extend(new);
            }
        }
        words.sort_by(|a, b| a.0.total_cmp(&b.0));
    }
    Ok(settle(words, &levels))
}

/// The stretches with a voice in them; one with everything where there are no clear pauses to tell by (music all along).
fn voiced(levels: &[f32]) -> Vec<Piece> {
    let (calm, loud) = spread(levels).unwrap_or_default();
    let voice = if loud - calm > 12.0 { calm + (loud - calm) * 0.35 } else { f32::MIN };
    let mut runs: Vec<Piece> = Vec::new();
    for i in (0..levels.len()).filter(|&i| levels[i] > voice) {
        match runs.last_mut() {
            Some(r) if i < r.end + 18 => r.end = i + 1,
            _ => runs.push(i..i + 1),
        }
    }
    runs.retain(|r| r.len() >= 5);
    runs
}

/// Stretches with a voice, longer than a breath, that got no words: each a block of its own.
fn missed(levels: &[f32], words: &[(f32, f32, String)]) -> Vec<Vec<Piece>> {
    // With music all along, a stretch without words is most likely just music.
    if spread(levels).is_none_or(|(calm, loud)| loud - calm <= 12.0) {
        return Vec::new();
    }
    let mut quiet = vec![true; levels.len()];
    for w in words {
        let end = (w.1 as usize + 20).min(quiet.len());
        quiet[(w.0 as usize).saturating_sub(20).min(end)..end].fill(false);
    }
    let mut out: Vec<(Piece, usize)> = Vec::new();
    for i in voiced(levels).into_iter().flatten().filter(|&i| quiet[i]) {
        match out.last_mut() {
            Some((r, n)) if i < r.end + 60 && r.len() < FULL - 100 => (r.end, *n) = (i + 1, *n + 1),
            _ => out.push((i..i + 1, 1)),
        }
    }
    out.into_iter().filter(|(_, n)| *n >= 80).map(|(r, _)| vec![r.start.saturating_sub(20)..(r.end + 20).min(levels.len())]).collect()
}

/// The tracks' sum in mono at 16 kHz.
// shortcut: all of it in memory, 115 MB an hour; hand it on in pieces if day-long timelines need it.
fn listen(tracks: Vec<Vec<Seg>>, len: i64, stop: &AtomicBool, report: impl Fn(f32)) -> Vec<i16> {
    const TAPS: usize = 33;
    // Takes out what 16 kHz can't hold, so it doesn't fold back as noise.
    let mut taps: [f32; TAPS] = std::array::from_fn(|i| {
        let x = i as f32 - (TAPS / 2) as f32;
        let sinc = if x == 0.0 { 1.0 } else { (std::f32::consts::PI * x * 0.3).sin() / (std::f32::consts::PI * x * 0.3) };
        sinc * (0.54 + 0.46 * (std::f32::consts::PI * x / (TAPS / 2) as f32).cos())
    });
    let sum: f32 = taps.iter().sum();
    taps.iter_mut().for_each(|t| *t /= sum);
    let mut sources: Vec<_> = tracks.into_iter().map(|s| crate::audio::Source::new(s, 0)).collect();
    let (mut decoders, mut out, mut buf) = (Vec::new(), Vec::new(), vec![0f32; TAPS - 1]);
    let total = (len * crate::mf::RATE / SEC).max(1);
    let mut done = 0;
    while done < total && !stop.load(Ordering::Relaxed) {
        let pcm = crate::audio::mix(&mut sources, &mut decoders, 48_000);
        buf.extend(pcm.chunks_exact(4).map(|f| (i16::from_le_bytes([f[0], f[1]]) as f32 + i16::from_le_bytes([f[2], f[3]]) as f32) / 2.0));
        out.extend((0..16_000).map(|i| buf[i * 3..][..TAPS].iter().zip(&taps).map(|(a, b)| a * b).sum::<f32>() as i16));
        buf.drain(..48_000);
        done += 48_000;
        report((done as f32 / total as f32).min(1.0));
    }
    out
}

/// How loud each step is, in dB.
fn levels(pcm: &[i16]) -> Vec<f32> {
    let one = |c: &[i16]| 10.0 * (c.iter().map(|v| (*v as f32 / 32768.0).powi(2)).sum::<f32>() / c.len() as f32).max(1e-10).log10();
    pcm.chunks(STEP).map(one).collect()
}

/// The level a tenth of the sound is below, and the one a twentieth is above; None for silence.
fn spread(levels: &[f32]) -> Option<(f32, f32)> {
    let mut on: Vec<f32> = levels.iter().copied().filter(|l| *l > -75.0).collect();
    on.sort_by(f32::total_cmp);
    Some((*on.get(on.len() / 10)?, *on.get(on.len() * 19 / 20)?))
}

type Piece = std::ops::Range<usize>;

/// The stretches (in steps) with sound, shared out over blocks. Long ones are cut where they're quietest.
fn pack(levels: &[f32]) -> Vec<Vec<Piece>> {
    let Some((_, loud)) = spread(levels) else { return Vec::new() };
    let mut runs: Vec<(Piece, usize)> = Vec::new();
    for i in (0..levels.len()).filter(|&i| levels[i] > loud - 40.0) {
        match runs.last_mut() {
            Some((r, n)) if i < r.end + 100 => (r.end, *n) = (i + 1, *n + 1),
            _ => runs.push((i..i + 1, 1)),
        }
    }
    // A click isn't speech.
    runs.retain(|(_, n)| *n >= 8);
    let (mut blocks, mut room): (Vec<Vec<Piece>>, usize) = (Vec::new(), 0);
    for (r, _) in runs {
        let mut r = r.start.saturating_sub(20)..(r.end + 20).min(levels.len());
        while !r.is_empty() {
            if r.len() > room && room < FULL / 2 {
                blocks.push(Vec::new());
                room = FULL;
            }
            let n = if r.len() <= room {
                r.len()
            } else {
                let calm = |n: usize| levels[r.start + n - 10..r.start + n + 10].iter().sum::<f32>();
                (room * 2 / 3..room - 10).min_by(|a, b| calm(*a).total_cmp(&calm(*b))).unwrap_or(room)
            };
            blocks.last_mut().unwrap().push(r.start..r.start + n);
            (r.start, room) = (r.start + n, room - n);
        }
    }
    blocks
}

/// What Whisper hears in the blocks, with times in steps of the whole sound.
fn recognize(pcm: &[i16], blocks: &[Vec<Piece>], gpu: bool, stop: &AtomicBool, report: &(dyn Fn(f32) + Sync)) -> Result<Vec<(f32, f32, String)>, String> {
    let ffmpeg = crate::ff::tool("ffmpeg").ok_or("FFmpeg isn't installed")?;
    let filter = format!("aresample=16000,asetnsamples=n={HZ},whisper=model={}:language=en:queue=30:format=json:max_len=1:use_gpu={}:destination=-", SPEECH.main_file(), gpu as u8);
    let mut child = Command::new(ffmpeg)
        .args(["-hide_banner", "-v", "error", "-f", "s16le", "-ar", "16000", "-ac", "1", "-i", "pipe:0", "-af", &filter, "-f", "null", "NUL"])
        // Beside the model, as a path with a colon in it is hard to get through a filter's settings.
        .current_dir(SPEECH.dir())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(0x0800_4000) // no console window, and less important than what the person is doing
        .spawn()
        .map_err(|e| e.to_string())?;
    let (mut sound, text, mut errors) = (child.stdin.take().unwrap(), child.stdout.take().unwrap(), child.stderr.take().unwrap());
    std::thread::scope(|s| {
        s.spawn(move || {
            for b in blocks {
                let mut out: Vec<i16> = b.iter().flat_map(|p| &pcm[p.start * STEP..(p.end * STEP).min(pcm.len())]).copied().collect();
                let peak = out.iter().map(|v| v.unsigned_abs()).max().unwrap_or(0).max(1) as f32;
                let gain = (26_000.0 / peak).min(30.0);
                out.iter_mut().for_each(|v| *v = (*v as f32 * gain) as i16);
                out.resize(BLOCK * STEP, 0);
                let bytes: Vec<u8> = out.iter().flat_map(|v| v.to_le_bytes()).collect();
                if sound.write_all(&bytes).is_err() {
                    return; // it ended; why is in `errors`
                }
            }
        });
        let words = s.spawn(move || {
            let mut words = Vec::new();
            for line in std::io::BufReader::new(text).split(b'\n').map_while(Result::ok) {
                let Some((a, b, word)) = said(&String::from_utf8_lossy(&line)) else { continue };
                let block = (a / BLOCK as f32) as usize;
                report((block + 1) as f32 / blocks.len() as f32);
                let Some(pieces) = blocks.get(block) else { continue };
                let place = |t: f32| {
                    let mut t = t - (block * BLOCK) as f32;
                    for p in pieces {
                        if t < p.len() as f32 {
                            return Some(p.start as f32 + t);
                        }
                        t -= p.len() as f32;
                    }
                    None
                };
                // In the silence that fills the block up there's nothing to hear.
                if let Some(start) = place(a) {
                    words.push((start, place(b).unwrap_or(pieces.last().unwrap().end as f32).max(start), word));
                }
            }
            words
        });
        let why = s.spawn(move || {
            let mut e = String::new();
            let _ = errors.read_to_string(&mut e);
            e
        });
        let ended = loop {
            if stop.load(Ordering::Relaxed) {
                let _ = child.kill();
            }
            match child.try_wait() {
                Ok(Some(s)) => break s.success(),
                Ok(None) => std::thread::sleep(std::time::Duration::from_millis(50)),
                Err(_) => break false,
            }
        };
        let (words, why) = (words.join().unwrap(), why.join().unwrap());
        if ended || stop.load(Ordering::Relaxed) {
            Ok(words)
        } else if why.contains("No such filter") {
            Err("this FFmpeg can't do speech recognition. Settings ▸ Downloads has one that can".into())
        } else {
            Err(why.lines().last().unwrap_or("FFmpeg stopped").to_string())
        }
    })
}

/// One line of the filter's output: start and end in steps, and the word. Its text may have quotes in it as they are.
fn said(line: &str) -> Option<(f32, f32, String)> {
    let number = |key: &str| line.split_once(key)?.1.split([',', '}']).next()?.trim().parse::<f32>().ok();
    let text = line.split_once("\"text\":\"")?.1;
    let text = text.rsplit_once("\",\"language\"").or_else(|| text.rsplit_once("\"}"))?.0;
    let text = text.replace("\\\"", "\"").replace("\\\\", "\\").trim().to_string();
    (!text.is_empty()).then_some((number("\"start\":")? / 10.0, number("\"end\":")? / 10.0, text))
}

/// Leave out what isn't speech, and put each word where the sound is.
fn settle(mut words: Vec<(f32, f32, String)>, levels: &[f32]) -> Vec<Word> {
    // Descriptions of sounds: [Music], (door closes), ♪ ♪
    let mut i = 0;
    while i < words.len() {
        let close = match words[i].2.chars().next() {
            Some('[') => ']',
            Some('(') => ')',
            Some('♪') => '♪',
            Some('*') => '*',
            _ => {
                i += 1;
                continue;
            }
        };
        match (i..words.len().min(i + 10)).find(|&k| words[k].2.trim_end_matches(['.', ',']).ends_with(close)) {
            Some(k) => drop(words.drain(i..=k)),
            None => i += 1,
        }
    }
    let runs = voiced(levels);
    // Words far from any sound were made up.
    let near = |w: &(f32, f32, String)| {
        let i = runs.partition_point(|r| (r.end as f32) < w.0 - 60.0);
        runs.get(i).is_some_and(|r| (r.start as f32) < w.1 + 60.0)
    };
    words.retain(near);
    align(&words, &runs)
}

/// How long a word takes to say, roughly, in steps.
fn length(word: &str) -> f32 {
    6.0 * word.chars().count() as f32 + 8.0
}

/// Put the words, in their order, on the stretches in which somebody speaks. Whisper's times are right within such a
/// stretch, but a word beside a pause is often put in it: which stretch a word belongs to also follows from how long
/// the stretch is, and from sentences ending at pauses.
fn align(words: &[(f32, f32, String)], runs: &[Piece]) -> Vec<Word> {
    // best[i]: the lowest cost of having placed the first `i` words on the runs so far. from[r]: which words may go on
    // run `r` (a window, by their times), and for each number of placed words how many there were before the run.
    let mut best = vec![f32::MAX; words.len() + 1];
    best[0] = 0.0;
    let mut from: Vec<(usize, Vec<usize>)> = Vec::new();
    let mut said = vec![0f32];
    // As fast as this voice is, all in all.
    let pace = runs.iter().map(|r| r.len()).sum::<usize>() as f32 / words.iter().map(|w| length(&w.2)).sum::<f32>().max(1.0);
    words.iter().for_each(|w| said.push(said.last().unwrap() + length(&w.2) * pace.clamp(0.4, 1.3)));
    let mut spoken = vec![0f32];
    runs.iter().for_each(|r| spoken.push(spoken.last().unwrap() + r.len() as f32));
    // How far words are from a run counts in time spent speaking: across a pause it's hardly anything.
    let far = |t: f32| -> f32 {
        let k = runs.partition_point(|r| (r.end as f32) < t);
        let part = runs.get(k).map_or(0.0, |r| (t - r.start as f32).max(0.0));
        spoken[k] + part + 0.15 * (t - spoken[k] - part)
    };
    let times: Vec<(f32, f32)> = words.iter().map(|w| (far(w.0), far(w.1))).collect();
    for r in runs {
        let (a, b, len) = (r.start as f32, r.end as f32, r.len() as f32);
        let first = words.partition_point(|w| w.1 < a - 250.0);
        let last = words.partition_point(|w| w.0 < b + 250.0).max(first);
        // Without words it's a noise or a breath.
        let mut next: Vec<f32> = best[first..=last].iter().map(|c| if *c < f32::MAX { c + (len / 40.0).min(4.0) } else { *c }).collect();
        let mut back: Vec<usize> = (first..=last).collect();
        let ends = |w: &str, by: &[char]| w.ends_with(by);
        let (near, end) = (far(a), far(b));
        for j in (first..last).filter(|&j| best[j] < f32::MAX) {
            let mut away = 0.0;
            for i in j + 1..=last {
                let w = &words[i - 1];
                away += (near - times[i - 1].1).max(times[i - 1].0 - end).max(0.0) / 50.0;
                let wrong = ((said[i] - said[j]) / len).ln().abs();
                let stops = ends(&w.2, &['.', ',', '?', '!', ';', ':', '…']) || i == words.len();
                // People rest between sentences.
                away += if i > j + 1 && ends(&words[i - 2].2, &['.', '?', '!']) { 0.4 } else { 0.0 };
                let cost = best[j] + away + wrong * (len / 100.0).clamp(0.3, 2.0) + if stops { 0.0 } else { 0.5 };
                if cost < next[i - first] {
                    (next[i - first], back[i - first]) = (cost, j);
                }
            }
        }
        best[first..=last].copy_from_slice(&next);
        from.push((first, back));
    }
    // The way back: which words each run got. Any left over at the end are said after the last sound: nobody hears them.
    let mut i = (0..=words.len()).rev().find(|&i| best[i] < f32::MAX).unwrap_or(0);
    let mut got = vec![0..0; runs.len()];
    for (k, (first, back)) in from.iter().enumerate().rev() {
        if let Some(&j) = i.checked_sub(*first).and_then(|n| back.get(n)) {
            got[k] = j..i;
            i = j;
        }
    }
    let mut out: Vec<Word> = Vec::new();
    for (r, g) in runs.iter().zip(got) {
        // Each at Whisper's time, as far as that leaves half of what every word would take if they were said evenly.
        let even = r.len() as f32 / (said[g.end] - said[g.start]).max(1.0) / 2.0;
        let mut t = r.start as f32;
        for i in g.clone() {
            let end = r.end as f32 - (said[g.end] - said[i]) * even;
            t = if i == g.start { t } else { words[i].0.clamp(t.min(end), end.max(t)) };
            if let Some(w) = out.last_mut().filter(|_| i > g.start) {
                w.end = (t as f64 * TICKS as f64) as i64;
            }
            out.push(Word { start: (t as f64 * TICKS as f64) as i64, end: r.end as i64 * TICKS, text: words[i].2.clone() });
            t += length(&words[i].2) * even;
        }
    }
    out
}

// ---- captions ------------------------------------------------------------------------------------

/// How words are shared out over captions.
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Split {
    /// At most this many words at once; 0: as many as fit.
    pub words: u32,
    /// Letters in a line, and lines.
    pub letters: u32,
    pub lines: u32,
    /// A pause this long (seconds) starts a new caption.
    pub pause: f32,
    /// So does every sentence.
    pub sentences: bool,
    /// The shortest a caption is shown, and how long it stays after its last word (seconds).
    pub shortest: f32,
    pub stay: f32,
}

impl Default for Split {
    fn default() -> Self {
        Self { words: 0, letters: 36, lines: 2, pause: 0.6, sentences: true, shortest: 0.8, stay: 0.4 }
    }
}

/// Share `lens` (word lengths) out over groups, evenly: `full` is the most letters in one, `fits` whether a group is
/// allowed at all (one word always is). Returns where each group ends.
fn even(lens: &[usize], full: usize, fits: impl Fn(Piece) -> bool, good_end: impl Fn(usize) -> bool) -> Vec<usize> {
    // best[i]: the least empty space for the words from `i` on, and where the group beginning there ends.
    let mut best = vec![(0f32, 0usize); lens.len() + 1];
    for i in (0..lens.len()).rev() {
        best[i].0 = f32::MAX;
        let mut width = 0;
        for end in i + 1..=lens.len() {
            width += lens[end - 1] + (end > i + 1) as usize;
            if end > i + 1 && !fits(i..end) {
                break;
            }
            let empty = full.saturating_sub(width) as f32 / full.max(1) as f32;
            let cost = empty * empty + 0.15 + best[end].0 - if good_end(end - 1) { 0.1 } else { 0.0 };
            if cost < best[i].0 {
                best[i] = (cost, end);
            }
        }
    }
    let (mut ends, mut i) = (Vec::new(), 0);
    while i < lens.len() {
        i = best[i].1;
        ends.push(i);
    }
    ends
}

/// The words as captions, each with when its words begin.
pub fn captions(words: &[Word], s: &Split) -> Vec<(Caption, Vec<i64>)> {
    let ticks = |v: f32| (v as f64 * SEC as f64) as i64;
    let (letters, lines, most) = (s.letters.max(1) as usize, s.lines.max(1) as usize, if s.words == 0 { usize::MAX } else { s.words as usize });
    let mut groups: Vec<&[Word]> = Vec::new();
    let ends = |w: &Word, by: &[char]| w.text.trim_end_matches(['"', '”', '’', ')']).ends_with(by);
    for phrase in words.chunk_by(|a, b| b.start - a.end < ticks(s.pause) && !(s.sentences && ends(a, &['.', '?', '!', '…']))) {
        let lens: Vec<usize> = phrase.iter().map(|w| w.text.chars().count()).collect();
        let fits = |r: Piece| {
            let (mut rows, mut used) = (1, 0);
            for &l in &lens[r.clone()] {
                if used > 0 && used + 1 + l > letters {
                    (rows, used) = (rows + 1, l);
                } else {
                    used += l + (used > 0) as usize;
                }
            }
            r.len() <= most && rows <= lines
        };
        let mut from = 0;
        for end in even(&lens, letters * lines, fits, |i| ends(&phrase[i], &[',', ';', ':', '.', '?', '!', '…'])) {
            groups.push(&phrase[from..end]);
            from = end;
        }
    }
    (groups.iter().enumerate())
        .map(|(i, g)| {
            let lens: Vec<usize> = g.iter().map(|w| w.text.chars().count()).collect();
            let width = |r: Piece| lens[r.clone()].iter().sum::<usize>() + r.len() - 1;
            let mut from = 0;
            let rows = even(&lens, letters, |r| width(r) <= letters, |_| false).into_iter().map(|end| g[std::mem::replace(&mut from, end)..end].iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" "));
            let text = rows.collect::<Vec<_>>().join("\n");
            let start = g[0].start;
            let end = (g[g.len() - 1].end + ticks(s.stay)).max(start + ticks(s.shortest)).min(groups.get(i + 1).map_or(i64::MAX, |n| n[0].start));
            (Caption { start, end, text }, g.iter().map(|w| w.start).collect())
        })
        .collect()
}

/// When each word of `text` begins if it's said evenly from `a` to `b`: longer words take longer.
pub fn evenly(text: &str, a: i64, b: i64) -> Vec<i64> {
    let lens: Vec<i64> = text.split_whitespace().map(|w| w.chars().count() as i64 + 2).collect();
    let total = lens.iter().sum::<i64>().max(1);
    lens.iter().scan(0, |at, l| Some(a + (b - a) * std::mem::replace(at, *at + l) / total)).collect()
}

/// A running transcription: how far it is (percent), and its stop button.
pub struct Job {
    pub stop: std::sync::Arc<AtomicBool>,
    pub percent: std::sync::Arc<AtomicU32>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(text: &str) -> Vec<Word> {
        // A third of a second a word, and a second's rest at each "|".
        let (mut t, mut out) = (0, Vec::new());
        for w in text.split(' ') {
            if w == "|" {
                t += SEC;
                continue;
            }
            out.push(Word { start: t, end: t + SEC * 3 / 10, text: w.into() });
            t += SEC / 3;
        }
        out
    }

    #[test]
    fn captions_keep_to_their_limits() {
        let all = words("Today we are looking at how to cut a video together, and why the sound matters more than you might think. First, import | your footage.");
        for s in [Split::default(), Split { letters: 14, lines: 1, ..Split::default() }, Split { words: 3, ..Split::default() }, Split { words: 1, shortest: 0.0, ..Split::default() }] {
            let out = captions(&all, &s);
            let said: Vec<&str> = out.iter().flat_map(|c| c.0.text.split_whitespace()).collect();
            assert_eq!(said, all.iter().map(|w| w.text.as_str()).collect::<Vec<_>>(), "{s:?}");
            for (c, times) in &out {
                assert!(c.text.lines().count() <= s.lines as usize && c.text.lines().all(|l| l.chars().count() <= s.letters as usize), "{s:?}: {c:?}");
                assert!(s.words == 0 || times.len() <= s.words as usize);
                assert_eq!((times.len(), times[0]), (c.text.split_whitespace().count(), c.start));
                assert!(times.is_sorted() && *times.last().unwrap() < c.end);
            }
            assert!(out.windows(2).all(|w| w[0].0.end <= w[1].0.start));
            // Sentences and pauses are never run together.
            assert!(out.iter().all(|c| !c.0.text.contains("think. F") && !c.0.text.replace('\n', " ").contains("import your")), "{out:?}");
        }
        // Even lines rather than a lonely word at the end.
        let two = captions(&words("one two three four five six"), &Split { letters: 16, ..Split::default() });
        assert_eq!(two[0].0.text, "one two three\nfour five six");
        assert!(captions(&[], &Split::default()).is_empty());
        let one = captions(&words("Donaudampfschifffahrtsgesellschaft"), &Split { letters: 10, ..Split::default() });
        assert_eq!(one.len(), 1);
        assert_eq!(evenly("a bb\nccc", 0, 120), [0, 30, 70]);
    }

    #[test]
    fn sound_is_shared_out_in_blocks() {
        // 100 s of speech without a pause, 40 s of nothing, a click, 5 s of speech.
        let mut l: Vec<f32> = (0..10_000).map(|i| -20.0 - 10.0 * ((i as f32 / 37.0).sin() + 1.0)).collect();
        l.extend([-90.0; 4000]);
        l[12_000] = -20.0;
        l.extend([-22.0; 500]);
        let b = pack(&l);
        assert!(b.iter().all(|b| b.iter().map(|p| p.len()).sum::<usize>() <= FULL));
        let all: Vec<&Piece> = b.iter().flatten().collect();
        assert!(all.windows(2).all(|w| w[0].end <= w[1].start));
        assert_eq!(all.iter().map(|p| p.len()).sum::<usize>(), 10_020 + 520);
        // Cut where it's quiet.
        assert!(all[..3].iter().all(|p| l[p.end] < -35.0), "{all:?}");
        assert!(pack(&[-100.0; 500]).is_empty() && pack(&[]).is_empty());
    }

    #[test]
    fn what_got_no_words_is_heard_again() {
        let mut l = vec![-70.0; 2000];
        l[200..500].fill(-20.0);
        l[700..1000].fill(-20.0);
        l[1500..1540].fill(-20.0); // too short to matter
        let w = |a: f32, b: f32| (a, b, "word".to_string());
        assert_eq!(missed(&l, &[w(190.0, 480.0)]), [vec![680..1020]]);
        assert!(missed(&l, &[w(190.0, 480.0), w(650.0, 990.0)]).is_empty());
        assert!(missed(&[], &[w(0.0, 10.0)]).is_empty());
    }

    #[test]
    fn only_words_that_are_heard_stay() {
        assert_eq!(said(r#"{"start":4510,"end":4930,"text":" He said "no",","language":"en"}"#), Some((451.0, 493.0, "He said \"no\",".into())));
        assert_eq!(said("nonsense"), None);
        let mut l = vec![-70.0; 1000];
        l[200..240].fill(-20.0);
        l[300..400].fill(-20.0);
        let w = |a: f32, b: f32, t: &str| (a, b, t.to_string());
        let out = settle(vec![w(0.0, 255.0, "Hello"), w(300.0, 300.0, "to"), w(300.0, 380.0, "everybody"), w(500.0, 510.0, "(upbeat"), w(510.0, 600.0, "music)"), w(700.0, 800.0, "Thank"), w(800.0, 900.0, "you.")], &l);
        assert_eq!(out.iter().map(|w| w.text.as_str()).collect::<Vec<_>>(), ["Hello", "to", "everybody"]);
        assert_eq!((out[0].start, out[0].end), (2 * SEC, 24 * SEC / 10));
        assert!(out[1].start == 3 * SEC && out[2].start > 3 * SEC + SEC / 20 && out[2].start < 3 * SEC + SEC / 2, "{out:?}");
        // The first words after a pause, put in the pause by Whisper, move to where the voice begins again.
        let out = settle(vec![w(200.0, 245.0, "footage."), w(245.0, 270.0, "Then"), w(270.0, 270.0, "drag"), w(270.0, 330.0, "it"), w(340.0, 400.0, "here.")], &l);
        assert_eq!(out.iter().filter(|w| w.start >= 3 * SEC).count(), 4, "{out:?}");
        assert!(out.windows(2).all(|w| w[0].start < w[1].start && w[0].end <= w[1].start) && out[1].start == 3 * SEC, "{out:?}");
    }

    /// `cargo test --release speech_is -- --ignored --nocapture` with `VOICE` = a recording and the model installed.
    #[test]
    #[ignore]
    fn speech_is_recognized() {
        let (Some(file), true) = (std::env::var_os("VOICE"), ready()) else { return println!("no VOICE, model or FFmpeg") };
        let len = std::env::var("SECS").map_or(50, |s| s.parse().unwrap()) * SEC;
        let seg = Seg { path: Some(file.into()), src_in: 0, src_out: len, ..Seg::default() };
        let t = std::time::Instant::now();
        let words = transcribe(vec![vec![seg]], len, &AtomicBool::new(false), &|p| println!("{:.0}%", p * 100.0)).unwrap();
        println!("{:.1} s", t.elapsed().as_secs_f32());
        words.iter().for_each(|w| println!("{:7.2} {:6.2}  {}", w.start as f64 / 1e7, w.end as f64 / 1e7, w.text));
        captions(&words, &Split::default()).iter().for_each(|c| println!("{:?}", c.0));
    }
}
