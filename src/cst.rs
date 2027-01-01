//! Colour space transforms: camera log curves and gamuts to our own wide working space and back out to
//! display spaces. Curves and primaries come from the makers' published white papers.
//! Pixels go: decode the input curve → linear → gamut matrix (Bradford where whites differ) → optional
//! highlight roll-off → encode the output curve.

use serde::{Deserialize, Serialize};

use crate::track::{Mat3, invert, mul};

/// Colour primaries.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Gamut {
    DissolveWide,
    Rec709,
    Rec2020,
    P3D65,
    AcesAp0,
    AcesAp1,
    AppleWide,
    ArriWide3,
    ArriWide4,
    SGamut3,
    SGamut3Cine,
    VGamut,
    CinemaGamut,
    RedWide,
    BmdWideGen5,
    DGamut,
}

/// Transfer curves (how linear light is coded into 0..1).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Tf {
    DissolveLog,
    Linear,
    Gamma24,
    Gamma22,
    Gamma26,
    Srgb,
    Pq,
    Hlg,
    AppleLog,
    ArriLogC3,
    ArriLogC4,
    SLog3,
    VLog,
    CanonLog3,
    Log3G10,
    FLog,
    FLog2,
    NLog,
    BmdFilmGen5,
    DLog,
    AcesCct,
}

const D65: [f64; 2] = [0.3127, 0.3290];
const ACES_WHITE: [f64; 2] = [0.32168, 0.33767];

