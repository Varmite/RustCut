//! Finished frames made small without losing anything, so the render cache holds two to four times more in the same memory.
//! Each pixel is stored as its difference to the mean of the ones left of it and above it: usually one or two bytes instead of
//! four. Bands of rows are packed on their own, so all cores can work on one frame.

use crate::comp::par_chunks;
use crate::player::Frame;

const ROWS: usize = 32;

#[derive(PartialEq)]
pub struct Packed {
    width: usize,
    height: usize,
    on_gpu: bool,
    /// False: just the bytes, as it isn't an opaque picture.
    small: bool,
    parts: Vec<Box<[u8]>>,
}

impl Packed {
    pub fn new(f: &Frame) -> Self {
        let band = f.width * 4 * ROWS;
        if band > 0 && f.rgba.len() == f.width * f.height * 4 {
            let mut parts: Vec<Option<Box<[u8]>>> = vec![None; f.height.div_ceil(ROWS)];
            par_chunks(&mut parts, 1, |i, p| p[0] = pack(&f.rgba[i * band..f.rgba.len().min((i + 1) * band)], f.width));
            if let Some(parts) = parts.into_iter().collect() {
                return Self { width: f.width, height: f.height, on_gpu: f.on_gpu, small: true, parts };
            }
        }
        Self { width: f.width, height: f.height, on_gpu: f.on_gpu, small: false, parts: vec![f.rgba.clone().into()] }
    }

    pub fn bytes(&self) -> usize {
        self.parts.iter().map(|p| p.len()).sum()
    }

    pub fn frame(&self) -> Frame {
        let rgba = if self.small {
            let mut rgba = vec![0; self.width * self.height * 4];
            par_chunks(&mut rgba, self.width * 4 * ROWS, |i, rows| unpack(&self.parts[i], rows, self.width));
            rgba
        } else {
            self.parts[0].to_vec()
        };
        Frame { width: self.width, height: self.height, rgba, on_gpu: self.on_gpu }
    }
}

/// What the pixel at byte `i` is likely to be.
#[inline(always)]
fn guess(px: &[u8], i: usize, row: usize) -> [u8; 3] {
    let at = |j: usize| [px[j], px[j + 1], px[j + 2]];
    match (i % row >= 4, i >= row) {
        (true, true) => {
            let (l, u) = (at(i - 4), at(i - row));
            std::array::from_fn(|c| ((l[c] as u16 + u[c] as u16) / 2) as u8)
        }
        (true, false) => at(i - 4),
        (false, true) => at(i - row),
        _ => [0; 3],
    }
}

/// 00 rrggbb: differences of -2..1 · 01 nnnnnn: 1 to 64 pixels as guessed · 10, 110 and 111: bigger ones in 2, 3 and 4 bytes.
/// Red and blue count from how far off green is, as brightness changes all three. None if it isn't opaque.
fn pack(px: &[u8], w: usize) -> Option<Box<[u8]>> {
    let (row, mut out, mut run) = (w * 4, Vec::with_capacity(px.len() / 2), 0u8);
    for i in (0..px.len()).step_by(4) {
        if px[i + 3] != 255 {
            return None;
        }
        let p = guess(px, i, row);
        let g = px[i + 1].wrapping_sub(p[1]);
        let [r, b] = [px[i].wrapping_sub(p[0]).wrapping_sub(g), px[i + 2].wrapping_sub(p[2]).wrapping_sub(g)];
        if (r, g, b) == (0, 0, 0) {
            run += 1;
            if run == 64 {
                out.push(0x40 | 63);
                run = 0;
            }
            continue;
        }
        if run > 0 {
            out.push(0x40 | (run - 1));
            run = 0;
        }
        let near = |v: u8, by: u8| v.wrapping_add(by) < by * 2;
        if near(r, 2) && near(g, 2) && near(b, 2) {
            out.push(r.wrapping_add(2) << 4 | g.wrapping_add(2) << 2 | b.wrapping_add(2));
        } else if near(g, 32) && near(r, 8) && near(b, 8) {
            out.extend([0x80 | g.wrapping_add(32), r.wrapping_add(8) << 4 | b.wrapping_add(8)]);
        } else if near(r, 64) && near(g, 64) && near(b, 64) {
            let v = (g.wrapping_add(64) as u32) << 14 | (r.wrapping_add(64) as u32) << 7 | b.wrapping_add(64) as u32;
            out.extend([0xC0 | (v >> 16) as u8, (v >> 8) as u8, v as u8]);
        } else {
            out.extend([0xE0, r, g, b]);
        }
    }
    if run > 0 {
        out.push(0x40 | (run - 1));
    }
    Some(out.into())
}

fn unpack(mut from: &[u8], px: &mut [u8], w: usize) {
    let (row, mut run) = (w * 4, 0u8);
    let mut next = || {
        let (b, rest) = from.split_first().map_or((0, from), |(b, r)| (*b, r));
        from = rest;
        b
    };
    for i in (0..px.len()).step_by(4) {
        let mut d = [0u8; 3];
        if run > 0 {
            run -= 1;
        } else {
            let a = next();
            d = match a >> 6 {
                0 => [(a >> 4).wrapping_sub(2), (a >> 2 & 3).wrapping_sub(2), (a & 3).wrapping_sub(2)],
                1 => {
                    run = a & 63;
                    d
                }
                2 => {
                    let b = next();
                    [(b >> 4).wrapping_sub(8), (a & 63).wrapping_sub(32), (b & 15).wrapping_sub(8)]
                }
                _ if a < 0xE0 => {
                    let v = (a as u32 & 31) << 16 | (next() as u32) << 8 | next() as u32;
                    [v >> 7, v >> 14, v].map(|v| (v as u8 & 127).wrapping_sub(64))
                }
                _ => [next(), next(), next()],
            };
        }
        let (p, [r, g, b]) = (guess(px, i, row), d);
        px[i..i + 4].copy_from_slice(&[p[0].wrapping_add(r).wrapping_add(g), p[1].wrapping_add(g), p[2].wrapping_add(b).wrapping_add(g), 255]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_come_back_exactly() {
        let mut seed = 7u32;
        let mut noise = |n: u32| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 16) % n
        };
        for (w, h) in [(1, 1), (3, 70), (64, 33), (321, 65)] {
            for n in [1, 3, 20, 100, 256] {
                let rgba: Vec<u8> = (0..w * h).flat_map(|i| [(i % w) as u32, (i / w) as u32 * 2, 90].map(|v| (v + noise(n)) as u8).into_iter().chain([255])).collect();
                let f = Frame { width: w, height: h, rgba, on_gpu: true };
                let p = Packed::new(&f);
                let back = p.frame();
                assert!(p.small && back.rgba == f.rgba && (back.width, back.height, back.on_gpu) == (w, h, true), "{w}x{h} {n}");
            }
        }
        // Not opaque: kept as it is.
        let f = Frame { width: 2, height: 1, rgba: vec![1, 2, 3, 4, 5, 6, 7, 8], on_gpu: false };
        assert!(Packed::new(&f).frame().rgba == f.rgba);
        // One colour takes next to nothing.
        assert!(Packed::new(&Frame { width: 640, height: 360, rgba: [9, 8, 7, 255].repeat(640 * 360), on_gpu: false }).bytes() < 5000);
    }
}
