//! Rewrites a neural network file (ONNX, a protobuf) as it's loaded: half precision, and a shorter memory. Both make
//! it far faster on a graphics card. The file on disk stays as published.

use std::collections::{HashMap, HashSet};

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

fn message(f: &[Field]) -> Vec<u8> {
    let mut out = Vec::new();
    f.iter().for_each(|f| write(&mut out, *f));
    out
}

/// The texts (or messages) in field `k`.
fn texts<'a>(f: &[Field<'a>], k: u64) -> Vec<&'a [u8]> {
    f.iter().filter_map(|f| if let (n, Val::Bytes(b)) = f && *n == k { Some(*b) } else { None }).collect()
}

fn int(f: &[Field], k: u64) -> Option<u64> {
    f.iter().find_map(|f| if let (n, Val::Int(v)) = f && *n == k { Some(*v) } else { None })
}

/// The network in half precision, inputs and outputs too. What doesn't depend on the inputs (positions, sizes) stays as
/// it was, so it's worked out once on loading: the processor, which does that, has little for halves. None if the file
/// isn't understood.
pub fn to_half(model: &[u8]) -> Option<Vec<u8>> {
    rebuild(model, |n, graph| {
        if n != 7 {
            return Some(None);
        }
        let all = fields(graph)?;
        // By value: its element type, and whether it depends on the inputs.
        let mut known: HashMap<&[u8], (u64, bool)> = HashMap::new();
        let mut weights: HashSet<&[u8]> = HashSet::new();
        for t in texts(&all, 5) {
            let f = fields(t)?;
            let name = *texts(&f, 8).first()?;
            known.insert(name, (int(&f, 2)?, false));
            weights.insert(name);
        }
        for t in texts(&all, 11) {
            let f = fields(t)?;
            let kind = fields(texts(&fields(texts(&f, 2).first()?)?, 1).first()?)?;
            known.insert(texts(&f, 1).first()?, (int(&kind, 1)?, true));
        }
        // What a step that stays in f32 (or takes f32 whatever the picture is) reads.
        let mut whole: HashSet<&[u8]> = HashSet::new();
        for b in texts(&all, 1) {
            let f = fields(b)?;
            let (op, inputs) = (*texts(&f, 4).first()?, texts(&f, 1));
            let of = |i: usize| inputs.get(i).and_then(|n| known.get(n)).copied().unwrap_or((0, false));
            let live = op != b"Shape" && (0..inputs.len()).any(|i| of(i).1);
            let attributes = texts(&f, 5).into_iter().map(fields).collect::<Option<Vec<_>>>()?;
            let kind = match op {
                b"Shape" | b"Size" | b"ArgMax" | b"ArgMin" | b"NonZero" => 7,
                b"Equal" | b"Greater" | b"GreaterOrEqual" | b"Less" | b"LessOrEqual" | b"Not" | b"And" | b"Or" => 9,
                b"Cast" => attributes.iter().find_map(|a| int(a, 3))?,
                b"Constant" | b"ConstantOfShape" => attributes.iter().find_map(|a| texts(a, 5).first().and_then(|t| int(&fields(t)?, 2))).unwrap_or(FLOAT),
                b"Where" => of(1).0,
                _ => of(0).0,
            };
            if live && op == b"Resize" {
                whole.extend(inputs.iter().skip(1));
            } else if !live {
                whole.extend(&inputs);
            }
            texts(&f, 2).into_iter().for_each(|o| _ = known.insert(o, (kind, live)));
        }
        let mut out = Vec::with_capacity(graph.len() / 2);
        let mut halved: HashSet<&[u8]> = HashSet::new();
        for (n, v) in all {
            let new = match (n, v) {
                (13, _) => continue, // notes on the types in between: worked out again on loading
                (1, Val::Bytes(b)) => {
                    let f = fields(b)?;
                    let (op, inputs) = (*texts(&f, 4).first()?, texts(&f, 1));
                    if op == b"Shape" || !inputs.iter().any(|i| known.get(i).is_some_and(|k| k.1)) {
                        b.to_vec()
                    } else {
                        let (mut node, mut at) = (Vec::new(), 0);
                        for f in f {
                            match f {
                                (1, Val::Bytes(name)) => {
                                    let fixed = known.get(name).is_some_and(|k| *k == (FLOAT, false)) && (op != b"Resize" || at == 0);
                                    at += 1;
                                    // Weights only used here are halves already.
                                    if !fixed || weights.contains(name) && !whole.contains(name) {
                                        write(&mut node, f);
                                        continue;
                                    }
                                    let small = [name, b"_half"].concat();
                                    if halved.insert(name) {
                                        let to = message(&[(1, Val::Bytes(b"to")), (3, Val::Int(FLOAT16)), (20, Val::Int(2))]);
                                        write(&mut out, (1, Val::Bytes(&message(&[(1, Val::Bytes(name)), (2, Val::Bytes(&small)), (4, Val::Bytes(b"Cast")), (5, Val::Bytes(&to))]))));
                                    }
                                    write(&mut node, (1, Val::Bytes(&small)));
                                }
                                (5, Val::Bytes(a)) if op == b"Cast" => {
                                    let a: Vec<Field> = fields(a)?.into_iter().map(|f| if matches!(f, (3, Val::Int(FLOAT))) { (3, Val::Int(FLOAT16)) } else { f }).collect();
                                    write(&mut node, (5, Val::Bytes(&message(&a))));
                                }
                                _ => write(&mut node, f),
                            }
                        }
                        node
                    }
                }
                (5, Val::Bytes(b)) if !texts(&fields(b)?, 8).first().is_some_and(|n| whole.contains(n)) => tensor(b)?,
                (11, Val::Bytes(b)) => port(b)?,
                (12, Val::Bytes(b)) if texts(&fields(b)?, 1).first().and_then(|n| known.get(n)).is_none_or(|k| k.1) => port(b)?,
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

/// The position lookups of a vision transformer's attention as matrix products: written as Einsum they run on the
/// processor, with the graphics card waiting. None if there are others than these two.
pub fn no_einsum(model: &[u8]) -> Option<Vec<u8>> {
    // A Transpose of `from` with this order of axes.
    let turn = |from: &[u8], to: &[u8], order: &[u64]| {
        let mut a = vec![(1, Val::Bytes(&b"perm"[..]))];
        a.extend(order.iter().map(|&v| (8, Val::Int(v))));
        a.push((20, Val::Int(7)));
        message(&[(1, Val::Bytes(from)), (2, Val::Bytes(to)), (4, Val::Bytes(b"Transpose")), (5, Val::Bytes(&message(&a)))])
    };
    let product = |a: &[u8], b: &[u8], to: &[u8]| message(&[(1, Val::Bytes(a)), (1, Val::Bytes(b)), (2, Val::Bytes(to)), (4, Val::Bytes(b"MatMul"))]);
    rebuild(model, |n, graph| {
        if n != 7 {
            return Some(None);
        }
        let mut out = Vec::with_capacity(graph.len());
        for (n, v) in fields(graph)? {
            let f = if let (1, Val::Bytes(b)) = (n, v) { fields(b)? } else { Vec::new() };
            if texts(&f, 4) != [b"Einsum"] {
                write(&mut out, (n, v));
                continue;
            }
            let (inputs, to) = (texts(&f, 1), *texts(&f, 2).first()?);
            let [a, b] = inputs[..] else { return None };
            let sum = texts(&f, 5).into_iter().find_map(|a| texts(&fields(a)?, 4).first().copied())?;
            let name = |s: &str| [to, s.as_bytes()].concat();
            let (b2, a2, c2) = (name("_b"), name("_a"), name("_c"));
            let nodes = match sum {
                b"bhwc,hkc->bhwk" => vec![turn(b, &b2, &[0, 2, 1]), product(a, &b2, to)],
                b"bhwc,wkc->bhwk" => vec![turn(b, &b2, &[0, 2, 1]), turn(a, &a2, &[0, 2, 1, 3]), product(&a2, &b2, &c2), turn(&c2, to, &[0, 2, 1, 3])],
                _ => return None,
            };
            nodes.iter().for_each(|node| write(&mut out, (1, Val::Bytes(node))));
        }
        Some(Some(out))
    })
}

/// The memory network made for `frames` earlier frames, not 7. Only constants change, in place. None if there
/// aren't as many as in the two versions this was written for.
pub fn shorten(model: &mut [u8], frames: u64) -> Option<()> {
    let longs = |v: &[u64]| v.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>();
    let size = |f: u64| {
        let n = f * 4096 + 64; // padded to three bytes, so nothing moves
        vec![8, n as u8 & 127 | 128, (n >> 7) as u8 & 127 | 128, (n >> 14) as u8]
    };
    for (old, new, count) in [(longs(&[7 * 4096]), longs(&[frames * 4096]), [12, 3]), (longs(&[1, 1, 7, 1]), longs(&[1, 1, frames, 1]), [8, 1]), (size(7), size(frames), [2, 2])] {
        // Skip fast: these all begin with a byte that's rare enough at the right place.
        let at: Vec<usize> = (0..model.len().saturating_sub(old.len())).filter(|&i| model[i] == old[0] && model[i + 1] == old[1] && model[i..i + old.len()] == old[..]).collect();
        if !count.contains(&at.len()) {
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

    #[test]
    fn einsum_becomes_matrix_products() {
        let model = |sum: &[u8]| {
            let how = message(&[(1, Val::Bytes(b"equation")), (4, Val::Bytes(sum)), (20, Val::Int(3))]);
            let node = message(&[(1, Val::Bytes(b"a")), (1, Val::Bytes(b"b")), (2, Val::Bytes(b"out")), (4, Val::Bytes(b"Einsum")), (5, Val::Bytes(&how))]);
            message(&[(7, Val::Bytes(&message(&[(1, Val::Bytes(&node))])))])
        };
        let steps = |m: &[u8]| {
            let graph = fields(texts(&fields(m).unwrap(), 7)[0]).unwrap();
            let nodes: Vec<_> = texts(&graph, 1).into_iter().map(|n| fields(n).unwrap()).collect();
            assert_eq!(texts(nodes.last().unwrap(), 2), [b"out"], "the result keeps its name");
            nodes.iter().map(|n| String::from_utf8_lossy(texts(n, 4)[0]).into_owned()).collect::<Vec<_>>()
        };
        assert_eq!(steps(&no_einsum(&model(b"bhwc,hkc->bhwk")).unwrap()), ["Transpose", "MatMul"]);
        assert_eq!(steps(&no_einsum(&model(b"bhwc,wkc->bhwk")).unwrap()), ["Transpose", "Transpose", "MatMul", "Transpose"]);
        assert!(no_einsum(&model(b"ab,bc->ac")).is_none(), "one it doesn't know");
    }
}