impl Gamut {
    pub const ALL: [Gamut; 16] = [
        Gamut::DissolveWide,
        Gamut::Rec709,
        Gamut::Rec2020,
        Gamut::P3D65,
        Gamut::AcesAp0,
        Gamut::AcesAp1,
        Gamut::AppleWide,
        Gamut::ArriWide3,
        Gamut::ArriWide4,
        Gamut::SGamut3,
        Gamut::SGamut3Cine,
        Gamut::VGamut,
        Gamut::CinemaGamut,
        Gamut::RedWide,
        Gamut::BmdWideGen5,
        Gamut::DGamut,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Gamut::DissolveWide => "RustCut Wide Gamut",
            Gamut::Rec709 => "Rec.709 / sRGB",
            Gamut::Rec2020 => "Rec.2020",
            Gamut::P3D65 => "P3-D65",
            Gamut::AcesAp0 => "ACES AP0",
            Gamut::AcesAp1 => "ACES AP1",
            Gamut::AppleWide => "Apple Wide Gamut",
            Gamut::ArriWide3 => "ARRI Wide Gamut 3",
            Gamut::ArriWide4 => "ARRI Wide Gamut 4",
            Gamut::SGamut3 => "Sony S-Gamut3",
            Gamut::SGamut3Cine => "Sony S-Gamut3.Cine",
            Gamut::VGamut => "Panasonic V-Gamut",
            Gamut::CinemaGamut => "Canon Cinema Gamut",
            Gamut::RedWide => "REDWideGamutRGB",
            Gamut::BmdWideGen5 => "Blackmagic Wide Gamut Gen5",
            Gamut::DGamut => "DJI D-Gamut",
        }
    }

    /// Red, green, blue and white chromaticities (CIE xy).
    fn xy(self) -> [[f64; 2]; 4] {
        let p = |r: [f64; 2], g: [f64; 2], b: [f64; 2]| [r, g, b, D65];
        match self {
            // Our own working gamut: wider than Rec.2020 and the common camera gamuts, D65 white.
            Gamut::DissolveWide => p([0.74, 0.27], [0.15, 0.88], [0.08, -0.06]),
            Gamut::Rec709 => p([0.64, 0.33], [0.30, 0.60], [0.15, 0.06]),
            Gamut::Rec2020 => p([0.708, 0.292], [0.170, 0.797], [0.131, 0.046]),
            Gamut::P3D65 => p([0.680, 0.320], [0.265, 0.690], [0.150, 0.060]),
            Gamut::AcesAp0 => [[0.7347, 0.2653], [0.0, 1.0], [0.0001, -0.0770], ACES_WHITE],
            Gamut::AcesAp1 => [[0.713, 0.293], [0.165, 0.830], [0.128, 0.044], ACES_WHITE],
            Gamut::AppleWide => p([0.725, 0.301], [0.221, 0.814], [0.068, -0.076]),
            Gamut::ArriWide3 => p([0.6840, 0.3130], [0.2210, 0.8480], [0.0861, -0.1020]),
            Gamut::ArriWide4 => p([0.7347, 0.2653], [0.1424, 0.8576], [0.0991, -0.0308]),
            Gamut::SGamut3 => p([0.730, 0.280], [0.140, 0.855], [0.100, -0.050]),
            Gamut::SGamut3Cine => p([0.766, 0.275], [0.225, 0.800], [0.089, -0.087]),
            Gamut::VGamut => p([0.730, 0.280], [0.165, 0.840], [0.100, -0.030]),
            Gamut::CinemaGamut => p([0.740, 0.270], [0.170, 1.140], [0.080, -0.100]),
            Gamut::RedWide => p([0.780308, 0.304253], [0.121595, 1.493994], [0.095612, -0.084589]),
            Gamut::BmdWideGen5 => p([0.7177215, 0.3171181], [0.2280410, 0.8615690], [0.1005841, -0.0820452]),
            Gamut::DGamut => p([0.71, 0.31], [0.21, 0.88], [0.09, -0.08]),
        }
    }

    /// RGB → XYZ.
    /// How much of red, green and blue light goes into the brightness.
    pub fn luma(self) -> [f32; 3] {
        let m = self.to_xyz();
        [m[3], m[4], m[5]].map(|v| v as f32)
    }

    fn to_xyz(self) -> Mat3 {
        if self == Gamut::DGamut {
            // DJI's white paper gives this matrix, which differs a little from one derived from its primaries.
            return [0.6482, 0.1940, 0.1082, 0.2830, 0.8132, -0.0962, -0.0183, -0.0832, 1.1903];
        }
        let [r, g, b, w] = self.xy();
        let col = |c: [f64; 2]| [c[0] / c[1], 1.0, (1.0 - c[0] - c[1]) / c[1]];
        let (r, g, b, w) = (col(r), col(g), col(b), col(w));
        let m = [r[0], g[0], b[0], r[1], g[1], b[1], r[2], g[2], b[2]];
        let s = apply(&invert(&m).expect("primaries are independent"), w);
        [m[0] * s[0], m[1] * s[1], m[2] * s[2], m[3] * s[0], m[4] * s[1], m[5] * s[2], m[6] * s[0], m[7] * s[1], m[8] * s[2]]
    }
}

fn apply(m: &Mat3, v: [f64; 3]) -> [f64; 3] {
    [m[0] * v[0] + m[1] * v[1] + m[2] * v[2], m[3] * v[0] + m[4] * v[1] + m[5] * v[2], m[6] * v[0] + m[7] * v[1] + m[8] * v[2]]
}

/// Bradford chromatic adaptation from one white to another (in XYZ).
fn bradford(from: [f64; 2], to: [f64; 2]) -> Mat3 {
    const B: Mat3 = [0.8951, 0.2664, -0.1614, -0.7502, 1.7135, 0.0367, 0.0389, -0.0685, 1.0296];
    let xyz = |c: [f64; 2]| [c[0] / c[1], 1.0, (1.0 - c[0] - c[1]) / c[1]];
    let (s, d) = (apply(&B, xyz(from)), apply(&B, xyz(to)));
    let scale = [d[0] / s[0], 0., 0., 0., d[1] / s[1], 0., 0., 0., d[2] / s[2]];
    mul(&invert(&B).unwrap(), &mul(&scale, &B))
}

/// Linear RGB in `from` → linear RGB in `to`.
pub fn gamut_matrix(from: Gamut, to: Gamut) -> Mat3 {
    let cat = bradford(from.xy()[3], to.xy()[3]);
    mul(&invert(&to.to_xyz()).unwrap(), &mul(&cat, &from.to_xyz()))
}

