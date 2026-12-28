//! Cut lists (CMX 3600 .edl): one picture track as numbered events, for grading or finishing in another program.

use crate::monitor::Fps;
use crate::timeline::{Clip, Cut, SEC, Track};

/// `track` as a cut list, `name` giving each clip's file. Times are counted without dropped frames, those in a file from its start.
/// Every transition becomes a dissolve, with its name in a note: other programs have their own. `still`: the clip holds one picture.
// shortcut: a file's own start timecode isn't read (`mf` doesn't report it), so it counts from 0; add it if a camera's cut lists don't line up.
pub fn write(title: &str, track: &Track, fps: Fps, name: impl Fn(&Clip) -> String, still: impl Fn(&Clip) -> bool) -> String {
    let line = |s: &str| s.replace(|c: char| c.is_control(), " ");
    let mut out = format!("TITLE: {}\r\nFCM: NON-DROP FRAME\r\n", line(title));
    // An edge can be a tick short of its frame.
    let near = |t: i64| t + SEC / 2000;
    let src = |c: &Clip, t: i64| c.rate.file(c.src_in + t - c.start).max(0);
    // Film without footage before the cut can't start early: a plain cut then.
    let cuts: Vec<Cut> = track.cuts(|t| fps.snap(t)).into_iter().filter(|x| x.to.is_none_or(|c| still(c) || c.rate.speed == 0.0 || c.src_in + x.start - c.start >= 0)).collect();
    let is = |x: Option<&Clip>, c: &Clip| x.is_some_and(|x| x.start == c.start);
    let (none, mut n) = (fps.timecode(0), 0);
    for c in track.clips.iter().filter(|c| !c.disabled && !c.caption) {
        let (into, after) = (cuts.iter().find(|x| is(x.to, c)), cuts.iter().find(|x| is(x.from, c)));
        let (a, b) = (into.map_or(c.start, |x| x.start), after.map_or(c.end(), |x| x.start));
        // What it takes from the file, first to last, from `a` to `b` on the timeline.
        let taken = |a: i64, b: i64| {
            let edge = |t: i64| c.rate.edge(c.src_in + t - c.start).max(0);
            let (p, q) = (edge(a), edge(b));
            let first = fps.frame_of(near(p.min(q)));
            let last = if c.rate.is_normal() { first + fps.frame_of(near(b)) - fps.frame_of(near(a)) } else { fps.frame_of(near(p.max(q))).max(first + (b > a) as i64) };
            [first, last].map(|f| fps.timecode(fps.time_of(f)))
        };
        let [from, to] = taken(a, b);
        n += 1;
        let (start, end) = (fps.timecode(near(a)), fps.timecode(near(b)));
        match into {
            Some(x) => {
                // The outgoing picture (or black) where the dissolve starts, then this clip.
                let (reel, at) = x.from.map_or(("BL", none.clone()), |f| ("AX", fps.timecode(near(src(f, a)))));
                out += &format!("\r\n{n:03}  {reel:<8} V     C        {at} {at} {start} {start}\r\n");
                let long = fps.frame_of(x.end) - fps.frame_of(x.start);
                out += &format!("{n:03}  AX       V     D    {long:03} {from} {to} {start} {end}\r\n");
                if let Some(f) = x.from {
                    out += &format!("* FROM CLIP NAME: {}\r\n", line(&name(f)));
                }
                out += &format!("* TO CLIP NAME: {}\r\n* TRANSITION: {}\r\n", line(&name(c)), x.trans.fx.name);
            }
            None => out += &format!("\r\n{n:03}  AX       V     C        {from} {to} {start} {end}\r\n* FROM CLIP NAME: {}\r\n", line(&name(c))),
        }
        if !c.rate.is_normal() {
            out += &format!("M2   AX       {:05.1}                {from}\r\n", c.rate.speed * fps.0 as f64 / fps.1 as f64);
        }
        // Out to nothing: a dissolve to black.
        if let Some(x) = after.filter(|x| x.to.is_none()) {
            n += 1;
            let (at, stop, long) = (fps.timecode(near(src(c, b))), fps.timecode(near(x.end)), fps.frame_of(near(x.end)) - fps.frame_of(near(b)));
            out += &format!("\r\n{n:03}  AX       V     C        {at} {at} {end} {end}\r\n");
            out += &format!("{n:03}  BL       V     D    {long:03} {none} {} {end} {stop}\r\n* FROM CLIP NAME: {}\r\n", fps.timecode(fps.time_of(long)), line(&name(c)));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fx::Fx;
    use crate::timeline::{Kind, Rate, Timeline, Trans};

    #[test]
    fn cut_lists_have_cuts_dissolves_and_speeds() {
        let clip = |start: i64, a: i64, b: i64| Clip { start: start * SEC, src_in: a * SEC, src_out: b * SEC, ..Clip::default() };
        let trans = |frames: i64| Some(Trans { fx: Fx::named("Cross Dissolve"), len: Fps(25, 1).time_of(frames), align: 0 });
        let mut tl = Timeline::default();
        tl.place(Kind::Video, 0, clip(0, 1, 3));
        tl.place(Kind::Video, 0, Clip { trans_in: trans(10), media: 1, ..clip(2, 5, 7) });
        tl.place(Kind::Video, 0, Clip { rate: Rate { speed: 2.0, ..Rate::default() }, media: 2, trans_out: trans(25), ..clip(6, 0, 2) });
        tl.place(Kind::Video, 0, Clip { disabled: true, ..clip(9, 0, 1) });
        let text = write("A\nB", &tl.video[0], Fps(25, 1), |c| format!("{}.mp4", c.media), |_| false);
        let expected = "TITLE: A B
FCM: NON-DROP FRAME

001  AX       V     C        00:00:01:00 00:00:02:20 00:00:00:00 00:00:01:20
* FROM CLIP NAME: 0.mp4

002  AX       V     C        00:00:02:20 00:00:02:20 00:00:01:20 00:00:01:20
002  AX       V     D    010 00:00:04:20 00:00:07:00 00:00:01:20 00:00:04:00
* FROM CLIP NAME: 0.mp4
* TO CLIP NAME: 1.mp4
* TRANSITION: Cross Dissolve

003  AX       V     C        00:00:00:00 00:00:02:00 00:00:06:00 00:00:07:00
* FROM CLIP NAME: 2.mp4
M2   AX       050.0                00:00:00:00

004  AX       V     C        00:00:02:00 00:00:02:00 00:00:07:00 00:00:07:00
004  BL       V     D    025 00:00:00:00 00:00:01:00 00:00:07:00 00:00:08:00
* FROM CLIP NAME: 2.mp4
";
        assert_eq!(text, expected.replace('\n', "\r\n"));

        // The second clip has nothing before its first frame to dissolve from: a cut.
        tl.video[0].clips[1].src_in = 0;
        tl.video[0].clips[1].src_out = 2 * SEC;
        let text = write("", &tl.video[0], Fps(25, 1), |_| String::new(), |_| false);
        assert!(text.contains("002  AX       V     C        00:00:00:00 00:00:02:00 00:00:02:00 00:00:04:00"), "{text}");
        assert!(text.contains("001  AX       V     C        00:00:01:00 00:00:03:00 00:00:00:00 00:00:02:00"), "{text}");
        // A photo has no first frame to run out of.
        let text = write("", &tl.video[0], Fps(25, 1), |_| String::new(), |_| true);
        assert!(text.contains("002  AX       V     D    010 00:00:00:00"), "{text}");
    }

    #[test]
    fn edges_a_tick_short_and_backwards_clips_keep_their_frames() {
        // 30 fps, the first frame cut off and the gap closed: the cut lies a tick before frame 149.
        let fps = Fps(30, 1);
        let (one, five) = (fps.time_of(1), 5 * SEC);
        let mut tl = Timeline::default();
        tl.place(Kind::Video, 0, Clip { src_in: one, src_out: five, ..Clip::default() });
        tl.place(Kind::Video, 0, Clip { media: 1, start: five - one, src_out: five, ..Clip::default() });
        assert!(five - one < fps.time_of(149));
        let text = write("", &tl.video[0], fps, |_| String::new(), |_| false);
        assert!(text.contains("001  AX       V     C        00:00:00:01 00:00:05:00 00:00:00:00 00:00:04:29"), "{text}");
        assert!(text.contains("002  AX       V     C        00:00:00:00 00:00:05:00 00:00:04:29 00:00:09:29"), "{text}");
        // Frames 50 to 100 of a 10 s file, backwards.
        let mut tl = Timeline::default();
        tl.place(Kind::Video, 0, Clip { src_in: 6 * SEC, src_out: 8 * SEC, rate: Rate { speed: -1.0, from: 10 * SEC, ..Rate::default() }, ..Clip::default() });
        let text = write("", &tl.video[0], Fps(25, 1), |_| String::new(), |_| false);
        assert!(text.contains("00:00:02:00 00:00:04:00 00:00:00:00 00:00:02:00") && text.contains("-25.0"), "{text}");
    }
}
