//! Titles: text drawn with Windows' own fonts (GDI, at twice the size and scaled down for smooth edges), with
//! outline, shadow and a box behind it. Lengths are in units of the picture's height.

use std::sync::{Arc, LazyLock, Mutex};

use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{COLORREF, LPARAM, SIZE};
use windows::Win32::Graphics::Gdi::*;

use crate::comp::{Img, blur, par_rows};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Align {
    /// `center` is the text's left edge, middle or right edge.
    Left,
    Center,
    Right,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Text {
    /// `{time}` shows the clip's running time; `{timecode}` that as hours to frames, where `rate` is set.
    pub text: String,
    pub font: String,
    pub bold: bool,
    pub italic: bool,
    pub align: Align,
    pub center: [f32; 2],
    pub size: f32,
    /// Extra space between letters, in letter heights; line distance, in letter heights.
    pub tracking: f32,
    pub leading: f32,
    pub color: [f32; 4],
    pub opacity: f32,
    /// How much of the text is written, 0..1.
    pub write_on: f32,
    pub outline: f32,
    pub outline_color: [f32; 4],
    pub shadow: f32,
    pub shadow_color: [f32; 4],
    /// Space around the text inside its box; the box only shows when its colour isn't clear.
    pub padding: f32,
    pub box_color: [f32; 4],
    /// Longer lines go on in the next one: how wide they may get, in picture widths. 0: as long as they are.
    pub wrap: f32,
    /// A caption that does more than stand there, and its times: its start, that of each word, and its end.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub look: Option<crate::caption::Look>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub times: Vec<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rate: Option<crate::monitor::Fps>,
}

/// How captions look at first.
pub fn captions() -> Text {
    Text { text: String::new(), size: 0.05, center: [0.5, 0.88], outline: 0.0035, wrap: 0.9, ..Text::default() }
}

impl Default for Text {
    fn default() -> Self {
        Self {
            text: "Title".into(),
            font: "Segoe UI".into(),
            bold: false,
            italic: false,
            align: Align::Center,
            center: [0.5, 0.5],
            size: 0.1,
            tracking: 0.0,
            leading: 1.25,
            color: [1.0; 4],
            opacity: 1.0,
            write_on: 1.0,
            outline: 0.0,
            outline_color: [0.0, 0.0, 0.0, 1.0],
            shadow: 0.0,
            shadow_color: [0.0, 0.0, 0.0, 0.8],
            padding: 0.02,
            box_color: [0.0; 4],
            wrap: 0.0,
            look: None,
            times: Vec::new(),
            rate: None,
        }
    }
}

/// Coverage (0..1) of a block of text, with `pad` pixels of room around it for the outline.
pub struct Mask {
    pub w: usize,
    pub h: usize,
    pub pad: usize,
    pub fill: Vec<f32>,
    /// The letters grown by the outline's width; empty without one.
    pub outline: Vec<f32>,
    /// All of it blurred, for a soft shadow; empty without one.
    pub soft: Vec<f32>,
    /// The layers' own size: letters too large to draw are drawn smaller, and shown `k` times bigger.
    own: [usize; 2],
    k: f32,
}

impl Mask {
    /// `v` (one of its layers) between the pixels.
    pub fn at(&self, v: &[f32], x: f32, y: f32) -> f32 {
        let (x, y) = if self.k == 1.0 { (x, y) } else { ((x + 0.5) / self.k - 0.5, (y + 0.5) / self.k - 0.5) };
        let [w, h] = self.own;
        let (xi, yi) = (x.floor(), y.floor());
        let g = |dx: f32, dy: f32| {
            let (a, b) = (xi + dx, yi + dy);
            if a < 0.0 || b < 0.0 || a >= w as f32 || b >= h as f32 { 0.0 } else { v[b as usize * w + a as usize] }
        };
        let (fx, fy) = (x - xi, y - yi);
        (g(0.0, 0.0) * (1.0 - fx) + g(1.0, 0.0) * fx) * (1.0 - fy) + (g(0.0, 1.0) * (1.0 - fx) + g(1.0, 1.0) * fx) * fy
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

/// The largest letters, and the widest line, drawn (at twice the size), and the most pixels a block of text has.
const MAX: i32 = 6000;
const WIDE: i32 = 32_000;
const MOST: usize = 32_000_000;

// Twice the size, scaled down after: smoother than GDI's own smoothing.
const SCALE: f32 = 2.0;

/// The size to draw letters of `px` pixels at, and how many times bigger to show them.
fn drawn(px: f32) -> (f32, f32) {
    let k = (px * SCALE / (MAX as f32 / 2.0)).max(1.0);
    (px / k, k)
}

/// Does `f` with the text's font, `size` high.
fn with_font<R>(t: &Text, size: f32, f: impl FnOnce(HDC) -> Option<R>) -> Option<R> {
    unsafe {
        let dc = CreateCompatibleDC(None);
        if dc.is_invalid() {
            return None;
        }
        let mut lf = LOGFONTW { lfHeight: -(size as i32), lfWeight: if t.bold { 700 } else { 400 }, lfItalic: t.italic as u8, lfQuality: ANTIALIASED_QUALITY, lfCharSet: DEFAULT_CHARSET, ..Default::default() };
        for (d, s) in lf.lfFaceName.iter_mut().take(31).zip(wide(&t.font)) {
            *d = s;
        }
        let font = CreateFontIndirectW(&lf);
        let old_font = SelectObject(dc, font.into());
        SetTextCharacterExtra(dc, (t.tracking * size) as i32);
        let r = f(dc);
        SelectObject(dc, old_font);
        let _ = DeleteObject(font.into());
        let _ = DeleteDC(dc);
        r
    }
}

fn width(dc: HDC, l: &str) -> i32 {
    let mut s = SIZE::default();
    let _ = unsafe { GetTextExtentPoint32W(dc, &wide(l), &mut s) };
    s.cx
}

/// A line of a caption: how wide it is, and its words with their number, place and width.
pub struct Line {
    pub width: f32,
    pub words: Vec<(usize, String, f32, f32)>,
}

/// Where the words of `lines` go when no line may be wider than `room` pixels (0: any width).
// shortcut: measured again for every frame (well under a millisecond); remember it if long texts show up in profiles.
pub fn layout(t: &Text, px: f32, room: usize, lines: &[Vec<(usize, String)>]) -> Vec<Line> {
    let (px, k) = drawn(px);
    let size = (px * SCALE).round().clamp(2.0, MAX as f32 / 2.0);
    let all = with_font(t, size, |dc| {
        let mut out = Vec::new();
        for words in lines {
            let (mut line, mut shown) = (Line { width: 0.0, words: Vec::new() }, String::new());
            for (n, w) in words {
                let own = width(dc, w) as f32 / SCALE * k;
                let mut x = if shown.is_empty() { 0.0 } else { width(dc, &format!("{shown} ")) as f32 / SCALE * k };
                if room > 0 && !shown.is_empty() && x + own > room as f32 {
                    out.push(std::mem::replace(&mut line, Line { width: 0.0, words: Vec::new() }));
                    shown.clear();
                    x = 0.0;
                }
                shown = if shown.is_empty() { w.clone() } else { format!("{shown} {w}") };
                line.width = x + own;
                line.words.push((*n, w.clone(), x, own));
            }
            out.push(line);
        }
        Some(out)
    });
    all.unwrap_or_default()
}

fn draw(t: &Text, px: f32, outline: usize, room: usize, soft: usize) -> Option<Mask> {
    let scale = SCALE;
    let size = (px * scale).round().clamp(2.0, MAX as f32 / 2.0);
    let mut m = with_font(t, size, |dc| unsafe {
        let width = |l: &str| width(dc, l);
        let mut lines: Vec<String> = Vec::new();
        for l in t.text.lines() {
            let mut line = l.to_string();
            if room > 0 && width(l) > (room as f32 * scale) as i32 {
                line.clear();
                for word in l.split_whitespace() {
                    let more = if line.is_empty() { word.into() } else { format!("{line} {word}") };
                    if !line.is_empty() && width(&more) > (room as f32 * scale) as i32 {
                        lines.push(std::mem::replace(&mut line, word.into()));
                    } else {
                        line = more;
                    }
                }
            }
            lines.push(line);
        }
        let total: usize = lines.iter().map(|l| l.chars().count()).sum();
        let mut left = (total as f32 * t.write_on.clamp(0.0, 1.0)).round() as usize;
        let widths: Vec<i32> = lines.iter().map(|l| width(l)).collect();
        let step = (size * t.leading.clamp(0.2, 5.0)) as i32;
        // Italics and tall letters reach outside their box a little.
        let pad = (outline as i32 + 2 + 3 * soft as i32) * scale as i32 + (size * 0.25) as i32;
        let pad = pad + pad % 2;
        let w = (widths.iter().copied().max().unwrap_or(0).max(1) + 2 * pad).clamp(2, WIDE) & !1;
        let h = ((step * (lines.len() as i32 - 1)).max(0) + (size * 1.35) as i32 + 2 * pad).clamp(2, ((MOST * 4 / w as usize) as i32).max((size * 1.35) as i32 + 2 * pad)) & !1;
        let mut m = Mask { w: w as usize / 2, h: h as usize / 2, pad: pad as usize / 2, fill: vec![0.0; w as usize / 2 * (h as usize / 2)], outline: Vec::new(), soft: Vec::new(), own: [w as usize / 2, h as usize / 2], k: 1.0 };
        let mut tm = TEXTMETRICW::default();
        let _ = GetTextMetricsW(dc, &mut tm);
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, COLORREF(0x00FF_FFFF));
        // Line by line, each in a bitmap of its own: one for a film's credits would be too large for Windows.
        let room = (size * 0.25) as i32 + 2;
        for (i, l) in lines.iter().enumerate() {
            let x = match t.align {
                Align::Left => pad,
                Align::Center => (w - widths[i]) / 2,
                Align::Right => w - pad - widths[i],
            };
            let y = pad + i as i32 * step;
            // Laid out as the whole line, so letters don't shift while they're being written.
            let shown: String = l.chars().take(left).collect();
            left -= shown.chars().count();
            if shown.trim().is_empty() || y - room >= h {
                continue;
            }
            // Where its bitmap lies in the block: on whole pixels of the smaller mask.
            let (ox, oy) = ((x - room) & !1, (y - room) & !1);
            let lh = (tm.tmHeight.max((size * 1.35) as i32) + 2 * room + 3) & !1;
            let full = (widths[i] + 2 * room + 3) & !1;
            let most = WIDE.min(MOST as i32 * 2 / lh) & !1;
            // Very large letters in pieces side by side.
            for (ox, lw) in (0..full).step_by(most as usize).map(|d| (ox + d, (full - d).min(most))).filter(|p| p.0 < w && p.0 + p.1 > 0) {
                let info = BITMAPINFO { bmiHeader: BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: lw, biHeight: -lh, biPlanes: 1, biBitCount: 32, ..Default::default() }, ..Default::default() };
                let mut bits = std::ptr::null_mut();
                let bmp = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0).ok().filter(|_| !bits.is_null())?;
                let old = SelectObject(dc, bmp.into());
                let _ = TextOutW(dc, x - ox, y - oy, &wide(&shown));
                let _ = GdiFlush();
                let (lw, lh) = (lw as usize, lh as usize);
                let data = std::slice::from_raw_parts(bits as *const u8, lw * lh * 4);
                for by in 0..lh / 2 {
                    let Some(row) = usize::try_from(oy / 2 + by as i32).ok().filter(|r| *r < m.h) else { continue };
                    for bx in 0..lw / 2 {
                        let Some(col) = usize::try_from(ox / 2 + bx as i32).ok().filter(|c| *c < m.w) else { continue };
                        let v = [(0, 0), (1, 0), (0, 1), (1, 1)].iter().map(|(dx, dy)| data[((by * 2 + dy) * lw + bx * 2 + dx) * 4] as f32).sum::<f32>() / 1020.0;
                        let o = &mut m.fill[row * m.w + col];
                        *o = o.max(v);
                    }
                }
                SelectObject(dc, old);
                let _ = DeleteObject(bmp.into());
            }
        }
        Some(m)
    })?;
    if outline > 0 {
        m.outline = grow(&m.fill, m.w, m.h, outline);
    }
    if soft > 0 {
        let solid = if outline > 0 { &m.outline } else { &m.fill };
        let all = Img { w: m.w, h: m.h, px: solid.iter().map(|v| [*v; 4]).collect() };
        m.soft = blur(&all, soft, soft).px.into_iter().map(|p| p[0]).collect();
    }
    Some(m)
}

