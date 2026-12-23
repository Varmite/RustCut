//! Captions that follow the voice: the word being said stands out, words come in as they're said, and the box
//! behind them can be round. Drawn word by word, each word's letters being remembered by `text.rs`.

use serde::{Deserialize, Serialize};

use crate::comp::{Img, par_rows};
use crate::text::{Align, Text, layout, mask};
use crate::timeline::SEC;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Case {
    AsWritten,
    Upper,
    Lower,
}

/// Which words are on screen.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Show {
    All,
    /// Each from when it's said.
    Grow,
    /// Only the one being said.
    One,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Enter {
    None,
    Fade,
    Pop,
    Rise,
    Drop,
    Slide,
}

/// What a caption does beyond being a text. Lengths are in picture heights, as in `Text`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Look {
    pub case: Case,
    /// Without full stops, commas and such.
    pub bare: bool,
    pub show: Show,
    /// The word being said: its colour, a box behind it, a line under it, and its size (1 = like the others).
    pub mark: bool,
    pub mark_color: [f32; 4],
    pub chip: bool,
    pub chip_color: [f32; 4],
    pub underline: bool,
    pub grow: f32,
    /// Words that were said keep all that but the size and the box.
    pub keep: bool,
    /// How much of the other words shows, 0..1.
    pub others: f32,
    /// How the caption comes in (or each word, while they come one by one), whether it leaves that way too, and how
    /// many seconds that takes.
    pub enter: Enter,
    pub leave: bool,
    pub secs: f32,
    /// How round the boxes are (0..1), and whether each line has its own.
    pub round: f32,
    pub each_line: bool,
    /// How soft the shadow is. With no distance it's a glow.
    pub soft: f32,
}

impl Default for Look {
    fn default() -> Self {
        Self {
            case: Case::AsWritten,
            bare: false,
            show: Show::All,
            mark: false,
            mark_color: [1.0, 0.85, 0.2, 1.0],
            chip: false,
            chip_color: [0.9, 0.25, 0.2, 1.0],
            underline: false,
            grow: 1.0,
            keep: false,
            others: 1.0,
            enter: Enter::None,
            leave: false,
            secs: 0.2,
            round: 0.0,
            each_line: false,
            soft: 0.0,
        }
    }
}

/// Styles to begin with.
pub fn presets() -> Vec<(&'static str, Text)> {
    let base = |size: f32, y: f32| Text { size, center: [0.5, y], bold: true, ..crate::text::captions() };
    let black = |a: f32| [0.0, 0.0, 0.0, a];
    vec![
        ("Classic", crate::text::captions()),
        ("Rounded Box", Text { outline: 0.0, box_color: black(0.75), padding: 0.012, look: Some(Look { round: 0.6, each_line: true, ..Look::default() }), ..crate::text::captions() }),
        ("Word Pop", Text { outline: 0.007, look: Some(Look { case: Case::Upper, mark: true, grow: 1.08, enter: Enter::Pop, ..Look::default() }), ..base(0.075, 0.76) }),
        ("Highlighter", Text { outline: 0.0, shadow: 0.003, look: Some(Look { chip: true, round: 0.5, soft: 0.004, enter: Enter::Fade, secs: 0.12, ..Look::default() }), ..base(0.065, 0.8) }),
        ("Karaoke", Text { look: Some(Look { mark: true, mark_color: [0.3, 0.85, 1.0, 1.0], keep: true, others: 0.6, enter: Enter::Fade, leave: true, ..Look::default() }), ..base(0.06, 0.85) }),
        ("One Word", Text { outline: 0.008, look: Some(Look { case: Case::Upper, bare: true, show: Show::One, enter: Enter::Pop, secs: 0.12, ..Look::default() }), ..base(0.13, 0.62) }),
        ("Word by Word", Text { shadow: 0.004, look: Some(Look { show: Show::Grow, enter: Enter::Rise, soft: 0.006, ..Look::default() }), ..base(0.06, 0.83) }),
        ("Typewriter", Text { font: "Consolas".into(), bold: false, outline: 0.0, box_color: black(0.8), padding: 0.014, look: Some(Look { show: Show::Grow, underline: true, mark_color: [0.45, 0.95, 0.5, 1.0], ..Look::default() }), ..base(0.045, 0.87) }),
        ("Glow", Text { outline: 0.0, color: [1.0, 0.95, 1.0, 1.0], shadow_color: [0.75, 0.2, 1.0, 1.0], look: Some(Look { soft: 0.035, enter: Enter::Slide, leave: true, ..Look::default() }), ..base(0.065, 0.82) }),
        ("Underline", Text { shadow: 0.003, look: Some(Look { case: Case::Lower, bare: true, mark: true, mark_color: [1.0, 0.45, 0.35, 1.0], underline: true, ..Look::default() }), ..base(0.06, 0.84) }),
    ]
}

