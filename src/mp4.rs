//! The edit lists of MP4 and MOV files, which Media Foundation overlooks: they say when a track's first sample plays.
//! Most encoders write one, since B-frames and sound encoders need a short run-up that isn't meant to be shown.

use crate::timeline::SEC;
use std::io::{Read, Seek, SeekFrom};

type Span = (u64, u64);

/// The boxes in `at` of the file: their kind and what's inside them.
fn boxes(f: &mut (impl Read + Seek), at: Span) -> std::io::Result<Vec<([u8; 4], Span)>> {
    let (mut pos, mut out) = (at.0, Vec::new());
    while pos + 8 <= at.1 && out.len() < 10_000 {
        let mut head = [0u8; 16];
        f.seek(SeekFrom::Start(pos))?;
        f.read_exact(&mut head[..8])?;
        let (len, body) = match u32::from_be_bytes(head[..4].try_into().unwrap()) {
            0 => (at.1 - pos, 8),
            1 => {
                f.read_exact(&mut head[8..])?;
                (u64::from_be_bytes(head[8..].try_into().unwrap()), 16)
            }
            n => (n as u64, 8),
        };
        let Some(end) = pos.checked_add(len).filter(|&e| len >= body && e <= at.1) else { break };
        out.push((head[4..8].try_into().unwrap(), (pos + body, end)));
        pos = end;
    }
    Ok(out)
}

/// The start of what's in a box, up to `n` bytes.
fn bytes(f: &mut (impl Read + Seek), at: Span, n: u64) -> std::io::Result<Vec<u8>> {
    let mut b = vec![0; (at.1 - at.0).min(n) as usize];
    f.seek(SeekFrom::Start(at.0))?;
    f.read_exact(&mut b)?;
    Ok(b)
}

fn u32_at(b: &[u8], i: usize) -> Option<i64> {
    Some(u32::from_be_bytes(b.get(i..i + 4)?.try_into().ok()?) as i64)
}

fn i64_at(b: &[u8], i: usize) -> Option<i64> {
    Some(i64::from_be_bytes(b.get(i..i + 8)?.try_into().ok()?))
}

/// Units a second in an `mvhd` or `mdhd`.
fn scale(b: &[u8]) -> Option<i64> {
    u32_at(b, if *b.first()? == 1 { 20 } else { 12 }).filter(|s| *s > 0)
}

/// How much later than its own sample times a track plays (mostly less than 0): empty edits first, then from a time in the track.
// shortcut: only the first real edit counts; follow them all if someone brings files cut without encoding them again.
fn shift(elst: &[u8], movie: i64, track: i64) -> Option<i64> {
    let long = *elst.first()? == 1;
    let (mut empty, step) = (0i64, if long { 20 } else { 12 });
    for i in 0..u32_at(elst, 4)?.min(100) as usize {
        let at = 8 + i * step;
        let (len, from) = if long { (i64_at(elst, at)?, i64_at(elst, at + 8)?) } else { (u32_at(elst, at)?, u32_at(elst, at + 4)? as i32 as i64) };
        if from >= 0 {
            let ticks = |v: i64, scale: i64| i64::try_from(v as i128 * SEC as i128 / scale as i128).ok();
            return ticks(empty, movie)?.checked_sub(ticks(from, track)?);
        }
        empty = empty.checked_add(len)?;
    }
    None
}