fn log10(x: f32) -> f32 {
    x.log10()
}

fn pow10(x: f32) -> f32 {
    10f32.powf(x)
}

impl Tf {
    pub const ALL: [Tf; 21] = [
        Tf::DissolveLog,
        Tf::Linear,
        Tf::Gamma24,
        Tf::Gamma22,
        Tf::Gamma26,
        Tf::Srgb,
        Tf::Pq,
        Tf::Hlg,
        Tf::AppleLog,
        Tf::ArriLogC3,
        Tf::ArriLogC4,
        Tf::SLog3,
        Tf::VLog,
        Tf::CanonLog3,
        Tf::Log3G10,
        Tf::FLog,
        Tf::FLog2,
        Tf::NLog,
        Tf::BmdFilmGen5,
        Tf::DLog,
        Tf::AcesCct,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Tf::DissolveLog => "RustCut Log",
            Tf::Linear => "Linear",
            Tf::Gamma24 => "Gamma 2.4 (Rec.709)",
            Tf::Gamma22 => "Gamma 2.2",
            Tf::Gamma26 => "Gamma 2.6",
            Tf::Srgb => "sRGB",
            Tf::Pq => "Rec.2100 PQ",
            Tf::Hlg => "Rec.2100 HLG",
            Tf::AppleLog => "Apple Log",
            Tf::ArriLogC3 => "ARRI LogC3",
            Tf::ArriLogC4 => "ARRI LogC4",
            Tf::SLog3 => "Sony S-Log3",
            Tf::VLog => "Panasonic V-Log",
            Tf::CanonLog3 => "Canon Log 3",
            Tf::Log3G10 => "RED Log3G10",
            Tf::FLog => "Fujifilm F-Log",
            Tf::FLog2 => "Fujifilm F-Log2",
            Tf::NLog => "Nikon N-Log",
            Tf::BmdFilmGen5 => "Blackmagic Film Gen5",
            Tf::DLog => "DJI D-Log",
            Tf::AcesCct => "ACEScct",
        }
    }

    /// A display curve (output for a screen): highlights may be rolled off before it.
    pub fn is_display(self) -> bool {
        matches!(self, Tf::Gamma24 | Tf::Gamma22 | Tf::Gamma26 | Tf::Srgb)
    }

    /// Curves whose makers define them in 10-bit code values (CV/1023). A decoded video file holds
    /// range-expanded values ((CV − 64) / 876), so these convert between the two.
    fn video_coded(self) -> bool {
        matches!(self, Tf::SLog3 | Tf::VLog | Tf::CanonLog3 | Tf::FLog | Tf::FLog2 | Tf::NLog)
    }

    /// Linear (scene light, 0.18 = mid grey) → the value a decoded file holds.
    pub fn encode(self, x: f32) -> f32 {
        let y = self.formula(x);
        if self.video_coded() { (y * 1023.0 - 64.0) / 876.0 } else { y }
    }

    /// The value a decoded file holds → linear (the inverse of `encode`).
    pub fn decode(self, y: f32) -> f32 {
        self.unformula(if self.video_coded() { (y * 876.0 + 64.0) / 1023.0 } else { y })
    }

    /// The maker's published curve, as written.
    fn formula(self, x: f32) -> f32 {
        let gamma = |g: f32| x.signum() * x.abs().powf(1.0 / g);
        match self {
            Tf::DissolveLog => {
                // Our own curve: log2 with a small offset, 16.5 stops in 0..1, linear below zero.
                const O: f32 = 1.0 / 512.0;
                if x >= 0.0 { ((x + O).log2() + 9.5) / 16.5 } else { 0.5 / 16.5 + x / (O * std::f32::consts::LN_2 * 16.5) }
            }
            Tf::Linear => x,
            Tf::Gamma24 => gamma(2.4),
            Tf::Gamma22 => gamma(2.2),
            Tf::Gamma26 => gamma(2.6),
            Tf::Srgb => {
                if x <= 0.0031308 { x * 12.92 } else { 1.055 * x.powf(1.0 / 2.4) - 0.055 }
            }
            Tf::Pq => {
                let (m1, m2, c1, c2, c3) = PQ;
                let y = (x.max(0.0) * 0.01).powf(m1); // 1.0 = 100 nits
                ((c1 + c2 * y) / (1.0 + c3 * y)).powf(m2)
            }
            Tf::Hlg => {
                let (a, b, c) = HLG;
                if x <= 1.0 / 12.0 { (3.0 * x.max(0.0)).sqrt() } else { a * (12.0 * x - b).ln() + c }
            }
            Tf::AppleLog => {
                let (r0, rt, s, b, g, d) = APPLE;
                if x >= rt {
                    g * (x + b).log2() + d
                } else if x >= r0 {
                    s * (x - r0).powi(2)
                } else {
                    0.0
                }
            }
            Tf::ArriLogC3 => {
                let (cut, a, b, c, d, e, f) = LOGC3;
                if x > cut { c * log10(a * x + b) + d } else { e * x + f }
            }
            Tf::ArriLogC4 => {
                let (a, b, c, s, t) = logc4();
                if x >= t { ((a * x + 64.0).log2() - 6.0) / 14.0 * b + c } else { (x - t) / s }
            }
            Tf::SLog3 => {
                if x >= 0.01125 {
                    (420.0 + log10((x + 0.01) / 0.19) * 261.5) / 1023.0
                } else {
                    (x * (171.2102946929 - 95.0) / 0.01125 + 95.0) / 1023.0
                }
            }
            Tf::VLog => {
                if x < 0.01 { 5.6 * x + 0.125 } else { 0.241514 * log10(x + 0.00873) + 0.598206 }
            }
            Tf::CanonLog3 => {
                let x = x / 0.9; // Canon's curve takes reflectance over 0.9
                if x < -0.014 {
                    -0.36726845 * log10(-x * 14.98325 + 1.0) + 0.12783901
                } else if x <= 0.014 {
                    1.9754798 * x + 0.12512219
                } else {
                    0.36726845 * log10(x * 14.98325 + 1.0) + 0.12240537
                }
            }
            Tf::Log3G10 => {
                let x = x + 0.01;
                if x < 0.0 { x * 15.1927 } else { 0.224282 * log10(x * 155.975327 + 1.0) }
            }
            Tf::FLog | Tf::FLog2 => {
                let (cut, a, b, c, d, e, f) = if self == Tf::FLog { FLOG } else { FLOG2 };
                if x >= cut { c * log10(a * x + b) + d } else { e * x + f }
            }
            Tf::NLog => {
                if x < 0.328 { 650.0 * (x + 0.0075).cbrt() / 1023.0 } else { (150.0 * x.ln() + 619.0) / 1023.0 }
            }
            Tf::BmdFilmGen5 => {
                let (a, b, c, d, e, cut) = BMD5;
                if x < cut { d * x + e } else { a * (x + b).ln() + c }
            }
            Tf::DLog => {
                if x <= 0.0078 { 6.025 * x + 0.0929 } else { log10(x * 0.9892 + 0.0108) * 0.256663 + 0.584555 }
            }
            Tf::AcesCct => {
                if x <= 0.0078125 { 10.5402377416545 * x + 0.0729055341958355 } else { (x.log2() + 9.72) / 17.52 }
            }
        }
    }

    /// The inverse of `formula`.
    fn unformula(self, y: f32) -> f32 {
        let gamma = |g: f32| y.signum() * y.abs().powf(g);
        match self {
            Tf::DissolveLog => {
                const O: f32 = 1.0 / 512.0;
                let y0 = 0.5 / 16.5;
                if y >= y0 { (y * 16.5 - 9.5).exp2() - O } else { (y - y0) * O * std::f32::consts::LN_2 * 16.5 }
            }
            Tf::Linear => y,
            Tf::Gamma24 => gamma(2.4),
            Tf::Gamma22 => gamma(2.2),
            Tf::Gamma26 => gamma(2.6),
            Tf::Srgb => {
                if y <= 0.04045 { y / 12.92 } else { ((y + 0.055) / 1.055).powf(2.4) }
            }
            Tf::Pq => {
                let (m1, m2, c1, c2, c3) = PQ;
                let p = y.max(0.0).powf(1.0 / m2);
                ((p - c1).max(0.0) / (c2 - c3 * p)).powf(1.0 / m1) * 100.0
            }
            Tf::Hlg => {
                let (a, b, c) = HLG;
                if y <= 0.5 { y.max(0.0).powi(2) / 3.0 } else { (((y - c) / a).exp() + b) / 12.0 }
            }
            Tf::AppleLog => {
                let (r0, rt, s, b, g, d) = APPLE;
                let pt = s * (rt - r0).powi(2);
                if y >= pt {
                    ((y - d) / g).exp2() - b
                } else if y >= 0.0 {
                    (y / s).sqrt() + r0
                } else {
                    r0
                }
            }
            Tf::ArriLogC3 => {
                let (cut, a, b, c, d, e, f) = LOGC3;
                if y > e * cut + f { (pow10((y - d) / c) - b) / a } else { (y - f) / e }
            }
            Tf::ArriLogC4 => {
                let (a, b, c, s, t) = logc4();
                if y >= 0.0 { ((14.0 * (y - c) / b + 6.0).exp2() - 64.0) / a } else { y * s + t }
            }
            Tf::SLog3 => {
                if y >= 171.2102946929 / 1023.0 {
                    pow10((y * 1023.0 - 420.0) / 261.5) * 0.19 - 0.01
                } else {
                    (y * 1023.0 - 95.0) * 0.01125 / (171.2102946929 - 95.0)
                }
            }
            Tf::VLog => {
                if y < 0.181 { (y - 0.125) / 5.6 } else { pow10((y - 0.598206) / 0.241514) - 0.00873 }
            }
            Tf::CanonLog3 => {
                0.9 * if y < 0.097465473 {
                    -(pow10((0.12783901 - y) / 0.36726845) - 1.0) / 14.98325
                } else if y <= 0.15277891 {
                    (y - 0.12512219) / 1.9754798
                } else {
                    (pow10((y - 0.12240537) / 0.36726845) - 1.0) / 14.98325
                }
            }
            Tf::Log3G10 => {
                if y < 0.0 { y / 15.1927 - 0.01 } else { (pow10(y / 0.224282) - 1.0) / 155.975327 - 0.01 }
            }
            Tf::FLog | Tf::FLog2 => {
                let (cut, a, b, c, d, e, f) = if self == Tf::FLog { FLOG } else { FLOG2 };
                if y >= e * cut + f { (pow10((y - d) / c) - b) / a } else { (y - f) / e }
            }
            Tf::NLog => {
                if y < 452.0 / 1023.0 { (y * 1023.0 / 650.0).powi(3) - 0.0075 } else { ((y * 1023.0 - 619.0) / 150.0).exp() }
            }
            Tf::BmdFilmGen5 => {
                let (a, b, c, d, e, cut) = BMD5;
                if y < d * cut + e { (y - e) / d } else { ((y - c) / a).exp() - b }
            }
            Tf::DLog => {
                if y <= 0.14 { (y - 0.0929) / 6.025 } else { (pow10((y - 0.584555) / 0.256663) - 0.0108) / 0.9892 }
            }
            Tf::AcesCct => {
                if y <= 0.155251141552511 { (y - 0.0729055341958355) / 10.5402377416545 } else { (y * 17.52 - 9.72).exp2() }
            }
        }
    }
}