/// A word as it's shown.
fn dress(word: &str, look: &Look) -> String {
    let word = if look.bare { word.trim_matches(|c: char| ".,!?;:…\"“”-–—".contains(c)) } else { word };
    match look.case {
        Case::AsWritten => word.into(),
        Case::Upper => word.to_uppercase(),
        Case::Lower => word.to_lowercase(),
    }
}

/// How much of a pixel at `d` from the middle of a box (half its size `h`) the box covers. Corners are squircles.
fn covers(d: [f32; 2], h: [f32; 2], round: f32) -> f32 {
    let r = (round.clamp(0.0, 1.0) * h[0].min(h[1])).max(0.001);
    let [x, y] = std::array::from_fn(|i| d[i].abs() - h[i] + r);
    let out = if x > 0.0 && y > 0.0 { (x.powi(4) + y.powi(4)).sqrt().sqrt() } else { x.max(y) };
    (0.5 + r - out).clamp(0.0, 1.0)
}

/// A move and size change about `at`: how far in something is (0..1), as alpha, size and offset in letter heights.
fn entering(how: Enter, k: f32) -> (f32, f32, [f32; 2]) {
    let k = k.clamp(0.0, 1.0);
    let left = (1.0 - k).powi(3); // fast at first, then settling
    match how {
        Enter::None => (1.0, 1.0, [0.0; 2]),
        _ if k >= 1.0 => (1.0, 1.0, [0.0; 2]),
        Enter::Fade => (k, 1.0, [0.0; 2]),
        // A little too big before it settles.
        Enter::Pop => ((k * 3.0).min(1.0), 1.0 - 0.6 * left + 0.35 * (k * std::f32::consts::PI).sin() * k, [0.0; 2]),
        Enter::Rise => (k, 1.0, [0.0, 0.6 * left]),
        Enter::Drop => (k, 1.0, [0.0, -0.6 * left]),
        Enter::Slide => (k, 1.0, [-1.2 * left, 0.0]),
    }
}

