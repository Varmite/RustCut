//! Subtitle files (.srt): numbered blocks of `00:00:01,000 --> 00:00:02,500` and lines of text.

use crate::timeline::SEC;

const MS: i64 = SEC / 1000;

#[derive(Clone, Debug, PartialEq)]
pub struct Caption {
    pub start: i64,
    pub end: i64,
    pub text: String,
}

/// The captions in `bytes` by start time, and how many blocks made no sense. None overlap: one ends where the next
/// starts, and of several starting together one is made.
pub fn parse(bytes: &[u8]) -> (Vec<Caption>, usize) {
    // Files that aren't UTF-8 are nearly always in the old Western Windows encoding: Latin-1, but for its curly quotes and such.
    const EXTRA: &str = "€\u{81}‚ƒ„…†‡ˆ‰Š‹Œ\u{8d}Ž\u{8f}\u{90}‘’“”•–—˜™š›œ\u{9d}žŸ";
    let western = |&b: &u8| (b as usize).checked_sub(0x80).and_then(|i| EXTRA.chars().nth(i)).unwrap_or(b as char);
    let text = std::str::from_utf8(bytes).map_or_else(|_| bytes.iter().map(western).collect(), String::from);
    let lines: Vec<&str> = text.trim_start_matches('\u{feff}').lines().map(str::trim).collect();
    let (mut out, mut bad): (Vec<Caption>, usize) = (Vec::new(), 0);
    let heads: Vec<usize> = (0..lines.len()).filter(|&i| lines[i].contains("-->")).collect();
    for (k, &i) in heads.iter().enumerate() {
        // Up to the next block, less its number and the empty lines before it.
        let next = heads.get(k + 1).map_or(lines.len(), |&n| if lines[n - 1].parse::<u32>().is_ok() { n - 1 } else { n });
        let text: Vec<String> = lines[i + 1..next.max(i + 1)].iter().map(|l| plain(l)).filter(|l| !l.is_empty()).collect();
        let (a, b) = lines[i].split_once("-->").unwrap();
        // Some files put a position after the times.
        match (time(a), time(b.split_whitespace().next().unwrap_or(""))) {
            (Some(start), Some(end)) if end > start && !text.is_empty() => out.push(Caption { start, end, text: text.join("\n") }),
            _ => bad += 1,
        }
    }
    out.sort_by_key(|c| c.start);
    let mut clean: Vec<Caption> = Vec::new();
    for c in out {
        match clean.last_mut() {
            Some(last) if last.start == c.start => {
                last.text = format!("{}\n{}", last.text, c.text);
                last.end = last.end.max(c.end);
                continue;
            }
            Some(last) => last.end = last.end.min(c.start),
            None => {}
        }
        clean.push(c);
    }
    (clean, bad)
}

/// "1:02:03,5" or "02:03.500".
fn time(s: &str) -> Option<i64> {
    let (whole, part) = s.trim().split_once([',', '.']).unwrap_or((s.trim(), "0"));
    let mut secs = 0i64;
    for n in whole.split(':') {
        secs = secs.checked_mul(60)?.checked_add(n.trim().parse::<u32>().ok()? as i64)?;
    }
    let ms: i64 = format!("{part:0<3}").get(..3)?.parse().ok()?;
    secs.checked_mul(SEC)?.checked_add(ms * MS)
}

/// Without `<i>`, `</font>` or `{\an8}`.
fn plain(line: &str) -> String {
    let (mut out, mut rest) = (String::new(), line);
    while let Some(i) = rest.find(['<', '{']) {
        let (open, after) = (&rest[i..i + 1], &rest[i + 1..]);
        let tag = if open == "<" { after.trim_start_matches('/').starts_with(|c: char| c.is_ascii_alphabetic()) } else { after.starts_with('\\') };
        out.push_str(&rest[..i]);
        match after.find(if open == "<" { '>' } else { '}' }).filter(|_| tag) {
            Some(end) => rest = &after[end + 1..],
            None => {
                out.push_str(open);
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out.trim().into()
}

pub fn write(captions: &[Caption]) -> String {
    let stamp = |t: i64| {
        let ms = (t.max(0) + MS / 2) / MS;
        format!("{:02}:{:02}:{:02},{:03}", ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000)
    };
    let mut out = String::new();
    for (i, c) in captions.iter().enumerate() {
        // An empty line would end the block.
        let text: Vec<&str> = c.text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
        out += &format!("{}\n{} --> {}\n{}\n\n", i + 1, stamp(c.start), stamp(c.end), text.join("\n"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subtitle_files_are_read_and_written() {
        let cap = |a: i64, b: i64, text: &str| Caption { start: a * MS, end: b * MS, text: text.into() };
        // A byte order mark, Windows line ends, tags, a position, dots, two lines, a block without a number, one cut short by the next.
        let file = "\u{feff}1\r\n00:00:01,000 --> 00:00:02,500 X1:10 X2:20\r\n<i>Hello</i> {\\an8}there\r\nsecond line\r\n\r\n2\r\n00:01:03.5 --> 00:01:09,000\r\n3 < 4 & 5 > 4\r\n\r\n\r\n01:05,250 --> 01:10,000\r\nÉté\r\n";
        let (all, bad) = parse(file.as_bytes());
        assert_eq!((all.clone(), bad), (vec![cap(1000, 2500, "Hello there\nsecond line"), cap(63_500, 65_250, "3 < 4 & 5 > 4"), cap(65_250, 70_000, "Été")], 0));
        assert_eq!(parse(write(&all).as_bytes()), (all, 0));
        // An hour and more, and numbers as text.
        let long = vec![cap(3_723_004, 3_724_000, "42")];
        assert!(write(&long).contains("01:02:03,004 --> 01:02:04,000"));
        assert_eq!(parse(write(&long).as_bytes()).0, long);
        // Nonsense is counted and left out, and never a panic; two at once become one.
        let (some, bad) = parse(b"1\n00:00:05,000 --> 00:00:04,000\nback to front\n\n2\nxx --> yy\nwhat\n\n3\n00:00:01,000 --> 00:00:02,000\n\n4\n00:00:01,000 --> 00:00:03,000\nA\n\n5\n00:00:01,000 --> 00:00:02,000\nB\n");
        assert_eq!((some, bad), (vec![cap(1000, 3000, "A\nB")], 3));
        assert_eq!(parse(b"99999999999999:00:00,000 --> 1").1, 1);
        assert_eq!(parse(b"\xff\xfe\x00-->\xe9"), (vec![], 1));
        assert_eq!(parse(b"00:00:01,000 --> 00:00:02,000\nIt\x92s \x93five\x94 \x80 \x97 \xe9\x85").0[0].text, "It\u{2019}s \u{201c}five\u{201d} \u{20ac} \u{2014} \u{e9}\u{2026}");
        assert_eq!(parse("00:00:01,000 --> 00:00:02,000\nna\u{ef}ve".chars().map(|c| c as u8).collect::<Vec<_>>().as_slice()).0[0].text, "naïve");
    }
}