/// Coverage grown by a disc of radius `r`.
fn grow(src: &[f32], w: usize, h: usize, r: usize) -> Vec<f32> {
    let mut out = vec![[0f32; 4]; w * h];
    let r = r as isize;
    // For each row of the disc, a sliding maximum would be faster; this is only run when the text changes.
    let spans: Vec<(isize, isize)> = (-r..=r).map(|dy| (dy, ((r * r - dy * dy) as f32).sqrt() as isize)).collect();
    par_rows(&mut out, w, |y, row| {
        for (dy, half) in &spans {
            let Some(line) = usize::try_from(y as isize + dy).ok().filter(|y| *y < h).map(|y| &src[y * w..][..w]) else { continue };
            for (x, &v) in line.iter().enumerate().filter(|(_, v)| **v > 0.0) {
                for o in &mut row[x.saturating_sub(*half as usize)..(x + *half as usize + 1).min(w)] {
                    o[0] = o[0].max(v);
                }
            }
        }
    });
    out.into_iter().map(|p| p[0]).collect()
}

type Memo = Vec<((String, String), Arc<Mask>)>;

/// The text's mask, remembered: most frames of a title show the same letters.
pub fn mask(t: &Text, px: f32, outline: usize, room: usize, soft: usize) -> Option<Arc<Mask>> {
    static MEMO: LazyLock<Mutex<Memo>> = LazyLock::new(Default::default);
    let key = (t.text.clone(), format!("{} {} {} {:?} {} {} {} {px} {outline} {room} {soft}", t.font, t.bold, t.italic, t.align, t.tracking, t.leading, t.write_on));
    if let Some((_, m)) = MEMO.lock().unwrap().iter().find(|(k, _)| *k == key) {
        return Some(m.clone());
    }
    let (small, k) = drawn(px);
    let less = |v: usize| (v as f32 / k).ceil() as usize;
    let mut m = draw(t, small, less(outline), less(room), less(soft))?;
    if k > 1.0 {
        m.k = k;
        [m.w, m.h, m.pad] = [m.w, m.h, m.pad].map(|v| (v as f32 * k).round() as usize);
    }
    let m = Arc::new(m);
    let mut memo = MEMO.lock().unwrap();
    // Captions are remembered by the word. Animated titles make another one for each frame, large ones in 4K.
    let bytes = |m: &Mask| 4 * (m.fill.len() + m.outline.len() + m.soft.len());
    let mut all = bytes(&m) + memo.iter().map(|m| bytes(&m.1)).sum::<usize>();
    while !memo.is_empty() && (memo.len() >= 256 || all > 128 << 20) {
        all -= bytes(&memo.remove(0).1);
    }
    memo.push((key, m.clone()));
    Some(m)
}