const PQ: (f32, f32, f32, f32, f32) = (2610.0 / 16384.0, 2523.0 / 4096.0 * 128.0, 3424.0 / 4096.0, 2413.0 / 4096.0 * 32.0, 2392.0 / 4096.0 * 32.0);
const HLG: (f32, f32, f32) = (0.17883277, 0.28466892, 0.55991073);
/// Apple Log Profile white paper (2023): R0, Rt, sigma, beta, gamma, delta. Apple Log 2 keeps this curve.
const APPLE: (f32, f32, f32, f32, f32, f32) = (-0.05641088, 0.01, 47.28711236, 0.00964052, 0.08550479, 0.69336945);
/// ARRI LogC3 at EI 800: cut, a, b, c, d, e, f.
const LOGC3: (f32, f32, f32, f32, f32, f32, f32) = (0.010591, 5.555556, 0.052272, 0.247190, 0.385537, 5.367655, 0.092809);
const FLOG: (f32, f32, f32, f32, f32, f32, f32) = (0.00089, 0.555556, 0.009468, 0.344676, 0.790453, 8.735631, 0.092864);
const FLOG2: (f32, f32, f32, f32, f32, f32, f32) = (0.000889, 5.555556, 0.064829, 0.245281, 0.384316, 8.799461, 0.092864);
/// Blackmagic Film Gen5: A, B, C, D, E, linear cut.
const BMD5: (f32, f32, f32, f32, f32, f32) = (0.08692876065491224, 0.005494072432257808, 0.5300133392291939, 8.283605932402494, 0.09246575342465753, 0.005);

