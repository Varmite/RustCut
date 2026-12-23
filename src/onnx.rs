//! Rewrites a neural network file (ONNX, a protobuf) as it's loaded: half precision, and a shorter memory. Both make
//! it far faster on a graphics card. The file on disk stays as published.

fn varint(b: &[u8], i: &mut usize) -> Option<u64> {
    let mut v = 0;
    for s in (0..64).step_by(7) {
        let c = *b.get(*i)?;
        *i += 1;
        v |= ((c & 127) as u64) << s;
        if c < 128 {
            return Some(v);
        }
    }
    None
}

fn put(out: &mut Vec<u8>, mut v: u64) {
    while v > 127 {
        out.push(v as u8 | 128);
        v >>= 7;
    }
    out.push(v as u8);
}

#[derive(Clone, Copy)]
enum Val<'a> {
    Int(u64),
    Bytes(&'a [u8]),
    /// Fixed width: 4 or 8 bytes.
    Fixed(&'a [u8]),
}

type Field<'a> = (u64, Val<'a>);

/// A message's fields: (number, value). None if it's damaged.
fn fields(b: &[u8]) -> Option<Vec<Field<'_>>> {
    let (mut i, mut out) = (0, Vec::new());
    while i < b.len() {
        let key = varint(b, &mut i)?;
        let mut take = |n: usize| {
            let s = b.get(i..i.checked_add(n)?)?;
            i += n;
            Some(s)
        };
        let v = match key & 7 {
            1 => Val::Fixed(take(8)?),
            5 => Val::Fixed(take(4)?),
            0 => Val::Int(varint(b, &mut i)?),
            2 => {
                let n = varint(b, &mut i)? as usize;
                let s = b.get(i..i.checked_add(n)?)?;
                i += n;
                Val::Bytes(s)
            }
            _ => return None,
        };
        out.push((key >> 3, v));
    }
    Some(out)
}

fn write(out: &mut Vec<u8>, (n, v): Field) {
    match v {
        Val::Int(v) => {
            put(out, n << 3);
            put(out, v);
        }
        Val::Bytes(b) => {
            put(out, n << 3 | 2);
            put(out, b.len() as u64);
            out.extend_from_slice(b);
        }
        Val::Fixed(b) => {
            put(out, n << 3 | if b.len() == 8 { 1 } else { 5 });
            out.extend_from_slice(b);
        }
    }
}

/// Copy message `b`, with `edit` giving the replacement for a field's bytes where it has one.
fn rebuild(b: &[u8], mut edit: impl FnMut(u64, &[u8]) -> Option<Option<Vec<u8>>>) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(b.len());
    for (n, v) in fields(b)? {
        match v {
            Val::Bytes(s) => match edit(n, s)? {
                Some(new) => write(&mut out, (n, Val::Bytes(&new))),
                None => write(&mut out, (n, v)),
            },
            _ => write(&mut out, (n, v)),
        }
    }
    Some(out)
}

/// f32 to IEEE half, to the nearest even; what's too big becomes the biggest there is, not infinity.
fn half(v: f32) -> u16 {
    let (sign, a) = ((v.to_bits() >> 16) as u16 & 0x8000, v.abs());
    if a.is_nan() {
        return sign | 0x7e00;
    }
    if a < 6.103_515_6e-5 {
        return sign | (a * 16_777_216.0).round_ties_even() as u16; // steps of 2^-24
    }
    let bits = a.min(65504.0).to_bits();
    let (keep, rest) = ((bits >> 13) - (112 << 10), bits & 0x1fff);
    sign | (keep + (rest > 0x1000 || rest == 0x1000 && keep & 1 == 1) as u32) as u16
}

const FLOAT: u64 = 1;
const FLOAT16: u64 = 10;

/// Tensor `b` in half precision (as it is, if it doesn't hold f32).
fn tensor(b: &[u8]) -> Option<Vec<u8>> {
    let f = fields(b)?;
    if !f.iter().any(|f| matches!(f, (2, Val::Int(FLOAT)))) {
        return Some(b.to_vec());
    }
    let (mut out, mut data) = (Vec::with_capacity(b.len() / 2 + 64), Vec::new());
    for (n, v) in f {
        match (n, v) {
            (2, _) => write(&mut out, (2, Val::Int(FLOAT16))),
            // The numbers, packed (4), one by one (4 again) or raw (9): all become raw.
            (4 | 9, Val::Bytes(s) | Val::Fixed(s)) => data.extend(s.chunks_exact(4).flat_map(|c| half(f32::from_le_bytes(c.try_into().unwrap())).to_le_bytes())),
            _ => write(&mut out, (n, v)),
        }
    }
    write(&mut out, (9, Val::Bytes(&data)));
    Some(out)
}

/// An input or output's description: name, type { tensor { element type, shape } }.
fn port(b: &[u8]) -> Option<Vec<u8>> {
    rebuild(b, |n, s| {
        if n != 2 {
            return Some(None);
        }
        rebuild(s, |n, s| {
            if n != 1 {
                return Some(None);
            }
            let mut out = Vec::new();
            for f in fields(s)? {
                write(&mut out, if matches!(f, (1, Val::Int(FLOAT))) { (1, Val::Int(FLOAT16)) } else { f });
            }
            Some(Some(out))
        })
        .map(Some)
    })
}