/// The text at one moment (in its clip's source time): only captions change with it.
pub fn render_at(text: &Text, t: i64, w: usize, h: usize) -> Img {
    match &text.look {
        Some(l) => crate::caption::render(text, l, t, w, h),
        None => render(text, w, h),
    }
}

/// The text on a transparent picture of `w`×`h`.
pub fn render(t: &Text, w: usize, h: usize) -> Img {
    let mut out = Img::new(w, h);
    if t.text.trim().is_empty() || w == 0 || h == 0 || !(t.size * h as f32 >= 1.0) {
        return out;
    }
    let hf = h as f32;
    let outline = (t.outline.clamp(0.0, 0.1) * hf).round() as usize;
    let Some(m) = mask(t, (t.size.min(3.0) * hf).round(), outline, (t.wrap.max(0.0) * w as f32) as usize, 0) else { return out };
    // The block's top left corner on the picture.
    let inner = (m.w - 2 * m.pad) as f32;
    let x0 = t.center[0] * w as f32 - m.pad as f32 - inner * [0.0, 0.5, 1.0][t.align as usize];
    let y0 = t.center[1] * hf - m.h as f32 / 2.0;
    let at = |v: &[f32], x: f32, y: f32| m.at(v, x - x0, y - y0);
    let pre = |c: [f32; 4], k: f32| [c[0] * c[3] * k, c[1] * c[3] * k, c[2] * c[3] * k, c[3] * k];
    let over = |a: [f32; 4], b: [f32; 4]| std::array::from_fn(|i| a[i] + b[i] * (1.0 - a[3]));
    let solid = if m.outline.is_empty() { &m.fill } else { &m.outline };
    let shadow = (t.shadow > 0.0).then(|| {
        let d = t.shadow.min(0.2) * hf;
        let mut s = Img::new(w, h);
        par_rows(&mut s.px, w, |y, row| row.iter_mut().enumerate().for_each(|(x, p)| *p = [at(solid, x as f32 - d, y as f32 - d); 4]));
        let r = (d * 0.4).round() as usize;
        blur(&s, r, r)
    });
    let pad = t.padding.clamp(0.0, 0.5) * hf;
    let (bx, by) = ((x0 + m.pad as f32 - pad, x0 + (m.w - m.pad) as f32 + pad), (y0 + m.pad as f32 - pad, y0 + (m.h - m.pad) as f32 + pad));
    // Nothing is drawn further out than this: the letters, their box and the soft shadow.
    let far = pad + if shadow.is_some() { t.shadow.min(0.2) * hf * 3.0 } else { 0.0 } + 2.0;
    let (left, right) = ((x0 - far).clamp(0.0, w as f32) as usize, (x0 + m.w as f32 + far).clamp(0.0, w as f32) as usize);
    par_rows(&mut out.px, w, |y, row| {
        if (y as f32) < y0 - far || y as f32 > y0 + m.h as f32 + far {
            return;
        }
        for (x, p) in row.iter_mut().enumerate().take(right).skip(left) {
            let (xf, yf) = (x as f32, y as f32);
            let mut c = [0.0; 4];
            if t.box_color[3] > 0.0 && (bx.0..bx.1).contains(&xf) && (by.0..by.1).contains(&yf) {
                c = pre(t.box_color, 1.0);
            }
            if let Some(s) = &shadow {
                c = over(pre(t.shadow_color, s.px[y * w + x][3]), c);
            }
            if !m.outline.is_empty() {
                c = over(pre(t.outline_color, at(&m.outline, xf, yf)), c);
            }
            c = over(pre(t.color, at(&m.fill, xf, yf)), c);
            *p = c.map(|v| v * t.opacity.clamp(0.0, 1.0));
        }
    });
    out
}