/// ARRI LogC4: a, b, c, s, t (from the LogC4 specification's definitions).
fn logc4() -> (f32, f32, f32, f32, f32) {
    let a = (2f64.powi(18) - 16.0) / 117.45;
    let b = (1023.0 - 95.0) / 1023.0;
    let c = 95.0 / 1023.0;
    let s = (7.0 * std::f64::consts::LN_2 * 2f64.powf(7.0 - 14.0 * c / b)) / (a * b);
    let t = (2f64.powf(14.0 * (-c / b) + 6.0) - 64.0) / a;
    (a as f32, b as f32, c as f32, s as f32, t as f32)
}

/// A camera or delivery setting: a gamut and curve picked together.
pub const PRESETS: &[(&str, Gamut, Tf)] = &[
    ("RustCut Wide Gamut / RustCut Log", Gamut::DissolveWide, Tf::DissolveLog),
    ("Rec.709 (gamma 2.4)", Gamut::Rec709, Tf::Gamma24),
    ("sRGB", Gamut::Rec709, Tf::Srgb),
    ("Rec.2020 (gamma 2.4)", Gamut::Rec2020, Tf::Gamma24),
    ("Rec.2100 PQ (HDR)", Gamut::Rec2020, Tf::Pq),
    ("Rec.2100 HLG (HDR)", Gamut::Rec2020, Tf::Hlg),
    ("P3-D65 (gamma 2.6)", Gamut::P3D65, Tf::Gamma26),
    ("ACES2065-1 (AP0 linear)", Gamut::AcesAp0, Tf::Linear),
    ("ACEScct", Gamut::AcesAp1, Tf::AcesCct),
    ("Apple Log (iPhone 15 Pro, 16 Pro)", Gamut::Rec2020, Tf::AppleLog),
    ("Apple Log 2 (iPhone 17 Pro)", Gamut::AppleWide, Tf::AppleLog),
    ("ARRI LogC3 / AWG3", Gamut::ArriWide3, Tf::ArriLogC3),
    ("ARRI LogC4 / AWG4", Gamut::ArriWide4, Tf::ArriLogC4),
    ("Sony S-Log3 / S-Gamut3.Cine", Gamut::SGamut3Cine, Tf::SLog3),
    ("Sony S-Log3 / S-Gamut3", Gamut::SGamut3, Tf::SLog3),
    ("Panasonic V-Log / V-Gamut", Gamut::VGamut, Tf::VLog),
    ("Canon Log 3 / Cinema Gamut", Gamut::CinemaGamut, Tf::CanonLog3),
    ("RED Log3G10 / REDWideGamutRGB", Gamut::RedWide, Tf::Log3G10),
    ("Fujifilm F-Log / F-Gamut", Gamut::Rec2020, Tf::FLog),
    ("Fujifilm F-Log2 / F-Gamut", Gamut::Rec2020, Tf::FLog2),
    ("Nikon N-Log", Gamut::Rec2020, Tf::NLog),
    ("Blackmagic Film Gen5", Gamut::BmdWideGen5, Tf::BmdFilmGen5),
    ("DJI D-Log / D-Gamut", Gamut::DGamut, Tf::DLog),
];