/// The network in half precision, inputs and outputs too. None if the file isn't understood.
pub fn to_half(model: &[u8]) -> Option<Vec<u8>> {
    let text = |fs: &[Field], k: u64| fs.iter().filter_map(|f| if let (n, Val::Bytes(b)) = f && *n == k { Some(b.to_vec()) } else { None }).collect::<Vec<_>>();
    rebuild(model, |n, graph| {
        if n != 7 {
            return Some(None);
        }
        // Resize takes its scales as f32 whatever the picture is.
        let mut keep: Vec<Vec<u8>> = Vec::new();
        for (n, v) in fields(graph)? {
            if let (1, Val::Bytes(b)) = (n, v) {
                let f = fields(b)?;
                if text(&f, 4).first().is_some_and(|op| op == b"Resize") {
                    keep.extend(text(&f, 1).into_iter().skip(1));
                }
            }
        }
        let mut out = Vec::with_capacity(graph.len() / 2);
        for (n, v) in fields(graph)? {
            let new = match (n, v) {
                (13, _) => continue, // notes on the types in between: worked out again on loading
                (1, Val::Bytes(b)) => {
                    let f = fields(b)?;
                    let (op, name) = (text(&f, 4).pop().unwrap_or_default(), text(&f, 2).into_iter().next().unwrap_or_default());
                    let cast = op == b"Cast";
                    if !cast && (!op.starts_with(b"Constant") || keep.contains(&name)) {
                        b.to_vec()
                    } else {
                        rebuild(b, |n, attribute| {
                            if n != 5 {
                                return Some(None);
                            }
                            let mut out = Vec::new();
                            for f in fields(attribute)? {
                                match f {
                                    (3, Val::Int(FLOAT)) if cast => write(&mut out, (3, Val::Int(FLOAT16))),
                                    (5, Val::Bytes(t)) => write(&mut out, (5, Val::Bytes(&tensor(t)?))),
                                    _ => write(&mut out, f),
                                }
                            }
                            Some(Some(out))
                        })?
                    }
                }
                (5, Val::Bytes(b)) if !text(&fields(b)?, 8).first().is_some_and(|n| keep.contains(n)) => tensor(b)?,
                (11 | 12, Val::Bytes(b)) => port(b)?,
                _ => {
                    write(&mut out, (n, v));
                    continue;
                }
            };
            write(&mut out, (n, Val::Bytes(&new)));
        }
        Some(Some(out))
    })
}

/// The memory network made for `frames` earlier frames, not 7. Only constants change, in place. None if they aren't
/// where they were in the version this was written for.
pub fn shorten(model: &mut [u8], frames: u64) -> Option<()> {
    let longs = |v: &[u64]| v.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>();
    let size = |f: u64| {
        let n = f * 4096 + 64; // padded to three bytes, so nothing moves
        vec![8, n as u8 & 127 | 128, (n >> 7) as u8 & 127 | 128, (n >> 14) as u8]
    };
    for (old, new, count) in [(longs(&[7 * 4096]), longs(&[frames * 4096]), 12), (longs(&[1, 1, 7, 1]), longs(&[1, 1, frames, 1]), 8), (size(7), size(frames), 2)] {
        // Skip fast: these all begin with a byte that's rare enough at the right place.
        let at: Vec<usize> = (0..model.len().saturating_sub(old.len())).filter(|&i| model[i] == old[0] && model[i + 1] == old[1] && model[i..i + old.len()] == old[..]).collect();
        if at.len() != count {
            return None;
        }
        at.into_iter().for_each(|i| model[i..i + new.len()].copy_from_slice(&new));
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_become_halves() {
        for (v, h) in [(0.0, 0), (1.0, 0x3c00), (-2.0, 0xc000), (0.1, 0x2e66), (65504.0, 0x7bff), (1e9, 0x7bff), (-1e9, 0xfbff), (5.960_464_5e-8, 1), (6.103_515_6e-5, 0x0400), (6.1e-5, 0x03ff), (1.000_488_3, 0x3c00), (1.001_464_8, 0x3c02), (2047.9, 0x6800)] {
            assert_eq!(half(v), h, "{v}");
        }
    }

    #[test]
    fn files_are_rewritten_and_damage_is_refused() {
        let msg = |f: &[Field]| {
            let mut o = Vec::new();
            f.iter().for_each(|f| write(&mut o, *f));
            o
        };
        let raw: Vec<u8> = [1.0f32, -2.0].iter().flat_map(|v| v.to_le_bytes()).collect();
        let t = |name: &'static [u8]| msg(&[(1, Val::Int(2)), (2, Val::Int(1)), (8, Val::Bytes(name)), (9, Val::Bytes(&raw))]);
        let resize = msg(&[(1, Val::Bytes(b"x")), (1, Val::Bytes(b"")), (1, Val::Bytes(b"scales")), (4, Val::Bytes(b"Resize"))]);
        let (a, s) = (t(b"weights"), t(b"scales"));
        let graph = msg(&[(1, Val::Bytes(&resize)), (5, Val::Bytes(&a)), (5, Val::Bytes(&s))]);
        let model = msg(&[(1, Val::Int(8)), (7, Val::Bytes(&graph))]);
        let out = to_half(&model).unwrap();
        let small = msg(&[(1, Val::Int(2)), (2, Val::Int(10)), (8, Val::Bytes(b"weights")), (9, Val::Bytes(&[0, 0x3c, 0, 0xc0]))]);
        assert!(out == msg(&[(1, Val::Int(8)), (7, Val::Bytes(&msg(&[(1, Val::Bytes(&resize)), (5, Val::Bytes(&small)), (5, Val::Bytes(&s))])))]), "weights halved, scales kept");
        assert!(to_half(&model[..model.len() - 3]).is_none());
        assert!(shorten(&mut model.clone(), 4).is_none(), "not the network it was made for");
    }
}