/// Where the whole text sits: left, top, right, bottom, 0..1 of a picture this many times as wide as it's high.
pub fn area(t: &Text, aspect: f32) -> Option<[f32; 4]> {
    let h = 540.0; // any size will do; always the same one keeps the memo small
    let all = Text { write_on: 1.0, ..t.clone() };
    let m = mask(&all, (t.size.clamp(0.01, 3.0) * h).round(), 0, (t.wrap.max(0.0) * aspect * h) as usize, 0).filter(|_| !t.text.trim().is_empty())?;
    let (w, half) = ((m.w - 2 * m.pad) as f32 / h, (m.h - 2 * m.pad) as f32 / h / 2.0);
    let x = t.center[0] - w * [0.0, 0.5, 1.0][t.align as usize] / aspect;
    Some([x, t.center[1] - half, x + w / aspect, t.center[1] + half])
}

/// The names of the installed fonts, read once.
pub fn fonts() -> &'static [String] {
    static FONTS: LazyLock<Vec<String>> = LazyLock::new(|| {
        unsafe extern "system" fn each(lf: *const LOGFONTW, _: *const TEXTMETRICW, _: u32, out: LPARAM) -> i32 {
            let (lf, out) = unsafe { (&*lf, &mut *(out.0 as *mut Vec<String>)) };
            let n = lf.lfFaceName.iter().position(|c| *c == 0).unwrap_or(32);
            let name = String::from_utf16_lossy(&lf.lfFaceName[..n]);
            if !name.starts_with('@') {
                out.push(name); // the @ ones are for vertical writing
            }
            1
        }
        let mut out: Vec<String> = Vec::new();
        unsafe {
            let dc = CreateCompatibleDC(None);
            let lf = LOGFONTW { lfCharSet: DEFAULT_CHARSET, ..Default::default() };
            EnumFontFamiliesExW(dc, &lf, Some(each), LPARAM(&mut out as *mut _ as isize), 0);
            let _ = DeleteDC(dc);
        }
        out.sort();
        out.dedup();
        out
    });
    &FONTS
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Where the picture has any of the text: (left, right, top, bottom), and how much of it there is.
    fn extent(i: &Img) -> ([usize; 4], f32) {
        let on: Vec<(usize, usize)> = (0..i.px.len()).filter(|&k| i.px[k][3] > 0.3).map(|k| (k % i.w, k / i.w)).collect();
        let (xs, ys) = (on.iter().map(|p| p.0), on.iter().map(|p| p.1));
        ([xs.clone().min().unwrap_or(0), xs.max().unwrap_or(0), ys.clone().min().unwrap_or(0), ys.max().unwrap_or(0)], i.px.iter().map(|p| p[3]).sum())
    }

    /// Only the pixels near the text are worked out: a big shadow and box must still be whole.
    #[test]
    fn shadows_and_boxes_are_not_cut_off() {
        let t = Text { text: "Hi".into(), size: 0.15, shadow: 0.05, box_color: [1.0; 4], padding: 0.1, ..Text::default() };
        let i = render(&t, 640, 360);
        // Along the middle row and column the picture falls to nothing smoothly, or ends with the box.
        let alone = render(&Text { box_color: [0.0; 4], ..t }, 640, 360);
        for (a, step, n) in [(180 * 640, 1, 640), (320, 640, 360)] {
            let line: Vec<f32> = (0..n).map(|k| alone.px[a + k * step][3]).collect();
            let first = line.iter().position(|v| *v > 0.0).unwrap();
            let last = line.iter().rposition(|v| *v > 0.0).unwrap();
            assert!(first > 0 && last + 1 < n && line[first] < 0.1 && line[last] < 0.1, "{} {}", line[first], line[last]);
        }
        assert!(i.px[180 * 640 + 320][3] > 0.99);
    }

    /// A film's credits and a long crawl in 4K, whole.
    #[test]
    fn long_texts_are_not_cut_off() {
        let (w, h) = (3840, 2160);
        let credits = Text { text: vec!["MMMM"; 70].join("\n"), size: 0.05, leading: 1.25, ..Text::default() };
        let m = mask(&credits, 0.05 * h as f32, 0, 0, 0).unwrap();
        let ink = |rows: std::ops::Range<usize>| m.fill[rows.start * m.w..rows.end * m.w].iter().sum::<f32>();
        // 69 lines are 135 pixels further down than the first.
        assert!(m.h > 69 * 135 && ink(0..200) > 0.9 * ink(m.h - 200..m.h) && ink(0..200) < 1.1 * ink(m.h - 200..m.h) && ink(0..200) > 1000.0, "{}", m.h);
        let crawl = Text { text: "M".repeat(60), size: 0.05, bold: true, ..Text::default() };
        let m = mask(&crawl, 0.05 * h as f32, 0, 0, 0).unwrap();
        let side = |cols: std::ops::Range<usize>| (0..m.h).map(|y| m.fill[y * m.w..][cols.clone()].iter().sum::<f32>()).sum::<f32>();
        assert!(m.w > w && side(0..200) > 1000.0 && side(m.w - 200..m.w) > 1000.0, "{}", m.w);
        // Letters three quarters of the frame high.
        let huge = render(&Text { text: "M".repeat(15), size: 0.75, bold: true, ..Text::default() }, w, h);
        let ink = |x: usize| (0..h).map(|y| huge.px[y * w + x..][..w / 4].iter().map(|p| p[3]).sum::<f32>()).sum::<f32>();
        assert!(ink(3 * w / 4) > 0.5 * ink(0) && ink(0) > 0.5 * ink(3 * w / 4) && ink(0) > 100_000.0, "{} {}", ink(0), ink(3 * w / 4));
    }

    /// Letters too large for Windows to draw come out as large as in a smaller picture.
    #[test]
    fn huge_letters_keep_their_size() {
        for look in [None, Some(crate::caption::Look::default())] {
            let t = Text { text: "HE".into(), size: 0.9, look, ..Text::default() };
            let ([a, b], [c, d]) = [(960, 540), (3840, 2160)].map(|(w, h)| extent(&render_at(&t, 0, w, h)).0).map(|e| [[e[0], e[1]], [e[2], e[3]]]).into();
            assert!((0..2).all(|i| (a[i] * 4).abs_diff(c[i]) < 24 && (b[i] * 4).abs_diff(d[i]) < 24), "{a:?} {b:?} in 540p, {c:?} {d:?} in 4K");
        }
    }

    #[test]
    fn text_is_drawn_where_and_how_it_should_be() {
        assert!(fonts().iter().any(|f| f == "Segoe UI"));
        let t = Text { text: "HELLO".into(), size: 0.3, bold: true, ..Text::default() };
        let (mid, ink) = extent(&render(&t, 640, 360));
        assert!(((mid[0] + mid[1]) as i32 / 2 - 320).abs() < 8 && ((mid[2] + mid[3]) as i32 / 2 - 180).abs() < 30, "centred: {mid:?}");
        assert!((60..110).contains(&(mid[3] - mid[2])), "capital letters of a 108 px font: {mid:?}");
        let left = extent(&render(&Text { align: Align::Left, center: [0.1, 0.5], ..t.clone() }, 640, 360)).0;
        assert!((60..85).contains(&left[0]), "{left:?}");
        // Half written: the same letters in the same place, just fewer.
        let (part, some) = extent(&render(&Text { write_on: 0.4, ..t.clone() }, 640, 360));
        assert!(part[0].abs_diff(mid[0]) <= 1 && part[1] < mid[1] - 40 && some < ink * 0.6, "{part:?}");
        // Too long for its width: it goes on below, and one word by itself is left whole.
        let long = Text { text: "HELLO HELLO HELLO".into(), size: 0.12, wrap: 0.6, ..t.clone() };
        let (wrapped, straight) = (extent(&render(&long, 640, 360)).0, extent(&render(&Text { wrap: 0.0, ..long.clone() }, 640, 360)).0);
        assert!(wrapped[1] - wrapped[0] <= 384 && wrapped[3] - wrapped[2] > straight[3] - straight[2] + 30 && straight[1] - straight[0] > 384, "{wrapped:?} {straight:?}");
        assert_eq!(render(&Text { wrap: 0.05, ..t.clone() }, 640, 360).px, render(&t, 640, 360).px);
        // Two lines, an outline and a box each cover more.
        let two = extent(&render(&Text { text: "HELLO\nHELLO".into(), size: 0.2, ..t.clone() }, 640, 360)).0;
        assert!(two[3] - two[2] > 100);
        assert!(extent(&render(&Text { outline: 0.02, ..t.clone() }, 640, 360)).1 > ink * 1.3);
        assert!(extent(&render(&Text { shadow: 0.03, ..t.clone() }, 640, 360)).1 > ink * 1.2);
        let boxed = render(&Text { box_color: [0.0, 0.0, 1.0, 1.0], ..t.clone() }, 640, 360);
        assert!(extent(&boxed).1 > ink * 1.8 && boxed.px.iter().any(|p| *p == [0.0, 0.0, 1.0, 1.0]));
        // Odd input never panics.
        for text in ["", " \n ", "🎬 é 漢字", &"w".repeat(5000)] {
            for size in [0.0, 0.001, 0.3, 50.0, f32::NAN] {
                let o = render(&Text { text: text.into(), size, outline: 0.05, tracking: -2.0, ..Text::default() }, 64, 36);
                assert!(o.px.iter().flatten().all(|v| v.is_finite()));
            }
        }
    }
}