/// What to add to the sample times of the first picture and the first sound track, in ticks. 0 for other files.
pub fn shifts(path: &std::path::Path) -> [i64; 2] {
    let read = || -> std::io::Result<[i64; 2]> {
        let mut f = std::fs::File::open(path)?;
        let mut out = [None; 2];
        let all = (0, f.metadata()?.len());
        // Not such a file: don't walk through it.
        if !matches!(&bytes(&mut f, all, 8)?.get(4..8), Some(b"ftyp" | b"moov" | b"mdat" | b"wide" | b"free" | b"skip")) {
            return Ok([0; 2]);
        }
        let find = |list: &[([u8; 4], Span)], kind: &[u8; 4]| list.iter().find(|b| &b.0 == kind).map(|b| b.1);
        let top = boxes(&mut f, all)?;
        let Some(moov) = find(&top, b"moov") else { return Ok([0; 2]) };
        let moov = boxes(&mut f, moov)?;
        let movie = find(&moov, b"mvhd").map(|at| bytes(&mut f, at, 32)).transpose()?.and_then(|b| scale(&b)).unwrap_or(1000);
        for (_, trak) in moov.iter().filter(|b| &b.0 == b"trak") {
            let trak = boxes(&mut f, *trak)?;
            let Some(mdia) = find(&trak, b"mdia") else { continue };
            let mdia = boxes(&mut f, mdia)?;
            let (Some(hdlr), Some(mdhd)) = (find(&mdia, b"hdlr"), find(&mdia, b"mdhd")) else { continue };
            let i = match bytes(&mut f, hdlr, 12)?.get(8..12) {
                Some(b"vide") => 0,
                Some(b"soun") => 1,
                _ => continue,
            };
            if out[i].is_some() {
                continue;
            }
            let track = scale(&bytes(&mut f, mdhd, 32)?);
            let edts = find(&trak, b"edts").map(|at| boxes(&mut f, at)).transpose()?;
            let elst = edts.and_then(|e| find(&e, b"elst")).map(|at| bytes(&mut f, at, 4096)).transpose()?;
            out[i] = Some(elst.zip(track).and_then(|(e, t)| shift(&e, movie, t)).unwrap_or(0));
        }
        Ok(out.map(|s| s.unwrap_or(0)))
    };
    read().unwrap_or([0; 2])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::Decoder;
    use crate::ff::tests::make;
    use crate::mf::{self, VIDEO, VideoOut};

    #[test]
    fn edit_lists_are_read_and_damaged_ones_ignored() {
        let list = |entries: &[(u32, i32)]| [vec![0; 4], (entries.len() as u32).to_be_bytes().to_vec(), entries.iter().flat_map(|e| [e.0.to_be_bytes().to_vec(), e.1.to_be_bytes().to_vec(), vec![0, 1, 0, 0]].concat()).collect()].concat();
        assert_eq!(shift(&list(&[(5000, 1024)]), 1000, 15360), Some(-1024 * SEC / 15360));
        assert_eq!(shift(&list(&[(500, -1), (5000, 0)]), 1000, 15360), Some(SEC / 2));
        assert_eq!((shift(&list(&[]), 1000, 1), shift(&list(&[(1, -1)]), 1000, 1), shift(&list(&[(1, 5)])[..12], 1000, 1), shift(&[], 1, 1)), (None, None, None, None));
        let mut f = std::io::Cursor::new([[0, 0, 0, 3].as_slice(), b"moov", &[0; 40]].concat());
        assert!(boxes(&mut f, (0, 48)).unwrap().is_empty(), "a length that can't be");
    }

    /// Pictures and sounds of files as encoders and cameras write them come at their own time, from the start and after a jump.
    #[test]
    fn mp4_files_start_on_time() {
        let Some(_) = crate::ff::tool("ffmpeg") else { return eprintln!("FFmpeg not installed: skipped") };
        mf::init_thread().unwrap();
        // Each frame is brighter than the one before; the sound beeps for the first 0.1 s of each second.
        let picture = "color=black:s=320x240:r=30:d=4,format=yuv420p,geq=lum='16+mod(N,50)*4':cb=128:cr=128";
        let sound = "aevalsrc='if(lt(mod(t,1),0.1),0.5*sin(2*PI*1000*t),0)':s=48000:d=4";
        let cases: [(&str, i64, &[&str]); 5] = [
            ("b.mp4", 0, &["-c:v", "libx264", "-bf", "3", "-c:a", "aac"]),
            ("b.mov", 0, &["-c:v", "libx265", "-tag:v", "hvc1", "-c:a", "aac", "-movflags", "+faststart"]),
            ("plain.mp4", 0, &["-c:v", "libx264", "-bf", "0", "-c:a", "aac"]),
            ("negative.mp4", 0, &["-c:v", "libx264", "-bf", "3", "-c:a", "aac", "-movflags", "+negative_cts_offsets"]),
            ("late.mp4", SEC / 2, &["-c:v", "libx264", "-bf", "3", "-c:a", "aac", "-af", "adelay=0", "-map", "0:v", "-map", "1:a"]),
        ];
        for (name, late, codec) in cases {
            let offset = (late as f64 / SEC as f64).to_string();
            let args = [&["-f", "lavfi", "-i", picture, "-itsoffset", &offset, "-f", "lavfi", "-i", sound, "-crf", "10"], codec].concat();
            let Some(path) = make(&format!("edits-{name}"), &args) else { continue };
            let gpu = mf::Gpu::new().ok();
            let level = |d: &Decoder, s: &crate::decode::Sample| d.to_rgba(s).unwrap()[320 * 120 * 4 + 640] as f64;
            for gpu in [None, gpu.as_ref()] {
                let mut d = Decoder::open(&path, gpu, VideoOut::Rgb { max_width: 320 }, false).unwrap();
                for (jump, k) in [(false, 0i64), (true, 33), (true, 0), (true, 71)] {
                    let t = k * SEC / 30;
                    if jump {
                        d.seek(t).unwrap();
                    }
                    let s = std::iter::from_fn(|| d.read(VIDEO).unwrap()).find(|s| s.time > t - SEC / 100).unwrap();
                    let want = ((k % 50) * 4) as f64 * 255.0 / 219.0;
                    assert!((s.time - t).abs() < SEC / 100 && (level(&d, &s) - want).abs() < 3.0, "{name}, gpu {}, frame {k}: at {} it's {}, not {want}", gpu.is_some(), s.time, level(&d, &s));
                }
            }
            // The waveform shows it there too.
            let w = crate::app::peaks(&path);
            let loud = w.iter().position(|v| *v > 40).unwrap() as i64 * SEC / crate::app::WAVE_RATE;
            assert!((loud - late).abs() < SEC / 40, "{name}: drawn at {loud}");
            // The beep's start, as the timeline plays it.
            for from in [0, SEC / 2 * 3] {
                let seg = crate::player::Seg { path: Some(path.clone()), src_in: from, src_out: 4 * SEC, ..Default::default() };
                let mut source = [crate::audio::Source::new(vec![seg], 0)];
                let pcm = crate::audio::mix(&mut source, &mut Vec::new(), 48000 * 2);
                let quiet = |i: usize| i16::from_le_bytes([pcm[i * 4], pcm[i * 4 + 1]]).abs() < 3000;
                // From 1.5 s on the next beep is at 2 s, or half a second later in the late one.
                let first = (if from == 0 { 0 } else { SEC / 2 } + late) * 48000 / SEC % 48000;
                let at = (0..48000 * 2).find(|&i| !quiet(i)).unwrap() as i64;
                assert!((at - first).abs() < 100, "{name} from {from}: the beep is at {at}, not {first}");
            }
        }
    }
}
