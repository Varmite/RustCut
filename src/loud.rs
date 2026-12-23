//! Programme loudness in LUFS, after ITU-R BS.1770-4: two filters that weigh what ears hear best, 400 ms blocks every
//! 100 ms, and quiet blocks left out.

/// One 100 ms step at 48 kHz.
const STEP: usize = 4800;

/// A stretch of sound, measured.
#[derive(Clone, Debug, Default)]
pub struct Loud {
    /// Weighted power of each block, both channels.
    pub blocks: Vec<f32>,
    /// The loudest sample, 0..1. (Not a true peak: between samples it can be a little higher.)
    pub peak: f32,
}

/// Takes interleaved s16 stereo at 48 kHz, in pieces of any length.
#[derive(Default)]
pub struct Meter {
    filters: [[[f64; 2]; 2]; 2],
    sum: f64,
    n: usize,
    /// Power of the last four steps.
    steps: Vec<f64>,
    out: Loud,
}

/// The standard's filters for 48 kHz: b0 b1 b2 a1 a2.
const WEIGH: [[f64; 5]; 2] = [
    [1.53512485958697, -2.69169618940638, 1.19839281085285, -1.69065929318241, 0.73248077421585],
    [1.0, -2.0, 1.0, -1.99004745483398, 0.99007225036621],
];

impl Meter {
    pub fn push(&mut self, pcm: &[u8]) {
        for f in pcm.chunks_exact(4) {
            for ch in 0..2 {
                let mut x = i16::from_le_bytes([f[2 * ch], f[2 * ch + 1]]) as f64 / 32768.0;
                self.out.peak = self.out.peak.max(x.abs() as f32);
                for (z, c) in self.filters[ch].iter_mut().zip(WEIGH) {
                    let y = c[0] * x + z[0];
                    z[0] = c[1] * x - c[3] * y + z[1];
                    z[1] = c[2] * x - c[4] * y;
                    x = y;
                }
                self.sum += x * x;
            }
            self.n += 1;
            if self.n == STEP {
                self.steps.push(self.sum / STEP as f64);
                (self.sum, self.n) = (0.0, 0);
                if self.steps.len() == 4 {
                    self.out.blocks.push((self.steps.iter().sum::<f64>() / 4.0) as f32);
                    self.steps.remove(0);
                }
            }
        }
    }

    pub fn finish(self) -> Loud {
        self.out
    }
}

/// The loudness of all these blocks together, or None if there's nothing (or under 0.4 s) to hear.
pub fn lufs(blocks: &[f32]) -> Option<f32> {
    let level = |power: f64| -0.691 + 10.0 * power.log10();
    let mean = |gate: f64| {
        let (sum, n) = blocks.iter().map(|&b| b as f64).filter(|&b| level(b) > gate).fold((0.0, 0), |(s, n), b| (s + b, n + 1));
        (n > 0).then(|| level(sum / n as f64))
    };
    Some(mean((mean(-70.0)? - 10.0).max(-70.0))? as f32)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(db: f64, secs: f64) -> Vec<u8> {
        let a = 10f64.powf(db / 20.0) * 32767.0;
        (0..(secs * 48_000.0) as usize).flat_map(|i| { let v = ((i as f64 * 997.0 / 48_000.0 * std::f64::consts::TAU).sin() * a).round() as i16; [v, v] }).flat_map(|v| v.to_le_bytes()).collect()
    }

    /// The standards' own test signals: a 997 Hz tone at -23 dBFS on both sides is -23 LUFS, however it's cut up, and
    /// silence or a much quieter part doesn't count.
    #[test]
    fn loudness_is_measured_as_the_standard_says() {
        let read = |parts: &[Vec<u8>], cut: usize| {
            let mut m = Meter::default();
            parts.concat().chunks(cut * 4).for_each(|p| m.push(p));
            m.finish()
        };
        let plain = read(&[tone(-23.0, 5.0)], 1000);
        assert!((lufs(&plain.blocks).unwrap() + 23.0).abs() < 0.1, "{:?}", lufs(&plain.blocks));
        assert!((20.0 * plain.peak.log10() + 23.0).abs() < 0.05);
        let gated = read(&[tone(-36.0, 10.0), tone(-23.0, 60.0), vec![0; 4 * 48_000 * 10], tone(-36.0, 10.0)], 4801);
        assert!((lufs(&gated.blocks).unwrap() + 23.0).abs() < 0.1, "{:?}", lufs(&gated.blocks));
        assert_eq!((lufs(&read(&[vec![0; 4 * 48_000]], 999).blocks), lufs(&read(&[tone(-10.0, 0.3)], 999).blocks)), (None, None));
    }
}