/// The caption at time `t`, on a clear picture. `Text.times` holds when it begins, when each word does, and its end.
pub fn render(text: &Text, look: &Look, t: i64, w: usize, h: usize) -> Img {
    let mut out = Img::new(w, h);
    let hf = h as f32;
    let px = (text.size.min(3.0) * hf).round();
    if w == 0 || h == 0 || !(px >= 1.0) {
        return out;
    }
    // Lines as written; a word that is only a sign may have nothing left to show, but keeps its time.
    let mut lines: Vec<Vec<(usize, String)>> = Vec::new();
    let mut n = 0;
    for line in text.text.lines() {
        let all: Vec<&str> = line.split_whitespace().collect();
        lines.push(all.iter().enumerate().map(|(i, w)| (n + i, dress(w, look))).filter(|w| !w.1.is_empty()).collect());
        n += all.len();
    }
    if n == 0 {
        return out;
    }
    let (from, to) = (text.times.first().copied().unwrap_or(0), text.times.last().copied().unwrap_or(i64::MAX));
    let times = if text.times.len() == n + 2 { text.times[1..=n].to_vec() } else { vec![from; n] };
    // The word being said; the first until then.
    let now = times.iter().rposition(|&s| s <= t).unwrap_or(0);
    if look.show == Show::One {
        // One that is only a sign: what was said before it stays.
        let word = lines.iter().flatten().filter(|w| w.0 <= now).next_back().or(lines.iter().flatten().next()).cloned();
        lines = vec![word.into_iter().collect()];
    }
    lines.retain(|l| !l.is_empty());
    if lines.is_empty() {
        return out;
    }
    let secs = |a: i64, b: i64| (b - a) as f32 / SEC as f32;
    let span = look.secs.max(0.001);
    let came = |since: i64| secs(since, t) / span;

    let all = layout(text, px, (text.wrap.max(0.0) * w as f32) as usize, &lines);
    let step = px * text.leading.clamp(0.2, 5.0);
    let cell = px * 1.35;
    let height = step * (all.len() as f32 - 1.0) + cell;
    let wide = all.iter().map(|l| l.width).fold(0.0, f32::max);
    let side = [0.0, 0.5, 1.0][text.align as usize];
    let left = text.center[0] * w as f32 - wide * side;
    let top = text.center[1] * hf - height / 2.0;
    let middle = [left + wide / 2.0, top + height / 2.0];

    // The whole caption: coming in (unless its words do that) and leaving.
    let one_by_one = look.show != Show::All;
    let (mut alpha, mut size, mut off) = if one_by_one { (1.0, 1.0, [0.0; 2]) } else { entering(look.enter, came(from)) };
    if look.leave && to != i64::MAX && secs(t, to) < span {
        (alpha, size, off) = entering(look.enter, secs(t, to) / span);
    }
    alpha *= text.opacity.clamp(0.0, 1.0);
    let off = off.map(|v| v * px);

    let pad = text.padding.clamp(0.0, 0.5) * hf;
    let shadow = text.shadow.clamp(0.0, 0.2) * hf;
    // A shadow is always a little soft, as other titles' are.
    let (outline, soft) = ((text.outline.clamp(0.0, 0.1) * hf).round() as usize, (look.soft.clamp(0.0, 0.2) * hf / 2.0 + shadow * 0.4).round() as usize);
    let shaded = text.shadow_color[3] > 0.0 && (shadow > 0.0 || soft > 0);

    struct Glyphs {
        m: std::sync::Arc<crate::text::Mask>,
        /// Its top left corner and middle, how much of it shows, its size and where it has moved.
        at: [f32; 2],
        mid: [f32; 2],
        alpha: f32,
        size: f32,
        off: [f32; 2],
        color: [f32; 4],
    }
    /// Middle, half size, roundness and colour.
    type Plate = ([f32; 2], [f32; 2], f32, [f32; 4]);
    let (mut words, mut plates, mut chips, mut under): (Vec<Glyphs>, Vec<Plate>, Vec<Plate>, Vec<Plate>) = Default::default();
    let boxed = |x0: f32, x1: f32, y0: f32, y1: f32| ([(x0 + x1) / 2.0, (y0 + y1) / 2.0], [(x1 - x0) / 2.0 + pad, (y1 - y0) / 2.0 + pad], look.round, text.box_color);
    if text.box_color[3] > 0.0 && !look.each_line {
        plates.push(boxed(left, left + wide, top, top + height));
    }
    for (i, line) in all.iter().enumerate() {
        let (x0, y0) = (left + (wide - line.width) * side, top + step * i as f32);
        if text.box_color[3] > 0.0 && look.each_line {
            plates.push(boxed(x0, x0 + line.width, y0, y0 + cell));
        }
        for (k, word, x, ww) in &line.words {
            if look.show == Show::Grow && times[*k] > t {
                continue;
            }
            let Some(m) = mask(&Text { text: word.clone(), align: Align::Left, write_on: 1.0, ..text.clone() }, px, outline, 0, if shaded { soft } else { 0 }) else { continue };
            let (saying, said) = (*k == now || look.show == Show::One, *k <= now && look.keep);
            let marked = saying || said;
            let (a, s, o) = if one_by_one { entering(look.enter, came(times[*k])) } else { (1.0, 1.0, [0.0; 2]) };
            // The word being said grows and shrinks back softly.
            let swell = if saying && look.show != Show::One { 1.0 + (look.grow.clamp(0.2, 3.0) - 1.0) * (came(times[*k]) * (span / 0.08)).clamp(0.0, 1.0) } else { 1.0 };
            let mid = [x0 + x + ww / 2.0, y0 + cell / 2.0];
            words.push(Glyphs {
                at: [x0 + x - m.pad as f32, y0 - m.pad as f32],
                m,
                mid,
                alpha: a * if marked { 1.0 } else { look.others.clamp(0.0, 1.0) },
                size: s * swell,
                off: o.map(|v| v * px),
                color: if look.mark && marked { look.mark_color } else { text.color },
            });
            if look.chip && saying {
                let (cx, cy) = (ww / 2.0 + px * 0.16, px * 0.58);
                chips.push((mid, [cx, cy], look.round, look.chip_color));
            }
            if look.underline && marked {
                let y = y0 + px * 1.2;
                under.push(([mid[0], y], [ww / 2.0, (px * 0.045).max(0.5)], 1.0, if look.mark || look.show != Show::One { look.mark_color } else { text.color }));
            }
        }
    }
    let over = |a: [f32; 4], b: [f32; 4]| -> [f32; 4] { std::array::from_fn(|i| a[i] + b[i] * (1.0 - a[3])) };
    let pre = |c: [f32; 4], k: f32| [c[0] * c[3] * k, c[1] * c[3] * k, c[2] * c[3] * k, c[3] * k];
    // Where anything can be, so the rest of the picture isn't looked at.
    let mut room = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
    let mut reach = |x: f32, y: f32| {
        let p = [(x - middle[0]) * size + middle[0] + off[0], (y - middle[1]) * size + middle[1] + off[1]];
        room = [room[0].min(p[0]), room[1].min(p[1]), room[2].max(p[0]), room[3].max(p[1])];
    };
    for (c, h, ..) in plates.iter().chain(&chips).chain(&under) {
        reach(c[0] - h[0] - 2.0, c[1] - h[1] - 2.0);
        reach(c[0] + h[0] + 2.0, c[1] + h[1] + 2.0);
    }
    for g in &words {
        let to = |x: f32, y: f32| [(x - g.mid[0]) * g.size + g.mid[0] + g.off[0], (y - g.mid[1]) * g.size + g.mid[1] + g.off[1]];
        let (a, b) = (to(g.at[0], g.at[1]), to(g.at[0] + g.m.w as f32, g.at[1] + g.m.h as f32));
        reach(a[0] - 2.0, a[1] - 2.0);
        reach(b[0] + shadow + 2.0, b[1] + shadow + 2.0);
    }
    let [x0, y0, x1, y1] = [room[0].clamp(0.0, w as f32) as usize, room[1].clamp(0.0, hf) as usize, room[2].clamp(0.0, w as f32) as usize, room[3].clamp(0.0, hf) as usize];
    par_rows(&mut out.px, w, |y, row| {
        if y < y0 || y >= y1 {
            return;
        }
        for (x, p) in row.iter_mut().enumerate().take(x1).skip(x0) {
            let q = [(x as f32 - middle[0] - off[0]) / size + middle[0], (y as f32 - middle[1] - off[1]) / size + middle[1]];
            let on = |(at, half, round, _): &Plate| covers([q[0] - at[0], q[1] - at[1]], *half, *round);
            // Boxes that overlap make one, no darker there.
            let mut c = pre(text.box_color, plates.iter().map(on).fold(0.0, f32::max));
            chips.iter().for_each(|b| c = over(pre(b.3, on(b)), c));
            // Everybody's shadow and outline lie under everybody's letters, and don't add up where words meet.
            let (mut dark, mut line, mut ink) = (0f32, 0f32, [0f32; 4]);
            for g in &words {
                let r = [(q[0] - g.mid[0] - g.off[0]) / g.size + g.mid[0] - g.at[0], (q[1] - g.mid[1] - g.off[1]) / g.size + g.mid[1] - g.at[1]];
                if r[0] < -1.0 || r[1] < -1.0 || r[0] > g.m.w as f32 + shadow + 1.0 || r[1] > g.m.h as f32 + shadow + 1.0 {
                    continue;
                }
                if shaded {
                    let solid = if soft > 0 { &g.m.soft } else if g.m.outline.is_empty() { &g.m.fill } else { &g.m.outline };
                    dark = dark.max(g.m.at(solid, r[0] - shadow, r[1] - shadow) * g.alpha);
                }
                if !g.m.outline.is_empty() {
                    line = line.max(g.m.at(&g.m.outline, r[0], r[1]) * g.alpha);
                }
                ink = over(pre(g.color, g.m.at(&g.m.fill, r[0], r[1]) * g.alpha), ink);
            }
            c = over(pre(text.shadow_color, dark), c);
            c = over(pre(text.outline_color, line), c);
            c = over(ink, c);
            under.iter().for_each(|b| c = over(pre(b.3, on(b)), c));
            *p = c.map(|v| v * alpha);
        }
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sum(i: &Img, f: impl Fn(&[f32; 4]) -> f32) -> f32 {
        i.px.iter().map(f).sum()
    }

    fn at(look: Look, t: i64) -> Img {
        let text = Text { text: "Say it, now".into(), size: 0.2, center: [0.5, 0.5], outline: 0.0, times: vec![0, 0, SEC, 2 * SEC, 3 * SEC], look: Some(look), ..Text::default() };
        crate::text::render_at(&text, t, 480, 270)
    }

    #[test]
    fn words_follow_the_voice() {
        let red = |i: &Img| sum(i, |p| p[0] - p[1]);
        let ink = |i: &Img| sum(i, |p| p[3]);
        let plain = at(Look::default(), 0);
        // Word by word gives the picture the whole text gives.
        let whole = crate::text::render(&Text { text: "Say it, now".into(), size: 0.2, center: [0.5, 0.5], ..Text::default() }, 480, 270);
        let off = plain.px.iter().zip(&whole.px).map(|(a, b)| (a[3] - b[3]).abs()).sum::<f32>() / ink(&whole);
        assert!(off < 0.12, "{off}");

        // The spoken word has its colour, and only that one unless they keep it.
        let mark = Look { mark: true, mark_color: [1.0, 0.0, 0.0, 1.0], ..Look::default() };
        let each: Vec<f32> = [0, SEC, 2 * SEC].map(|t| red(&at(mark, t))).to_vec();
        assert!(each.iter().all(|&r| r > 100.0) && each[1] < each[0] && each[1] < each[2], "{each:?}");
        let kept = red(&at(Look { keep: true, ..mark }, 2 * SEC + 1));
        assert!((kept - each.iter().sum::<f32>()).abs() < 5.0, "{kept} {each:?}");

        // They come one by one, or alone in the middle.
        let grow: Vec<f32> = [0, SEC, 2 * SEC].map(|t| ink(&at(Look { show: Show::Grow, ..Look::default() }, t))).to_vec();
        assert!(grow.is_sorted() && (grow[2] - ink(&plain)).abs() < 1.0, "{grow:?}");
        let one = at(Look { show: Show::One, bare: true, ..Look::default() }, SEC + 5);
        let xs: Vec<usize> = (0..one.px.len()).filter(|&i| one.px[i][3] > 0.5).map(|i| i % 480).collect();
        let mid = (xs.iter().min().unwrap() + xs.iter().max().unwrap()) / 2;
        assert!((235..245).contains(&mid) && ink(&one) < ink(&plain) / 3.0, "{mid}");

        // In and out.
        for enter in [Enter::Fade, Enter::Pop, Enter::Rise, Enter::Drop, Enter::Slide] {
            let l = Look { enter, leave: true, secs: 0.4, ..Look::default() };
            let (first, mid, last) = (ink(&at(l, 0)), ink(&at(l, SEC)), ink(&at(l, 3 * SEC - SEC / 50)));
            assert!(first < 1.0 && last < mid * 0.3 && (mid - ink(&plain)).abs() < 1.0, "{enter:?}: {first} {mid} {last}");
        }
        // The size of the spoken word, dimmed others, capitals.
        assert!(ink(&at(Look { grow: 1.5, ..Look::default() }, SEC / 2)) > ink(&plain) * 1.2);
        assert!(ink(&at(Look { others: 0.0, ..Look::default() }, 0)) < ink(&plain) * 0.6);
        assert!(ink(&at(Look { case: Case::Upper, ..Look::default() }, 0)) > ink(&plain) * 1.1);
    }

    /// `cargo test --release caption_sheet -- --ignored --nocapture`: every style at four moments, and how long one takes at 1080p.
    #[test]
    #[ignore]
    fn caption_sheet() {
        let (w, h) = (480, 270);
        let all = presets();
        let mut sheet = Img::new(w * 4, h * all.len());
        let text = "Here is how you cut\na video, together!";
        let times = crate::speech::evenly(text, 0, 3 * SEC);
        for (i, (name, style)) in all.iter().enumerate() {
            let style = Text { text: text.into(), times: [vec![0], times.clone(), vec![3 * SEC]].concat(), ..style.clone() };
            let t = std::time::Instant::now();
            (0..10).for_each(|k| drop(crate::text::render_at(&style, SEC + k, 1920, 1080)));
            println!("{name}: {:.0} ms", t.elapsed().as_secs_f32() * 100.0);
            for (k, t) in [SEC / 12, SEC, SEC * 21 / 10, SEC * 295 / 100].into_iter().enumerate() {
                let p = crate::text::render_at(&style, t, w, h);
                for (j, c) in p.px.iter().enumerate() {
                    let (x, y) = (j % w, j / w);
                    let back = 0.25 + 0.25 * (x + y) as f32 / (w + h) as f32;
                    sheet.px[(i * h + y) * w * 4 + k * w + x] = [c[0] + back * 0.8 * (1.0 - c[3]), c[1] + back * (1.0 - c[3]), c[2] + back * 1.2 * (1.0 - c[3]), 1.0];
                }
            }
        }
        let out = std::env::temp_dir().join("rustcut-test").join("captions.png");
        let _ = std::fs::create_dir_all(out.parent().unwrap());
        crate::mf::init_thread().unwrap();
        crate::decode::save_picture(&out, sheet.w, sheet.h, &sheet.to_rgba()).unwrap();
        println!("{}", out.display());
    }
}