/// The name of a gamut and curve that belong together.
pub fn preset_name(gamut: Gamut, curve: Tf) -> &'static str {
    PRESETS.iter().find(|p| (p.1, p.2) == (gamut, curve)).map_or("Custom", |p| p.0)
}

/// A colour space transform's settings.
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
pub struct Cst {
    pub in_gamut: Gamut,
    pub in_curve: Tf,
    pub out_gamut: Gamut,
    pub out_curve: Tf,
    /// Roll highlights off smoothly into a display curve instead of clipping them.
    pub tone_map: bool,
}

impl Default for Cst {
    /// Our working space out to Rec.709: the usual last node.
    fn default() -> Self {
        Cst { in_gamut: Gamut::DissolveWide, in_curve: Tf::DissolveLog, out_gamut: Gamut::Rec709, out_curve: Tf::Gamma24, tone_map: true }
    }
}

/// A transform ready to run on pixels.
pub struct Prepared {
    cst: Cst,
    m: [f32; 9],
}

impl Cst {
    pub fn prepare(&self) -> Prepared {
        Prepared { cst: *self, m: gamut_matrix(self.in_gamut, self.out_gamut).map(|v| v as f32) }
    }
}

impl Prepared {
    pub fn apply(&self, c: [f32; 3]) -> [f32; 3] {
        let l = c.map(|v| self.cst.in_curve.decode(v));
        let m = &self.m;
        let o = [m[0] * l[0] + m[1] * l[1] + m[2] * l[2], m[3] * l[0] + m[4] * l[1] + m[5] * l[2], m[6] * l[0] + m[7] * l[1] + m[8] * l[2]];
        let roll = self.cst.tone_map && self.cst.out_curve.is_display();
        o.map(|v| self.cst.out_curve.encode(if roll { shoulder(v) } else { v }))
    }
}

/// Leaves values up to 0.8 alone, then bends everything above smoothly toward 1.0.
fn shoulder(x: f32) -> f32 {
    const K: f32 = 0.8;
    if x <= K {
        return x;
    }
    let t = (x - K) / (1.0 - K);
    K + (1.0 - K) * t / (1.0 + t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn curves_round_trip_and_hit_published_mid_grey() {
        for tf in Tf::ALL {
            for x in [-0.005f32, 0.0, 0.001, 0.01, 0.18, 0.9, 4.0] {
                // Some curves clip below black; check only where they're defined.
                if (tf == Tf::AppleLog && x < 0.0) || (tf == Tf::Pq || tf == Tf::Hlg || tf == Tf::NLog) && x < 0.0 {
                    continue;
                }
                let back = tf.decode(tf.encode(x));
                assert!((back - x).abs() < 1e-3 * x.abs().max(1.0), "{tf:?} {x} -> {back}");
            }
        }
        // 18% grey as the makers publish it: Sony "41% IRE" (code value 420 in a video-range file),
        // Panasonic 42%, ARRI LogC3 code 400.
        for (tf, want) in [(Tf::SLog3, (420.0 - 64.0) / 876.0), (Tf::VLog, (433.0 - 64.0) / 876.0), (Tf::ArriLogC3, 400.0 / 1023.0)] {
            let got = tf.encode(0.18);
            assert!((got - want).abs() < 1e-3, "{tf:?}: {got} vs {want}");
        }
    }

    /// Every curve and gamut against colour-science 0.4.7 (src/cst_reference.json, made by
    /// tools/cst_reference.py). Curves use the decoded-video convention: what a range-expanded file holds.
    #[test]
    fn matches_colour_science_reference() {
        let r: serde_json::Value = serde_json::from_str(include_str!("cst_reference.json")).unwrap();
        let mut bad = Vec::new();
        for (name, pts) in r["curves"].as_object().unwrap() {
            let tf = *Tf::ALL.iter().find(|t| format!("{t:?}") == *name).unwrap_or_else(|| panic!("{name}"));
            for p in pts.as_array().unwrap() {
                let (x, y) = (p[0].as_f64().unwrap() as f32, p[1].as_f64().unwrap() as f32);
                let got = tf.encode(x);
                if (got - y).abs() > 2e-4 * y.abs().max(1.0) {
                    bad.push(format!("{name} encode({x}) = {got}, want {y}"));
                }
                // Decoding goes back to the same light (curves that clip below black can't).
                let back = tf.decode(y);
                let clips = matches!(tf, Tf::AppleLog | Tf::Pq | Tf::Hlg) && x < 0.0;
                if !clips && (back - x).abs() > 5e-4 * x.abs().max(0.01) {
                    bad.push(format!("{name} decode({y}) = {back}, want {x}"));
                }
            }
        }
        for (name, want) in r["gamuts"].as_object().unwrap() {
            let g = *Gamut::ALL.iter().find(|g| format!("{g:?}") == *name).unwrap_or_else(|| panic!("{name}"));
            let m = gamut_matrix(g, Gamut::Rec2020);
            for (a, b) in m.iter().zip(want.as_array().unwrap()) {
                if (a - b.as_f64().unwrap()).abs() > 1e-4 {
                    bad.push(format!("{name} → Rec.2020: {m:?}"));
                    break;
                }
            }
        }
        assert!(bad.is_empty(), "{} mismatches:\n{}", bad.len(), bad.join("\n"));
    }

    #[test]
    fn gamut_matrices_match_published_ones() {
        // Apple Wide Gamut → ACES2065-1 with Bradford, as in the ACES OpenColorIO config.
        let m = gamut_matrix(Gamut::AppleWide, Gamut::AcesAp0);
        let want = [0.694961, 0.241405, 0.063634, 0.047363, 1.004296, -0.051659, -0.021990, -0.028989, 1.050979];
        for (a, b) in m.iter().zip(want) {
            assert!((a - b).abs() < 2e-3, "{m:?}");
        }
        // Rec.709 → Rec.2020 (ITU-R BT.2087), and white stays white everywhere.
        let m = gamut_matrix(Gamut::Rec709, Gamut::Rec2020);
        assert!((m[0] - 0.6274).abs() < 1e-3 && (m[1] - 0.3293).abs() < 1e-3);
        for g in Gamut::ALL {
            let w = apply(&gamut_matrix(g, Gamut::DissolveWide), [1.0, 1.0, 1.0]);
            // DJI's published matrix is rounded to 4 places, so its white is a hair off.
            let tol = if g == Gamut::DGamut { 5e-4 } else { 1e-6 };
            assert!(w.iter().all(|v| (v - 1.0).abs() < tol), "{g:?} {w:?}");
        }
    }

    #[test]
    fn log_to_working_space_and_out_to_rec709() {
        // Apple Log 2 mid grey → our space → Rec.709: a neutral grey at Rec.709's 18% code value.
        let grey = Tf::AppleLog.encode(0.18);
        let into = Cst { in_gamut: Gamut::AppleWide, in_curve: Tf::AppleLog, out_gamut: Gamut::DissolveWide, out_curve: Tf::DissolveLog, tone_map: false }.prepare();
        let w = into.apply([grey; 3]);
        let out = Cst::default().prepare().apply(w);
        let want = 0.18f32.powf(1.0 / 2.4);
        assert!(out.iter().all(|v| (v - want).abs() < 1e-3), "{out:?}");
        // Bright highlights roll off below 1.0 instead of clipping.
        let hot = Cst::default().prepare().apply([Tf::DissolveLog.encode(3.0); 3]);
        assert!(hot[0] < 1.0 && hot[0] > 0.95, "{hot:?}");
    }
}
