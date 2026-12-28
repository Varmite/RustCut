//! The effects library: one table (`SPECS`) of picture filters, generators, transitions and sound effects, and
//! how the picture ones render. An `Fx` in a project is just a name from the table and its values, so adding an
//! effect is a table row plus a match arm. Sound effects render in `afx`.
//! Pictures are premultiplied RGBA. Lengths are in units of the picture's height, so any size looks the same.

use serde::{Deserialize, Serialize};

use crate::comp::{Img, blur, luma, noise, par_rows, smoothstep};
use crate::motion::{self, Edge};
use crate::timeline::SEC;
use crate::track::{Mat3, invert, mul};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Group {
    Filter,
    Generator,
    Transition,
    Audio,
    AudioTransition,
}

pub struct Spec {
    pub group: Group,
    pub name: &'static str,
    /// Its folder in the Effects panel.
    pub cat: &'static str,
    /// Name, lowest, highest and default value.
    pub params: &'static [(&'static str, f32, f32, f32)],
    pub colors: &'static [(&'static str, [f32; 4])],
    /// A filter that never makes an opaque picture see-through.
    pub opaque: bool,
}

/// How a picture transition gets going and comes to rest.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum Ease {
    #[default]
    None,
    In,
    Out,
    InOut,
}

impl Ease {
    pub const ALL: [(Ease, &str, &str); 4] = [
        (Ease::None, "None", "The same speed all along"),
        (Ease::In, "In", "Starts gently"),
        (Ease::Out, "Out", "Ends gently"),
        (Ease::InOut, "In & Out", "Starts and ends gently"),
    ];

    fn is_none(&self) -> bool {
        *self == Ease::None
    }

    /// How far along it is at `k` of its time (0..1), and how fast it goes there (1: the usual speed).
    fn at(self, k: f32) -> (f32, f32) {
        match self {
            Ease::None => (k, 1.0),
            Ease::In => (k * k, 2.0 * k),
            Ease::Out => (k * (2.0 - k), 2.0 * (1.0 - k)),
            Ease::InOut => (k * k * (3.0 - 2.0 * k), 6.0 * k * (1.0 - k)),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Fx {
    /// `Spec::name`. A name this version doesn't know leaves the picture alone.
    pub name: String,
    pub v: Vec<f32>,
    #[serde(default)]
    pub colors: Vec<[f32; 4]>,
    /// Switched off (sound effects; picture ones switch their node off).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub off: bool,
    /// Transitions: motion blur, how long the shutter is open (0: none). Picture effects have theirs on the node.
    #[serde(default, skip_serializing_if = "crate::comp::no_shutter")]
    pub shutter: i64,
    /// Picture transitions.
    #[serde(default, skip_serializing_if = "Ease::is_none")]
    pub ease: Ease,
}

type P = &'static [(&'static str, f32, f32, f32)];
type C = &'static [(&'static str, [f32; 4])];
const fn filter(cat: &'static str, name: &'static str, params: P, colors: C) -> Spec {
    Spec { group: Group::Filter, name, cat, params, colors, opaque: true }
}
const fn clear(cat: &'static str, name: &'static str, params: P, colors: C) -> Spec {
    Spec { group: Group::Filter, name, cat, params, colors, opaque: false }
}
const fn generator(name: &'static str, params: P, colors: C) -> Spec {
    Spec { group: Group::Generator, name, cat: "Generators", params, colors, opaque: false }
}
const fn trans(cat: &'static str, name: &'static str, params: P, colors: C) -> Spec {
    Spec { group: Group::Transition, name, cat, params, colors, opaque: false }
}
const fn sound(cat: &'static str, name: &'static str, params: P) -> Spec {
    Spec { group: Group::Audio, name, cat, params, colors: &[], opaque: false }
}
const fn fade(name: &'static str) -> Spec {
    Spec { group: Group::AudioTransition, name, cat: "Cross Fades", params: &[], colors: &[], opaque: false }
}

const CX: (&str, f32, f32, f32) = ("Center X", 0.0, 1.0, 0.5);
const CY: (&str, f32, f32, f32) = ("Center Y", 0.0, 1.0, 0.5);
const AMOUNT: (&str, f32, f32, f32) = ("Amount", 0.0, 1.0, 1.0);
const SOFT: (&str, f32, f32, f32) = ("Softness", 0.0, 1.0, 0.05);
const DIR: (&str, f32, f32, f32) = ("Direction", 0.0, 3.0, 0.0);
const WHITE: [f32; 4] = [1.0; 4];
const BLACK: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

pub static SPECS: &[Spec] = &[
    // ---- filters
    filter("Blur", "Directional Blur", &[("Length", 0.0, 0.5, 0.08), ("Angle", -180.0, 180.0, 0.0)], &[]),
    filter("Blur", "Radial Blur", &[("Amount", 0.0, 60.0, 10.0), CX, CY], &[]),
    filter("Blur", "Zoom Blur", &[("Amount", 0.0, 1.0, 0.2), CX, CY], &[]),
    filter("Blur", "Lens Blur", &[("Radius", 0.0, 0.05, 0.012), ("Highlights", 0.0, 5.0, 1.0)], &[]),
    filter("Blur", "Tilt Shift", &[("Focus", 0.0, 1.0, 0.5), ("Range", 0.0, 1.0, 0.2), ("Blur", 0.0, 0.1, 0.02), ("Angle", -90.0, 90.0, 0.0)], &[]),
    filter("Blur", "Mosaic", &[("Cell Size", 0.002, 0.2, 0.03)], &[]),
    filter("Blur", "Soft Focus", &[("Amount", 0.0, 1.0, 0.5), ("Radius", 0.0, 0.1, 0.02)], &[]),
    filter("Color", "Black & White", &[AMOUNT, ("Red Weight", -1.0, 2.0, 0.3), ("Green Weight", -1.0, 2.0, 0.59), ("Blue Weight", -1.0, 2.0, 0.11)], &[]),
    filter("Color", "Sepia", &[AMOUNT], &[]),
    filter("Color", "Tint", &[("Amount", 0.0, 1.0, 0.5)], &[("Color", [1.0, 0.6, 0.2, 1.0])]),
    filter("Color", "Duotone", &[AMOUNT], &[("Shadows", [0.1, 0.05, 0.35, 1.0]), ("Highlights", [1.0, 0.8, 0.4, 1.0])]),
    filter("Color", "Exposure", &[("Stops", -5.0, 5.0, 0.0)], &[]),
    filter("Color", "White Balance", &[("Temperature", -1.0, 1.0, 0.0), ("Tint", -1.0, 1.0, 0.0)], &[]),
    filter("Color", "Vibrance", &[("Amount", -1.0, 2.0, 0.5)], &[]),
    filter("Color", "Hue Shift", &[("Degrees", -180.0, 180.0, 30.0)], &[]),
    filter("Color", "Color Isolation", &[("Hue", 0.0, 360.0, 0.0), ("Width", 5.0, 180.0, 40.0), AMOUNT], &[]),
    filter("Color", "Posterize", &[("Levels", 2.0, 32.0, 5.0)], &[]),
    filter("Color", "Threshold", &[("Level", 0.0, 1.0, 0.5), ("Softness", 0.0, 0.5, 0.02)], &[]),
    filter("Color", "Solarize", &[("Threshold", 0.0, 1.0, 0.5)], &[]),
    filter("Color", "Dehaze", &[("Amount", -1.0, 1.0, 0.4)], &[]),
    filter("Color", "Local Contrast", &[("Amount", -1.0, 3.0, 0.8), ("Radius", 0.002, 0.1, 0.03)], &[]),
    filter("Color", "Thermal", &[AMOUNT], &[]),
    filter("Looks", "Bleach Bypass", &[("Amount", 0.0, 1.0, 0.7)], &[]),
    filter("Looks", "Cross Process", &[("Amount", 0.0, 1.0, 0.7)], &[]),
    filter("Looks", "Teal & Orange", &[("Amount", 0.0, 1.0, 0.6)], &[]),
    filter("Looks", "Faded Film", &[("Amount", 0.0, 1.0, 0.6)], &[]),
    filter("Looks", "Night Vision", &[AMOUNT], &[]),
    filter("Looks", "Day for Night", &[("Amount", 0.0, 1.0, 0.8)], &[]),
    filter("Light", "Light Rays", &[("Length", 0.0, 1.0, 0.4), ("Threshold", 0.0, 1.0, 0.6), ("Brightness", 0.0, 4.0, 1.0), CX, ("Center Y", 0.0, 1.0, 0.2)], &[]),
    filter("Light", "Lens Flare", &[("Center X", 0.0, 1.0, 0.25), ("Center Y", 0.0, 1.0, 0.25), ("Brightness", 0.0, 3.0, 1.0), ("Scale", 0.1, 3.0, 1.0)], &[("Color", [1.0, 0.85, 0.6, 1.0])]),
    filter("Light", "Glint", &[("Length", 0.0, 0.5, 0.12), ("Threshold", 0.0, 1.0, 0.8), ("Brightness", 0.0, 4.0, 1.5), ("Points", 2.0, 8.0, 4.0), ("Angle", -90.0, 90.0, 0.0)], &[]),
    filter("Light", "Light Leak", &[("Amount", 0.0, 2.0, 0.8), ("Speed", 0.0, 3.0, 0.5)], &[("Color", [1.0, 0.45, 0.15, 1.0])]),
    filter("Light", "Halation", &[("Amount", 0.0, 2.0, 0.6), ("Radius", 0.0, 0.1, 0.02)], &[]),
    filter("Light", "Flicker", &[("Amount", 0.0, 1.0, 0.25), ("Speed", 0.5, 30.0, 12.0)], &[]),
    filter("Light", "Strobe", &[("Flashes per Second", 0.5, 15.0, 4.0), AMOUNT], &[("Color", WHITE)]),
    filter("Stylize", "Edge Detect", &[("Strength", 0.0, 10.0, 3.0)], &[]),
    filter("Stylize", "Pencil Sketch", &[("Strength", 0.0, 10.0, 4.0), ("Color", 0.0, 1.0, 0.0)], &[]),
    filter("Stylize", "Emboss", &[("Strength", 0.0, 10.0, 3.0), ("Angle", -180.0, 180.0, 45.0)], &[]),
    filter("Stylize", "Cartoon", &[("Levels", 2.0, 16.0, 6.0), ("Outlines", 0.0, 10.0, 4.0)], &[]),
    filter("Stylize", "Oil Paint", &[("Brush", 1.0, 8.0, 4.0)], &[]),
    filter("Stylize", "Halftone", &[("Dot Size", 0.004, 0.1, 0.015), ("Angle", -90.0, 90.0, 30.0), ("Color", 0.0, 1.0, 1.0)], &[]),
    filter("Stylize", "Crosshatch", &[("Spacing", 0.004, 0.05, 0.012)], &[("Ink", BLACK), ("Paper", [0.96, 0.94, 0.88, 1.0])]),
    filter("Stylize", "Stained Glass", &[("Cell Size", 0.01, 0.3, 0.06), ("Lead", 0.0, 0.3, 0.08)], &[]),
    filter("Stylize", "Dither", &[("Levels", 2.0, 16.0, 2.0), ("Pixel Size", 0.001, 0.02, 0.004)], &[]),
    filter("Stylize", "RGB Split", &[("Amount", 0.0, 0.1, 0.012), ("Angle", -180.0, 180.0, 0.0)], &[]),
    filter("Stylize", "Digital Glitch", &[("Amount", 0.0, 1.0, 0.5), ("Speed", 0.5, 30.0, 8.0)], &[]),
    clear("Stylize", "Drop Shadow", &[("Distance", 0.0, 0.2, 0.02), ("Angle", -180.0, 180.0, 45.0), ("Blur", 0.0, 0.1, 0.015), ("Opacity", 0.0, 1.0, 0.7)], &[("Color", BLACK)]),
    filter("Stylize", "Border", &[("Width", 0.0, 0.3, 0.02)], &[("Color", WHITE)]),
    filter("Stylize", "Letterbox", &[("Ratio", 1.0, 4.0, 2.39)], &[("Color", BLACK)]),
    filter("Texture", "Analog Tape", &[("Amount", 0.0, 1.0, 0.6)], &[]),
    filter("Texture", "Scan Lines", &[("Lines", 50.0, 1080.0, 270.0), ("Strength", 0.0, 1.0, 0.4)], &[]),
    filter("Texture", "Tube Screen", &[("Curve", 0.0, 1.0, 0.4), ("Strength", 0.0, 1.0, 0.5)], &[]),
    filter("Texture", "Film Damage", &[("Scratches", 0.0, 1.0, 0.5), ("Dust", 0.0, 1.0, 0.5), ("Weave", 0.0, 1.0, 0.3)], &[]),
    filter("Texture", "Paper", &[("Amount", 0.0, 1.0, 0.4), ("Scale", 0.1, 5.0, 1.0)], &[]),
    filter("Texture", "Snowfall", &[("Amount", 0.0, 1.0, 0.5), ("Flake Size", 0.2, 4.0, 1.0), ("Speed", 0.0, 3.0, 1.0)], &[]),
    filter("Texture", "Rainfall", &[("Amount", 0.0, 1.0, 0.5), ("Speed", 0.0, 3.0, 1.0), ("Slant", -1.0, 1.0, 0.15)], &[]),
    filter("Warp", "Lens Distortion", &[("Amount", -1.0, 1.0, 0.3)], &[]),
    filter("Warp", "Bulge", &[("Amount", -1.0, 1.0, 0.5), ("Radius", 0.01, 2.0, 0.4), CX, CY], &[]),
    filter("Warp", "Twirl", &[("Degrees", -720.0, 720.0, 120.0), ("Radius", 0.01, 2.0, 0.5), CX, CY], &[]),
    filter("Warp", "Ripple", &[("Height", 0.0, 0.1, 0.012), ("Wavelength", 0.01, 1.0, 0.12), ("Speed", -5.0, 5.0, 1.0), CX, CY], &[]),
    filter("Warp", "Wave", &[("Height", 0.0, 0.2, 0.02), ("Wavelength", 0.01, 2.0, 0.3), ("Speed", -5.0, 5.0, 0.5), ("Angle", -180.0, 180.0, 0.0)], &[]),
    filter("Warp", "Heat Haze", &[("Amount", 0.0, 0.1, 0.012), ("Scale", 0.1, 5.0, 1.0), ("Speed", 0.0, 5.0, 1.0)], &[]),
    filter("Warp", "Kaleidoscope", &[("Segments", 2.0, 24.0, 6.0), ("Angle", -180.0, 180.0, 0.0), CX, CY], &[]),
    filter("Warp", "Mirror", &[("Angle", -180.0, 180.0, 0.0), CX, CY], &[]),
    filter("Warp", "Polar", &[AMOUNT], &[]),
    filter("Warp", "Video Wall", &[("Columns", 1.0, 16.0, 3.0), ("Rows", 1.0, 16.0, 3.0)], &[]),
    clear("Transform", "Perspective", &[("Turn", -80.0, 80.0, 25.0), ("Tilt", -80.0, 80.0, 0.0), ("Zoom", 0.1, 4.0, 1.0)], &[]),
    clear("Transform", "Corner Pin", &[("Top Left X", -1.0, 2.0, 0.1), ("Top Left Y", -1.0, 2.0, 0.1), ("Top Right X", -1.0, 2.0, 0.9), ("Top Right Y", -1.0, 2.0, 0.2), ("Bottom Right X", -1.0, 2.0, 0.9), ("Bottom Right Y", -1.0, 2.0, 0.8), ("Bottom Left X", -1.0, 2.0, 0.1), ("Bottom Left Y", -1.0, 2.0, 0.9)], &[]),
    filter("Transform", "Camera Shake", &[("Amount", 0.0, 0.2, 0.015), ("Speed", 0.1, 20.0, 5.0), ("Rotation", 0.0, 10.0, 0.6), ("Zoom", 0.0, 0.3, 0.0), ("Roughness", 0.0, 1.0, 0.3), ("Variation", 0.0, 100.0, 0.0)], &[]),
    clear("Transform", "Spin", &[("Turns per Second", -4.0, 4.0, 0.25), ("Zoom", 0.1, 4.0, 1.0)], &[]),
    clear("Transform", "Skew", &[("Horizontal", -2.0, 2.0, 0.2), ("Vertical", -2.0, 2.0, 0.0)], &[]),
    filter("Repair", "Noise Reduction", &[("Strength", 0.0, 1.0, 0.3), ("Radius", 1.0, 5.0, 2.0)], &[]),
    filter("Repair", "Deinterlace", &[], &[]),
    filter("Repair", "Deband", &[("Strength", 0.0, 1.0, 0.4), ("Radius", 0.002, 0.05, 0.015)], &[]),
    // ---- generators
    generator("Solid Color", &[], &[("Color", [0.15, 0.3, 0.6, 1.0])]),
    generator("Four-Color Gradient", &[], &[("Top Left", [0.9, 0.3, 0.3, 1.0]), ("Top Right", [0.95, 0.8, 0.3, 1.0]), ("Bottom Left", [0.2, 0.3, 0.8, 1.0]), ("Bottom Right", [0.3, 0.8, 0.6, 1.0])]),
    generator("Color Bars", &[], &[]),
    generator("Test Bars", &[], &[]),
    generator("Gray Ramp", &[], &[]),
    generator("Gray Steps", &[("Steps", 2.0, 32.0, 11.0)], &[]),
    generator("Spectrum", &[], &[]),
    generator("Checkerboard", &[("Cell Size", 0.005, 0.5, 0.1)], &[("Color 1", WHITE), ("Color 2", BLACK)]),
    generator("Grid", &[("Spacing", 0.01, 0.5, 0.1), ("Line", 0.001, 0.05, 0.004)], &[("Lines", WHITE), ("Background", BLACK)]),
    generator("Stripes", &[("Width", 0.005, 0.5, 0.08), ("Angle", -180.0, 180.0, 45.0), ("Speed", -2.0, 2.0, 0.0)], &[("Color 1", [0.95, 0.75, 0.1, 1.0]), ("Color 2", BLACK)]),
    generator("Clouds", &[("Scale", 0.2, 10.0, 2.0), ("Speed", 0.0, 3.0, 0.3), ("Contrast", 0.1, 4.0, 1.5)], &[("Low", [0.1, 0.25, 0.55, 1.0]), ("High", WHITE)]),
    generator("Plasma", &[("Scale", 0.2, 10.0, 2.0), ("Speed", 0.0, 3.0, 0.5)], &[]),
    generator("Static", &[("Size", 0.001, 0.02, 0.003)], &[]),
    generator("Starfield", &[("Density", 0.0, 1.0, 0.5), ("Speed", 0.0, 3.0, 0.5)], &[]),
    generator("Sunburst", &[("Rays", 2.0, 64.0, 16.0), ("Speed", -2.0, 2.0, 0.1), CX, CY], &[("Color 1", [0.95, 0.5, 0.2, 1.0]), ("Color 2", [1.0, 0.85, 0.5, 1.0])]),
    generator("Bokeh Lights", &[("Size", 0.02, 0.3, 0.1), ("Speed", 0.0, 3.0, 0.4)], &[("Color", [1.0, 0.7, 0.35, 1.0]), ("Background", [0.03, 0.02, 0.06, 1.0])]),
    generator("Countdown", &[("From", 1.0, 60.0, 5.0)], &[("Color", BLACK), ("Background", [0.8, 0.8, 0.78, 1.0])]),
    // ---- transitions
    trans("Dissolve", "Cross Dissolve", &[], &[]),
    trans("Dissolve", "Additive Dissolve", &[], &[]),
    trans("Dissolve", "Lighten Dissolve", &[], &[]),
    trans("Dissolve", "Blur Dissolve", &[("Blur", 0.0, 0.2, 0.05)], &[]),
    trans("Dissolve", "Dip to Color", &[], &[("Color", BLACK)]),
    trans("Dissolve", "Flash", &[("Brightness", 0.0, 4.0, 1.5)], &[("Color", WHITE)]),
    trans("Dissolve", "Smooth Cut", &[("Mode", 0.0, 1.0, 1.0)], &[]),
    trans("Dissolve", "Noise Dissolve", &[("Scale", 0.5, 20.0, 5.0), ("Softness", 0.0, 1.0, 0.1)], &[]),
    trans("Iris", "Oval Iris", &[SOFT, CX, CY], &[]),
    trans("Iris", "Square Iris", &[SOFT, CX, CY], &[]),
    trans("Iris", "Diamond Iris", &[SOFT, CX, CY], &[]),
    trans("Iris", "Triangle Iris", &[SOFT, CX, CY], &[]),
    trans("Iris", "Pentagon Iris", &[SOFT, CX, CY], &[]),
    trans("Iris", "Hexagon Iris", &[SOFT, CX, CY], &[]),
    trans("Iris", "Cross Iris", &[SOFT, CX, CY], &[]),
    trans("Iris", "Star Iris", &[SOFT, CX, CY], &[]),
    trans("Iris", "Heart Iris", &[SOFT, CX, CY], &[]),
    trans("Iris", "Eye Iris", &[SOFT, CX, CY], &[]),
    trans("Wipe", "Edge Wipe", &[SOFT, ("Angle", -180.0, 180.0, 0.0)], &[]),
    trans("Wipe", "Center Wipe", &[SOFT, ("Angle", -180.0, 180.0, 0.0)], &[]),
    trans("Wipe", "Clock Wipe", &[SOFT, CX, CY], &[]),
    trans("Wipe", "Fan Wipe", &[SOFT, CX, CY], &[]),
    trans("Wipe", "Spiral Wipe", &[SOFT, ("Turns", 1.0, 10.0, 3.0)], &[]),
    trans("Wipe", "Venetian Blinds", &[SOFT, ("Angle", -180.0, 180.0, 90.0), ("Blinds", 2.0, 40.0, 10.0)], &[]),
    trans("Wipe", "Band Wipe", &[SOFT, ("Bands", 2.0, 40.0, 8.0)], &[]),
    trans("Wipe", "Checker Wipe", &[SOFT, ("Cells", 2.0, 30.0, 8.0)], &[]),
    trans("Wipe", "X Wipe", &[SOFT], &[]),
    trans("Wipe", "Random Blocks", &[("Cells", 2.0, 60.0, 14.0)], &[]),
    trans("Motion", "Push", &[DIR], &[]),
    trans("Motion", "Slide", &[DIR], &[]),
    trans("Motion", "Slide Away", &[DIR], &[]),
    trans("Motion", "Split", &[DIR], &[]),
    trans("Motion", "Barn Door", &[DIR], &[]),
    trans("Motion", "Whip Pan", &[DIR, ("Blur", 0.0, 1.0, 0.4)], &[]),
    trans("Motion", "Zoom Through", &[("Zoom", 1.0, 10.0, 4.0)], &[]),
    trans("Motion", "Cross Zoom", &[("Blur", 0.0, 1.0, 0.5)], &[]),
    trans("Motion", "Shrink", &[], &[]),
    trans("Motion", "Grow", &[], &[]),
    trans("Motion", "Spin Away", &[("Turns", -4.0, 4.0, 1.0)], &[]),
    trans("Motion", "Flip Over", &[DIR], &[]),
    trans("Motion", "Cube Turn", &[], &[]),
    trans("Stylize", "Glitch Cut", &[("Amount", 0.0, 1.0, 0.7)], &[]),
    trans("Stylize", "Pixelate", &[("Cell Size", 0.01, 0.3, 0.12)], &[]),
    trans("Stylize", "Ripple Dissolve", &[("Height", 0.0, 0.2, 0.05)], &[]),
    trans("Stylize", "Light Burn", &[], &[("Color", [1.0, 0.5, 0.15, 1.0])]),
    // ---- sound
    sound("EQ & Filters", "Equalizer", &[("Low (dB)", -24.0, 24.0, 0.0), ("Mid (dB)", -24.0, 24.0, 0.0), ("Mid Frequency", 200.0, 8000.0, 1000.0), ("High (dB)", -24.0, 24.0, 0.0)]),
    sound("EQ & Filters", "High Pass", &[("Frequency", 20.0, 5000.0, 100.0)]),
    sound("EQ & Filters", "Low Pass", &[("Frequency", 200.0, 20000.0, 6000.0)]),
    sound("EQ & Filters", "Telephone", &[AMOUNT]),
    sound("Dynamics", "Compressor", &[("Threshold (dB)", -60.0, 0.0, -20.0), ("Ratio", 1.0, 20.0, 4.0), ("Attack (ms)", 0.1, 200.0, 10.0), ("Release (ms)", 5.0, 2000.0, 150.0), ("Make-up (dB)", 0.0, 30.0, 4.0)]),
    sound("Dynamics", "Limiter", &[("Ceiling (dB)", -30.0, 0.0, -1.0), ("Gain (dB)", 0.0, 30.0, 0.0)]),
    sound("Dynamics", "Noise Gate", &[("Threshold (dB)", -80.0, 0.0, -45.0), ("Release (ms)", 5.0, 2000.0, 150.0)]),
    sound("Repair", "De-Esser", &[("Frequency", 2000.0, 12000.0, 6000.0), ("Threshold (dB)", -60.0, 0.0, -30.0)]),
    sound("Repair", "Hum Remover", &[("Frequency", 40.0, 70.0, 50.0)]),
    sound("Space", "Reverb", &[("Room Size", 0.0, 1.0, 0.6), ("Damping", 0.0, 1.0, 0.4), ("Mix", 0.0, 1.0, 0.3)]),
    sound("Space", "Echo", &[("Time (ms)", 10.0, 2000.0, 350.0), ("Feedback", 0.0, 0.95, 0.4), ("Mix", 0.0, 1.0, 0.35)]),
    sound("Space", "Stereo Width", &[("Width", 0.0, 3.0, 1.5)]),
    sound("Space", "Auto Pan", &[("Rate (Hz)", 0.05, 10.0, 0.5), ("Depth", 0.0, 1.0, 0.8)]),
    sound("Space", "Mono", &[]),
    sound("Space", "Center Cut", &[AMOUNT]),
    sound("Modulation", "Chorus", &[("Rate (Hz)", 0.05, 10.0, 0.8), ("Depth", 0.0, 1.0, 0.5), ("Mix", 0.0, 1.0, 0.5)]),
    sound("Modulation", "Flanger", &[("Rate (Hz)", 0.05, 10.0, 0.3), ("Depth", 0.0, 1.0, 0.7), ("Feedback", 0.0, 0.95, 0.5)]),
    sound("Modulation", "Phaser", &[("Rate (Hz)", 0.05, 10.0, 0.4), ("Depth", 0.0, 1.0, 0.7), ("Mix", 0.0, 1.0, 0.5)]),
    sound("Modulation", "Tremolo", &[("Rate (Hz)", 0.1, 20.0, 5.0), ("Depth", 0.0, 1.0, 0.6)]),
    sound("Modulation", "Vibrato", &[("Rate (Hz)", 0.1, 15.0, 5.0), ("Depth", 0.0, 1.0, 0.3)]),
    sound("Character", "Pitch", &[("Semitones", -24.0, 24.0, 4.0)]),
    sound("Character", "Distortion", &[("Drive", 1.0, 50.0, 8.0), ("Mix", 0.0, 1.0, 1.0)]),
    sound("Character", "Bit Crusher", &[("Bits", 2.0, 16.0, 8.0), ("Hold", 1.0, 50.0, 6.0)]),
    sound("Character", "Robot", &[("Frequency", 20.0, 1000.0, 70.0), ("Mix", 0.0, 1.0, 0.8)]),
    fade("Equal Power Fade"),
    fade("Linear Fade"),
    fade("Smooth Fade"),
];

pub fn spec(name: &str) -> Option<&'static Spec> {
    SPECS.iter().find(|s| s.name == name)
}

impl Fx {
    pub fn new(s: &Spec) -> Self {
        let shutter = if travels(s) { crate::comp::SHUTTER } else { 0 };
        Self { name: s.name.into(), v: s.params.iter().map(|p| p.3).collect(), colors: s.colors.iter().map(|c| c.1).collect(), off: false, shutter, ease: Ease::None }
    }

    pub fn named(name: &str) -> Self {
        spec(name).map_or_else(|| Self { name: name.into(), v: Vec::new(), colors: Vec::new(), off: false, shutter: 0, ease: Ease::None }, Self::new)
    }

    /// Between two opaque pictures, this transition never shows what's under them.
    pub fn covers(&self) -> bool {
        self.spec().is_some_and(|s| matches!(s.cat, "Dissolve" | "Iris" | "Wipe"))
    }

    pub fn spec(&self) -> Option<&'static Spec> {
        spec(&self.name)
    }

    /// Value `i`, kept within its range (projects can be edited by hand).
    pub fn p(&self, i: usize) -> f32 {
        let Some(&(_, lo, hi, default)) = self.spec().and_then(|s| s.params.get(i)) else { return 0.0 };
        self.v.get(i).copied().filter(|v| v.is_finite()).unwrap_or(default).clamp(lo, hi)
    }

    /// Colour `i`, premultiplied.
    fn c(&self, i: usize) -> [f32; 4] {
        let [r, g, b, a] = self.colors.get(i).copied().or(self.spec().and_then(|s| s.colors.get(i)).map(|c| c.1)).unwrap_or(BLACK);
        [r * a, g * a, b * a, a]
    }
}

// ---- helpers ---------------------------------------------------------------------------------

fn mix(a: [f32; 4], b: [f32; 4], k: f32) -> [f32; 4] {
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * k)
}

fn mix3(a: [f32; 3], b: [f32; 3], k: f32) -> [f32; 3] {
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * k)
}

fn over(top: [f32; 4], under: [f32; 4]) -> [f32; 4] {
    std::array::from_fn(|i| top[i] + under[i] * (1.0 - top[3]))
}

fn luma3(c: [f32; 3]) -> f32 {
    luma([c[0], c[1], c[2], 1.0])
}

/// A new picture from a function of the pixel position.
fn paint(w: usize, h: usize, f: impl Fn(usize, usize) -> [f32; 4] + Sync) -> Img {
    let mut out = Img::new(w, h);
    par_rows(&mut out.px, w, |y, row| row.iter_mut().enumerate().for_each(|(x, p)| *p = f(x, y)));
    out
}

/// Change each pixel's colour (not premultiplied); its alpha stays.
fn recolor(src: &Img, f: impl Fn(usize, usize, [f32; 3]) -> [f32; 3] + Sync) -> Img {
    paint(src.w, src.h, |x, y| {
        let p = src.px[y * src.w + x];
        if p[3] <= 0.0 {
            return p;
        }
        // Within a generous HDR range, so extreme settings can't overflow.
        let c = f(x, y, [p[0] / p[3], p[1] / p[3], p[2] / p[3]]).map(|v| v.clamp(0.0, 16.0));
        [c[0] * p[3], c[1] * p[3], c[2] * p[3], p[3]]
    })
}

/// Position of a pixel from the picture's centre, in picture heights.
fn uv(src: &Img, x: usize, y: usize) -> [f32; 2] {
    let h = src.h as f32;
    [(x as f32 + 0.5 - src.w as f32 / 2.0) / h, (y as f32 + 0.5 - h / 2.0) / h]
}

/// The picture at a `uv` position, edge pixels repeated outside it.
fn get(src: &Img, u: f32, v: f32) -> [f32; 4] {
    let (w, h) = (src.w as f32, src.h as f32);
    let (x, y) = (u * h + w / 2.0 - 0.5, v * h + h / 2.0 - 0.5);
    if !(x.is_finite() && y.is_finite()) {
        return [0.0; 4];
    }
    let (x, y) = (x.clamp(0.0, (w - 1.0).max(0.0)), y.clamp(0.0, (h - 1.0).max(0.0)));
    let (x0, y0) = (x as usize, y as usize);
    let (fx, fy) = (x - x0 as f32, y - y0 as f32);
    let (right, down) = ((x0 + 1 < src.w) as usize, if y0 + 1 < src.h { src.w } else { 0 });
    let i = y0 * src.w + x0;
    let (a, b, c, d) = (&src.px[i], &src.px[i + right], &src.px[i + down], &src.px[i + down + right]);
    let (ka, kb, kc, kd) = ((1.0 - fx) * (1.0 - fy), fx * (1.0 - fy), (1.0 - fx) * fy, fx * fy);
    std::array::from_fn(|i| a[i] * ka + b[i] * kb + c[i] * kc + d[i] * kd)
}

/// The same, transparent outside the picture.
fn get_clear(src: &Img, u: f32, v: f32) -> [f32; 4] {
    let (w, h) = (src.w as f32, src.h as f32);
    let (x, y) = (u * h + w / 2.0, v * h + h / 2.0);
    if x >= 0.0 && x < w && y >= 0.0 && y < h { get(src, u, v) } else { [0.0; 4] }
}

/// Every pixel fetched from somewhere else.
fn warp(src: &Img, f: impl Fn(f32, f32) -> [f32; 2] + Sync) -> Img {
    paint(src.w, src.h, |x, y| {
        let [u, v] = uv(src, x, y);
        let q = f(u, v);
        get(src, q[0], q[1])
    })
}

/// The average of `n` samples along a path (`f` gives the position for 0..1).
fn smear(src: &Img, n: usize, f: impl Fn(f32, f32, f32) -> [f32; 2] + Sync) -> Img {
    paint(src.w, src.h, |x, y| {
        let [u, v] = uv(src, x, y);
        let mut sum = [0.0; 4];
        for i in 0..n {
            let q = f(u, v, i as f32 / (n - 1).max(1) as f32);
            let c = get(src, q[0], q[1]);
            (0..4).for_each(|k| sum[k] += c[k]);
        }
        sum.map(|s| s / n as f32)
    })
}

/// Run a blur on the picture at half its size when it's strong enough (`far`) that nobody can tell.
fn halved(src: &Img, far: bool, f: impl Fn(&Img) -> Img) -> Img {
    // Even sizes only: an odd one would shift the picture by half a pixel.
    if far && src.w % 2 == 0 && src.h % 2 == 0 { f(&src.clone().fit(src.w / 2, src.h / 2)).fit(src.w, src.h) } else { f(src) }
}

fn rot(p: [f32; 2], a: f32) -> [f32; 2] {
    let (s, c) = a.sin_cos();
    [p[0] * c - p[1] * s, p[0] * s + p[1] * c]
}

/// Smooth noise, -1..1.
fn vnoise(x: f32, y: f32, seed: u32) -> f32 {
    let (x0, y0) = (x.floor(), y.floor());
    let (fx, fy) = (smoothstep(0.0, 1.0, x - x0), smoothstep(0.0, 1.0, y - y0));
    let n = |dx: i32, dy: i32| noise((x0 as i32).wrapping_add(dx) as u32, (y0 as i32).wrapping_add(dy) as u32, seed);
    let (a, b) = (n(0, 0) + (n(1, 0) - n(0, 0)) * fx, n(0, 1) + (n(1, 1) - n(0, 1)) * fx);
    a + (b - a) * fy
}

/// Cloudy noise, about -1..1.
fn fbm(x: f32, y: f32, seed: u32) -> f32 {
    (0..4).map(|i| vnoise(x * (1 << i) as f32, y * (1 << i) as f32, seed + i as u32) / (1 << i) as f32).sum::<f32>() / 1.4
}

fn hue_color(h: f32) -> [f32; 3] {
    let h = h.rem_euclid(360.0) / 60.0;
    [((h - 3.0).abs() - 1.0).clamp(0.0, 1.0), (2.0 - (h - 2.0).abs()).clamp(0.0, 1.0), (2.0 - (h - 4.0).abs()).clamp(0.0, 1.0)]
}

/// Turn the hue, keeping luma.
fn hue_turn(c: [f32; 3], degrees: f32) -> [f32; 3] {
    let (s, k) = degrees.to_radians().sin_cos();
    let m = [
        [0.2126 + 0.7874 * k - 0.2126 * s, 0.7152 - 0.7152 * k - 0.7152 * s, 0.0722 - 0.0722 * k + 0.9278 * s],
        [0.2126 - 0.2126 * k + 0.143 * s, 0.7152 + 0.2848 * k + 0.14 * s, 0.0722 - 0.0722 * k - 0.283 * s],
        [0.2126 - 0.2126 * k - 0.7874 * s, 0.7152 - 0.7152 * k + 0.7152 * s, 0.0722 + 0.9278 * k + 0.0722 * s],
    ];
    m.map(|r| r[0] * c[0] + r[1] * c[1] + r[2] * c[2])
}

/// How strongly luma changes at a pixel, and which way.
fn gradient(src: &Img, x: usize, y: usize) -> [f32; 2] {
    let d = (src.h / 540).max(1);
    let l = |x: usize, y: usize| luma(src.px[y.min(src.h - 1) * src.w + x.min(src.w - 1)]);
    let (x0, y0) = (x.saturating_sub(d), y.saturating_sub(d));
    [l(x + d, y) - l(x0, y), l(x, y + d) - l(x, y0)]
}

fn radius(src: &Img, r: f32) -> usize {
    (r * src.h as f32).round().max(0.0) as usize
}

/// Bright parts only, for lights and glows.
fn bright(src: &Img, threshold: f32) -> Img {
    paint(src.w, src.h, |x, y| {
        let p = src.px[y * src.w + x];
        let k = smoothstep(threshold, (threshold + 0.2).min(1.2), luma(p));
        [p[0] * k, p[1] * k, p[2] * k, 0.0]
    })
}

fn add(src: &Img, light: &Img, gain: f32) -> Img {
    paint(src.w, src.h, |x, y| {
        let (a, b) = (src.px[y * src.w + x], light.px[y * src.w + x]);
        [a[0] + b[0] * gain, a[1] + b[1] * gain, a[2] + b[2] * gain, a[3]]
    })
}

/// The colour (straight) and strength of a falling-particles layer at a position.
fn flakes(u: f32, v: f32, seed: u32, cell: [f32; 2], fall: f32, amount: f32) -> Option<([f32; 2], f32)> {
    let (x, y) = (u / cell[0], (v - fall) / cell[1]);
    let (cx, cy) = (x.floor(), y.floor());
    let r = |s: u32| noise(cx as i32 as u32, cy as i32 as u32, seed + s) * 0.5 + 0.5;
    (r(0) < amount).then(|| ([(x - cx - 0.25 - r(1) * 0.5) * cell[0], (y - cy - 0.25 - r(2) * 0.5) * cell[1]], r(3)))
}

// ---- effects that move the whole picture -----------------------------------------------------

/// A hand's unsteadiness at `s`, -1..1: a slow sway, with quicker and smaller shakes on top as `rough` grows.
fn sway(s: f64, rough: f32, lane: u32, seed: u32) -> f32 {
    let one = |s: f64, k: u32| {
        let i = s.floor();
        let n = |d: i64| noise((i as i64 + d) as u32, lane + 100 * k, seed);
        n(0) + (n(1) - n(0)) * smoothstep(0.0, 1.0, (s - i) as f32)
    };
    (one(s, 0) + rough * (0.5 * one(s * 2.3, 1) + 0.3 * one(s * 5.1, 2))) / (1.0 + 0.8 * rough)
}

/// Where Corner Pin puts the picture's corners, clockwise from the top left.
pub fn corners(fx: &Fx) -> [[f32; 2]; 4] {
    std::array::from_fn(|i| [fx.p(2 * i), fx.p(2 * i + 1)])
}

/// Where an effect that moves the picture as a whole puts it at `t`, in normalised coordinates, and what lies outside
/// it. None for every other effect. Between two frames too: motion blur asks for many moments of one.
pub fn placement(fx: &Fx, t: i64, aspect: f32) -> Option<(Mat3, Edge)> {
    let secs = (t as f64 / SEC as f64).rem_euclid(36000.0);
    let p = |i: usize| fx.p(i) as f64;
    let deg = |i: usize| fx.p(i).to_radians() as f64;
    if fx.name == "Corner Pin" {
        // Corners pulled onto one line leave nothing to see.
        let to = corners(fx).map(|c| c.map(f64::from));
        return Some((crate::track::fit(crate::track::Motion::Perspective, &[[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]], &to).unwrap_or([0.0; 9]), Edge::Clear));
    }
    // Each says where a spot of the result comes from, in heights from the middle.
    let (from, edge) = match fx.name.as_str() {
        "Camera Shake" => {
            let n = |lane| sway(secs * p(1), fx.p(4), lane, 71 + fx.p(5).round() as u32 * 10 + lane % 7) as f64;
            // Zoomed in just enough that the edges stay hidden.
            let z = (1.0 + p(3) * n(3)) / ((1.0 + 2.0 * p(0) + deg(2).sin().abs() * aspect as f64) * (1.0 + p(3)));
            let mut m = turn(deg(2) * n(5), z);
            (m[2], m[5]) = (p(0) * n(0) * z, p(0) * n(9) * z);
            (m, Edge::Repeat)
        }
        "Spin" => (turn(-secs * p(0) * std::f64::consts::TAU, 1.0 / p(1)), Edge::Clear),
        "Skew" => ([1., p(0), 0., p(1), 1., 0., 0., 0., 1.], Edge::Clear),
        "Perspective" => {
            // Where the ray through each spot meets the turned picture (seen from 1.5 heights away).
            let ((sy, cy), (sx, cx)) = (deg(0).sin_cos(), deg(1).sin_cos());
            let (eye, k) = (1.5, 1.0 / p(2));
            let n = [sy * cx, -sx, cy * cx];
            let e = eye * n[2];
            let across = [e * cy + eye * sy * n[0], eye * sy * n[1]].map(|v| v * k);
            let down = [e * sy * sx - eye * cy * sx * n[0], e * cx - eye * cy * sx * n[1]].map(|v| v * k);
            ([across[0], across[1], 0., down[0], down[1], 0., n[0] * k, n[1] * k, e], Edge::Clear)
        }
        _ => return None,
    };
    Some((normal(&from, aspect), edge))
}

/// Turned by `a` and `k` times bigger.
fn turn(a: f64, k: f64) -> Mat3 {
    [a.cos() * k, -a.sin() * k, 0., a.sin() * k, a.cos() * k, 0., 0., 0., 1.]
}

/// A matrix that says where each spot comes from, in heights from the middle, as one that says where the picture goes,
/// in normalised coordinates.
fn normal(from: &Mat3, aspect: f32) -> Mat3 {
    let a = aspect as f64;
    let (there, back) = ([a, 0., -a / 2.0, 0., 1., -0.5, 0., 0., 1.], [1.0 / a, 0., 0.5, 0., 1., 0.5, 0., 0., 1.]);
    // Turned edge-on or without any size: nothing to see.
    invert(&mul(&back, &mul(from, &there))).unwrap_or([0.0; 9])
}

// ---- filters and generators ------------------------------------------------------------------

/// A filter's result for `src`, or a generator's picture (`src` then gives the size). `t` is source time.
pub fn render(fx: &Fx, src: &Img, t: i64) -> Img {
    let (w, h) = (src.w, src.h);
    if let Some((m, edge)) = placement(fx, t, w as f32 / h.max(1) as f32) {
        return motion::warp(src, &m, edge);
    }
    let secs = (t as f64 / SEC as f64).rem_euclid(36000.0) as f32;
    let aspect = w as f32 / h.max(1) as f32;
    let p = |i: usize| fx.p(i);
    let deg = |i: usize| fx.p(i).to_radians();
    let center = |i: usize| [(p(i) - 0.5) * aspect, p(i + 1) - 0.5];
    // A random number that changes `rate` times a second.
    let tick = |rate: f32| (secs * rate).floor() as i32 as u32;
    if w == 0 || h == 0 {
        return src.clone();
    }
    match fx.name.as_str() {
        "Directional Blur" => {
            let (s, c) = deg(1).sin_cos();
            halved(src, p(0) * h as f32 > 24.0, |src| smear(src, 48, |u, v, k| [u + c * p(0) * (k - 0.5), v + s * p(0) * (k - 0.5)]))
        }
        "Radial Blur" => {
            let o = center(1);
            smear(src, 48, |u, v, k| {
                let q = rot([u - o[0], v - o[1]], deg(0) * (k - 0.5));
                [q[0] + o[0], q[1] + o[1]]
            })
        }
        "Zoom Blur" => {
            let o = center(1);
            smear(src, 48, |u, v, k| {
                let z = 1.0 - p(0) * k;
                [o[0] + (u - o[0]) * z, o[1] + (v - o[1]) * z]
            })
        }
        "Lens Blur" => halved(src, p(0) * h as f32 > 6.0, |src| paint(src.w, src.h, |x, y| {
            let [u, v] = uv(src, x, y);
            let (mut sum, mut n) = ([0.0; 4], 0.0);
            // Points spread evenly over a disc (a sunflower pattern); bright ones count for more.
            for i in 0..64 {
                let (r, a) = (((i as f32 + 0.5) / 64.0).sqrt() * p(0), i as f32 * 2.399_963);
                let c = get(src, u + r * a.cos(), v + r * a.sin());
                let k = 1.0 + p(1) * luma(c).max(0.0).powi(4).min(100.0);
                (0..4).for_each(|j| sum[j] += c[j] * k);
                n += k;
            }
            sum.map(|s| s / n)
        })),
        "Tilt Shift" => {
            let r = radius(src, p(2));
            let (half, full) = (blur(src, r / 2, r / 2), blur(src, r, r));
            paint(w, h, |x, y| {
                let q = rot(uv(src, x, y), -deg(3));
                let k = smoothstep(p(1) / 2.0, p(1) / 2.0 + 0.3, (q[1] - (p(0) - 0.5)).abs()) * 2.0;
                let i = y * w + x;
                if k < 1.0 { mix(src.px[i], half.px[i], k) } else { mix(half.px[i], full.px[i], k - 1.0) }
            })
        }
        "Mosaic" => mosaic(src, p(0)),
        "Soft Focus" => {
            let b = blur(src, radius(src, p(1)), radius(src, p(1)));
            paint(w, h, |x, y| {
                let (a, b) = (src.px[y * w + x], b.px[y * w + x]);
                // The blur screened over the picture, so highlights bloom.
                mix(a, std::array::from_fn(|i| if i == 3 { a[3] } else { a[i] + b[i] - (a[i] * b[i]).min(a[i].min(b[i])) }), p(0) * 0.7)
            })
        }
        "Black & White" => recolor(src, |_, _, c| mix3(c, [c[0] * p(1) + c[1] * p(2) + c[2] * p(3); 3], p(0))),
        "Sepia" => recolor(src, |_, _, c| {
            let l = luma3(c);
            mix3(c, [l * 1.2, l * 0.98, l * 0.72], p(0))
        }),
        "Tint" => {
            let t = fx.c(0);
            recolor(src, |_, _, c| {
                let l = luma3(c);
                mix3(c, [t[0] * l * 1.5, t[1] * l * 1.5, t[2] * l * 1.5], p(0))
            })
        }
        "Duotone" => {
            let (a, b) = (fx.c(0), fx.c(1));
            recolor(src, |_, _, c| {
                let m = mix(a, b, luma3(c).clamp(0.0, 1.0));
                mix3(c, [m[0], m[1], m[2]], p(0))
            })
        }
        "Exposure" => recolor(src, |_, _, c| {
            // In linear light, as a camera would.
            let k = p(0).exp2();
            c.map(|v| (v.max(0.0).powf(2.2) * k).powf(1.0 / 2.2))
        }),
        "White Balance" => recolor(src, |_, _, c| [c[0] * (1.0 + 0.3 * p(0) + 0.1 * p(1)), c[1] * (1.0 - 0.2 * p(1)), c[2] * (1.0 - 0.3 * p(0) + 0.1 * p(1))]),
        "Vibrance" => recolor(src, |_, _, c| {
            let (hi, lo) = (c[0].max(c[1]).max(c[2]), c[0].min(c[1]).min(c[2]));
            let sat = if hi > 0.0 { (hi - lo) / hi } else { 0.0 };
            mix3([luma3(c); 3], c, 1.0 + p(0) * (1.0 - sat))
        }),
        "Hue Shift" => recolor(src, |_, _, c| hue_turn(c, p(0))),
        "Color Isolation" => {
            let q = crate::grade::Qualifier { hue: p(0), width: p(1), sat: [0.15, 1.0], soft: 0.08, ..Default::default() };
            recolor(src, |_, _, c| mix3(c, [luma3(c); 3], p(2) * (1.0 - q.matte(c))))
        }
        "Posterize" => {
            let n = p(0).round() - 1.0;
            recolor(src, |_, _, c| c.map(|v| (v.clamp(0.0, 1.0) * n).round() / n))
        }
        "Threshold" => recolor(src, |_, _, c| [smoothstep(p(0) - p(1), p(0) + p(1) + 1e-3, luma3(c)); 3]),
        "Solarize" => recolor(src, |_, _, c| c.map(|v| if v > p(0) { 1.0 - v } else { v })),
        "Dehaze" => recolor(src, |_, _, c| {
            let haze = p(0) * 0.35;
            c.map(|v| (v - haze) / (1.0 - haze).max(0.1) * (1.0 + p(0) * 0.15))
        }),
        "Local Contrast" => {
            let r = radius(src, p(1)).max(1);
            let b = blur(src, r, r);
            recolor(src, |x, y, c| {
                let q = b.px[y * w + x];
                let d = (luma3(c) - luma(q) / q[3].max(1e-3)) * p(0);
                c.map(|v| v + d)
            })
        }
        "Thermal" => recolor(src, |_, _, c| {
            const HEAT: [[f32; 3]; 6] = [[0.0, 0.0, 0.1], [0.25, 0.0, 0.6], [0.8, 0.1, 0.5], [1.0, 0.45, 0.1], [1.0, 0.9, 0.2], [1.0, 1.0, 1.0]];
            let l = luma3(c).clamp(0.0, 1.0) * 5.0;
            let i = (l as usize).min(4);
            mix3(c, mix3(HEAT[i], HEAT[i + 1], l - i as f32), p(0))
        }),
        "Bleach Bypass" => recolor(src, |_, _, c| {
            let l = luma3(c);
            let hard = c.map(|v| if l < 0.5 { 2.0 * v * l } else { 1.0 - 2.0 * (1.0 - v) * (1.0 - l) });
            mix3(c, mix3([luma3(hard); 3], hard, 0.6), p(0))
        }),
        "Cross Process" => recolor(src, |_, _, c| {
            let s = |v: f32| smoothstep(0.0, 1.0, v);
            mix3(c, [s(c[0]), s(c[1]) * 0.95 + 0.03, c[2] * 0.7 + 0.15], p(0))
        }),
        "Teal & Orange" => recolor(src, |_, _, c| {
            let l = luma3(c).clamp(0.0, 1.0);
            let k = (l - 0.5) * 0.35;
            mix3(c, [c[0] + k, c[1] + k * 0.15 + 0.01, c[2] - k], p(0))
        }),
        "Faded Film" => recolor(src, |_, _, c| {
            let l = luma3(c);
            let f = mix3([l; 3], c, 0.75).map(|v| v * 0.82 + 0.09);
            mix3(c, [f[0] + 0.02, f[1], f[2] + 0.015 * (1.0 - l)], p(0))
        }),
        "Night Vision" => recolor(src, |x, y, c| {
            let [u, v] = uv(src, x, y);
            let l = (luma3(c).max(0.0).sqrt() + 0.12 * noise(x as u32, y as u32, tick(24.0))) * (1.0 - smoothstep(0.35, 1.0, u.hypot(v)));
            mix3(c, [l * 0.15, l, l * 0.25], p(0))
        }),
        "Day for Night" => recolor(src, |_, _, c| {
            let l = luma3(c);
            let d = mix3([l; 3], c, 0.45).map(|v| v.max(0.0).powf(1.4) * 0.5);
            mix3(c, [d[0] * 0.55, d[1] * 0.8, d[2] * 1.35], p(0))
        }),
        "Light Rays" => {
            // Soft light: half the size is plenty.
            let (b, o) = (bright(src, p(1)).fit(w.div_ceil(2), h.div_ceil(2)), center(3));
            let rays = smear(&b, 48, |u, v, k| [o[0] + (u - o[0]) * (1.0 - p(0) * k), o[1] + (v - o[1]) * (1.0 - p(0) * k)]);
            add(src, &rays.fit(w, h), p(2))
        }
        "Lens Flare" => {
            let (o, k, s, c) = (center(0), p(2), p(3), fx.c(0));
            recolor(src, |x, y, px| {
                let [u, v] = uv(src, x, y);
                let (dx, dy) = ((u - o[0]) / s, (v - o[1]) / s);
                let d = dx.hypot(dy);
                let mut l = [(0.012 / (d * d + 0.004)).min(3.0) + 0.5 * (-(dy * 90.0).powi(2)).exp() * (-(dx * 2.2).powi(2)).exp(); 3];
                l[0] += 0.25 * (-((d - 0.28) * 45.0).powi(2)).exp();
                l[2] += 0.25 * (-((d - 0.3) * 45.0).powi(2)).exp();
                // Ghosts on the line through the centre.
                for (i, (at, size)) in [(-0.4f32, 0.06f32), (-0.8, 0.1), (-1.2, 0.05), (0.5, 0.04), (-1.6, 0.16)].into_iter().enumerate() {
                    let g = 0.12 * (1.0 - smoothstep(size * s * 0.85, size * s, (u - o[0] * at).hypot(v - o[1] * at)));
                    l[i % 3] += g;
                    l[1] += g * 0.5;
                }
                std::array::from_fn(|i| px[i] + l[i] * c[i] * k)
            })
        }
        "Glint" => {
            let b = bright(src, p(1)).fit(w.div_ceil(2), h.div_ceil(2));
            let n = p(3).round() as usize;
            let rays: Vec<[f32; 2]> = (0..n).map(|r| (deg(4) + r as f32 * std::f32::consts::TAU / n as f32).sin_cos()).map(|(s, c)| [c * p(0), s * p(0)]).collect();
            let light = paint(b.w, b.h, |x, y| {
                let ([u, v], mut out) = (uv(&b, x, y), [0.0; 4]);
                for r in &rays {
                    for i in 1..=14 {
                        let k = i as f32 / 14.0;
                        let q = get(&b, u + r[0] * k, v + r[1] * k);
                        (0..3).for_each(|j| out[j] += q[j] * (1.0 - k).powi(2) * p(2) / 5.0);
                    }
                }
                out
            });
            add(src, &light.fit(w, h), 1.0)
        }
        "Light Leak" => {
            let c = fx.c(0);
            recolor(src, |x, y, px| {
                let [u, v] = uv(src, x, y);
                let s = secs * p(1);
                let l = (fbm(u * 0.8 + s, v * 0.6 - s * 0.3, 7) * 0.5 + 0.5).clamp(0.0, 1.0) * smoothstep(0.1, 1.0, (u / aspect).abs() + 0.35 * (s * 0.7).sin());
                std::array::from_fn(|i| {
                    let a = (c[i] * l * p(0)).min(1.0);
                    px[i] + a - (px[i] * a).min(a)
                })
            })
        }
        "Halation" => {
            let r = radius(src, p(1));
            let b = blur(&bright(src, 0.6), r, r);
            recolor(src, |x, y, c| {
                let l = luma(b.px[y * w + x]) * p(0);
                [c[0] + l, c[1] + l * 0.3, c[2] + l * 0.08]
            })
        }
        "Flicker" => {
            let k = 1.0 + p(0) * noise(tick(p(1)), 1, 3);
            recolor(src, |_, _, c| c.map(|v| v * k))
        }
        "Strobe" => {
            let (on, c) = ((secs * p(0)).fract() < 0.35, fx.c(0));
            recolor(src, |_, _, px| if on { mix3(px, [c[0], c[1], c[2]], p(1) * c[3]) } else { px })
        }
        "Edge Detect" => recolor(src, |x, y, _| {
            let g = gradient(src, x, y);
            [(g[0].hypot(g[1]) * p(0)).min(1.0); 3]
        }),
        "Pencil Sketch" => recolor(src, |x, y, c| {
            let g = gradient(src, x, y);
            let line = (1.0 - g[0].hypot(g[1]) * p(0)).clamp(0.0, 1.0) - 0.05 * (1.0 - luma3(c)) * (noise(x as u32, y as u32, 5) + 1.0);
            mix3([line; 3], c.map(|v| (v * 0.5 + 0.5) * line), p(1))
        }),
        "Emboss" => {
            let (s, k) = deg(1).sin_cos();
            recolor(src, |x, y, _| {
                let g = gradient(src, x, y);
                [(0.5 + (g[0] * k + g[1] * s) * p(0) * 0.5).clamp(0.0, 1.0); 3]
            })
        }
        "Cartoon" => {
            let r = (h / 400).max(1);
            let b = blur(src, r, r);
            let n = p(0).round();
            recolor(&b, |x, y, c| {
                let l = luma3(c).max(1e-3);
                let g = gradient(&b, x, y);
                let k = (((l * n).round() / n) / l).min(4.0) * (1.0 - smoothstep(0.15, 0.5, g[0].hypot(g[1]) * p(1)));
                mix3([l; 3], c, 1.25).map(|v| v * k)
            })
        }
        "Oil Paint" => {
            // Kuwahara: each pixel takes the average of the calmest square around it.
            let r = ((p(0) * h as f32 / 1080.0).round() as isize).max(1);
            let at = |x: isize, y: isize| src.px[y.clamp(0, h as isize - 1) as usize * w + x.clamp(0, w as isize - 1) as usize];
            paint(w, h, |x, y| {
                let mut best = (f32::MAX, [0.0; 4]);
                for (sx, sy) in [(-1, -1), (1, -1), (-1, 1), (1, 1)] {
                    let (mut sum, mut sq, n) = ([0.0; 4], 0.0, ((r + 1) * (r + 1)) as f32);
                    for j in 0..=r {
                        for i in 0..=r {
                            let c = at(x as isize + i * sx, y as isize + j * sy);
                            (0..4).for_each(|k| sum[k] += c[k]);
                            sq += luma(c).powi(2);
                        }
                    }
                    let avg = sum.map(|s| s / n);
                    let var = sq / n - luma(avg).powi(2);
                    if var < best.0 || best.0 == f32::MAX {
                        best = (var, avg);
                    }
                }
                best.1
            })
        }
        "Halftone" => recolor(src, |x, y, c| {
            let dot = |angle: f32, ink: f32| {
                let q = rot(uv(src, x, y), angle);
                let f = |v: f32| (v / p(0)).rem_euclid(1.0) - 0.5;
                let edge = 0.5 / (p(0) * h as f32).max(1.0);
                1.0 - smoothstep(-edge, edge, ink.clamp(0.0, 1.0).sqrt() * 0.72 - f(q[0]).hypot(f(q[1]))).min(1.0)
            };
            let print = [dot(deg(1), 1.0 - c[0]), dot(deg(1) + 0.52, 1.0 - c[1]), dot(deg(1) + 1.05, 1.0 - c[2])];
            mix3([dot(deg(1), 1.0 - luma3(c)); 3], print, p(2))
        }),
        "Crosshatch" => {
            let (ink, paper) = (fx.c(0), fx.c(1));
            recolor(src, |x, y, c| {
                let (q, l) = (uv(src, x, y), luma3(c));
                let line = |a: f32| ((rot(q, a)[0] / p(0)).rem_euclid(1.0) - 0.5).abs() < 0.13;
                let dark = (l < 0.75 && line(0.78)) || (l < 0.5 && line(-0.78)) || (l < 0.3 && line(0.0)) || (l < 0.15 && line(1.57));
                let o = if dark { ink } else { paper };
                [o[0], o[1], o[2]]
            })
        }
        "Stained Glass" => paint(w, h, |x, y| {
            let ([u, v], s) = (uv(src, x, y), p(0));
            let (cx, cy) = ((u / s).floor() as i32, (v / s).floor() as i32);
            let (mut near, mut next, mut site) = (f32::MAX, f32::MAX, [0.0; 2]);
            for j in -1..=1 {
                for i in -1..=1 {
                    let n = |seed| noise((cx + i) as u32, (cy + j) as u32, seed) * 0.4 + 0.5;
                    let q = [((cx + i) as f32 + n(1)) * s, ((cy + j) as f32 + n(2)) * s];
                    let d = (q[0] - u).hypot(q[1] - v) / s;
                    if d < near {
                        (next, near, site) = (near, d, q);
                    } else {
                        next = next.min(d);
                    }
                }
            }
            let c = get(src, site[0], site[1]);
            let k = smoothstep(p(1) * 0.7, p(1) + 0.02, next - near);
            [c[0] * k, c[1] * k, c[2] * k, src.px[y * w + x][3].max(c[3])]
        }),
        "Dither" => {
            const BAYER: [[f32; 4]; 4] = [[0.0, 8.0, 2.0, 10.0], [12.0, 4.0, 14.0, 6.0], [3.0, 11.0, 1.0, 9.0], [15.0, 7.0, 13.0, 5.0]];
            let (n, cell) = (p(0).round() - 1.0, (p(1) * h as f32).max(1.0));
            let m = mosaic(src, cell / h as f32);
            recolor(&m, |x, y, c| {
                let d = (BAYER[(y as f32 / cell) as usize % 4][(x as f32 / cell) as usize % 4] + 0.5) / 16.0;
                c.map(|v| (v.clamp(0.0, 1.0) * n + d).floor().min(n) / n)
            })
        }
        "RGB Split" => rgb_split(src, [deg(1).cos() * p(0), deg(1).sin() * p(0)]),
        "Digital Glitch" => glitch(src, p(0), tick(p(1))),
        "Drop Shadow" => {
            let (s, c) = deg(1).sin_cos();
            let r = radius(src, p(2));
            let (soft, color) = (blur(src, r, r), fx.c(0));
            paint(w, h, |x, y| {
                let [u, v] = uv(src, x, y);
                let a = get_clear(&soft, u - c * p(0), v - s * p(0))[3] * p(3);
                over(src.px[y * w + x], color.map(|v| v * a))
            })
        }
        "Border" => {
            let c = fx.c(0);
            paint(w, h, |x, y| {
                let [u, v] = uv(src, x, y);
                let inside = (aspect / 2.0 - u.abs()).min(0.5 - v.abs()) >= p(0);
                if inside { src.px[y * w + x] } else { over(c, src.px[y * w + x]) }
            })
        }
        "Letterbox" => {
            let c = fx.c(0);
            let (hw, hh) = if aspect < p(0) { (aspect, 0.5 * aspect / p(0)) } else { (0.5 * p(0), 1.0) };
            paint(w, h, |x, y| {
                let [u, v] = uv(src, x, y);
                if u.abs() <= hw && v.abs() <= hh { src.px[y * w + x] } else { over(c, src.px[y * w + x]) }
            })
        }
        "Analog Tape" => {
            let (k, s) = (p(0), tick(25.0));
            // Colour smears sideways; lines wobble; the odd line tears.
            let color = blur(src, radius(src, 0.012 * k), 0);
            paint(w, h, |x, y| {
                let [u, v] = uv(src, x, y);
                let line = (v * 240.0).floor() as i32 as u32;
                let tear = if noise(line / 6, s, 2) > 0.96 { 0.03 * noise(line, s, 9) } else { 0.0 };
                let du = k * (0.0015 * noise(line, s, 4) + tear + 0.002 * (v * 9.0 + secs * 2.0).sin());
                let (a, c) = (get(src, u + du, v), get(&color, u + du + 0.004 * k, v));
                let (la, lc) = (luma(a), luma(c));
                let n = 0.09 * k * noise(x as u32 / 2, line, s + 11) * a[3];
                let o: [f32; 3] = std::array::from_fn(|i| ((la + (c[i] - lc) * (1.0 - 0.25 * k)) * (1.0 - 0.06 * k) + 0.03 * k * a[3] + n).clamp(0.0, 16.0));
                [o[0], o[1], o[2], a[3]]
            })
        }
        "Scan Lines" => recolor(src, |_, y, c| {
            let k = 1.0 - p(1) * (0.5 + 0.5 * ((y as f32 + 0.5) / h as f32 * p(0) * std::f32::consts::TAU).cos());
            c.map(|v| v * k)
        }),
        "Tube Screen" => paint(w, h, |x, y| {
            let [u, v] = uv(src, x, y);
            let k = 1.0 + p(0) * 0.35 * ((u / aspect).powi(2) + v * v);
            let a = src.px[y * w + x][3];
            let q = [u * k, v * k];
            let c = get_clear(src, q[0], q[1]);
            let rows = 1.0 - p(1) * 0.35 * (0.5 + 0.5 * (q[1] * 300.0 * std::f32::consts::TAU).cos());
            let mask = |i: usize| if x % 3 == i { 1.0 + 0.25 * p(1) } else { 1.0 - 0.2 * p(1) };
            [c[0] * rows * mask(0), c[1] * rows * mask(1), c[2] * rows * mask(2), a.max(c[3])]
        }),
        "Film Damage" => {
            let s = tick(18.0);
            let shift = [0.004 * p(2) * noise(s, 1, 1), 0.006 * p(2) * noise(s, 2, 1)];
            let moved = warp(src, |u, v| [u + shift[0], v + shift[1]]);
            let lines: Vec<(u32, f32)> = (0..6u32)
                .filter(|&i| noise(i, s / 5, 21) * 0.5 + 0.5 < p(0) * 0.7)
                .map(|i| (i, noise(i, s / 5, 22) * aspect / 2.0 + 0.002 * noise(i, s, 23)))
                .collect();
            recolor(&moved, |x, y, c| {
                let [u, v] = uv(src, x, y);
                let mut d = 0.0;
                for &(i, at) in &lines {
                    if (u - at).abs() < 0.0012 {
                        d += 0.35 * (1.0 - smoothstep(0.0, 0.0012, (u - at).abs())) * (0.6 + 0.4 * vnoise(v * 20.0, i as f32, s));
                    }
                }
                for i in 0..6u32 {
                    if let Some((q, r)) = flakes(u + i as f32, v, s * 7 + i, [0.35, 0.35], 0.0, p(1) * 0.12) {
                        let size = 0.002 + 0.006 * r * (1.0 + 0.6 * vnoise(q[0] * 400.0, q[1] * 400.0, s));
                        d += if i % 2 == 0 { 0.8 } else { -0.8 } * (1.0 - smoothstep(size * 0.7, size, q[0].hypot(q[1])));
                    }
                }
                c.map(|v| v + d)
            })
        }
        "Paper" => recolor(src, |x, y, c| {
            let [u, v] = uv(src, x, y);
            let n = fbm(u * 180.0 / p(1), v * 180.0 / p(1), 31) * 0.6 + fbm(u * 25.0 / p(1), v * 60.0 / p(1), 32) * 0.4;
            c.map(|v| v * (1.0 + n * p(0) * 0.6))
        }),
        "Snowfall" => recolor(src, |x, y, c| {
            let [u, v] = uv(src, x, y);
            let cell = 0.16 * (p(1) / 2.6).max(1.0); // large flakes need more room, or their cell cuts them off
            let mut k: f32 = 0.0;
            for i in 0..5u32 {
                let depth = 1.0 + i as f32 * 0.7;
                let drift = 0.03 * (secs * 0.8 + i as f32).sin();
                if let Some((q, r)) = flakes(u + drift + i as f32 * 3.7, v, 40 + i, [cell / depth; 2], secs * p(2) * 0.35 / depth, p(0)) {
                    let size = 0.010 * p(1) * (0.5 + r) / depth;
                    k = k.max((1.0 - smoothstep(size * 0.2, size, q[0].hypot(q[1]))) * (1.0 - i as f32 * 0.13));
                }
            }
            mix3(c, [1.0; 3], k)
        }),
        "Rainfall" => recolor(src, |x, y, c| {
            let [u, v] = uv(src, x, y);
            let mut k: f32 = 0.0;
            for i in 0..4u32 {
                let depth = 1.0 + i as f32 * 0.6;
                if let Some((q, r)) = flakes(u - v * p(2) + i as f32 * 2.3, v, 60 + i, [0.035 / depth, 0.35 / depth], secs * p(1) * 2.6 / depth, p(0)) {
                    let long = 0.07 * (0.6 + r) / depth;
                    k = k.max((1.0 - smoothstep(0.0, 0.0016 / depth.sqrt(), q[0].abs())) * (1.0 - smoothstep(long * 0.5, long, q[1].abs())) * 0.55);
                }
            }
            mix3(c, [0.85, 0.9, 1.0], k)
        }),
        "Lens Distortion" => warp(src, |u, v| {
            let k = p(0) * 0.6;
            // Scaled so a stretched picture still fills the frame.
            let (r2, edge) = (u * u + v * v, (aspect * aspect + 1.0) / 4.0);
            let s = (1.0 + k * r2) / (1.0 + k.max(0.0) * edge);
            [u * s, v * s]
        }),
        "Bulge" => {
            let o = center(2);
            warp(src, |u, v| {
                let (dx, dy) = (u - o[0], v - o[1]);
                let r = (dx.hypot(dy) / p(1)).min(1.0);
                let s = 1.0 - p(0) * 0.75 * (1.0 - r * r).powi(2);
                [o[0] + dx * s, o[1] + dy * s]
            })
        }
        "Twirl" => {
            let o = center(2);
            warp(src, |u, v| {
                let d = [u - o[0], v - o[1]];
                let r = (d[0].hypot(d[1]) / p(1)).min(1.0);
                let q = rot(d, deg(0) * (1.0 - r).powi(2));
                [o[0] + q[0], o[1] + q[1]]
            })
        }
        "Ripple" => {
            let o = center(3);
            warp(src, |u, v| {
                let (dx, dy) = (u - o[0], v - o[1]);
                let r = dx.hypot(dy).max(1e-4);
                let k = p(0) * ((r / p(1) - secs * p(2)) * std::f32::consts::TAU).sin() / r;
                [u + dx * k, v + dy * k]
            })
        }
        "Wave" => {
            let (s, c) = deg(3).sin_cos();
            warp(src, |u, v| {
                let k = p(0) * (((u * c + v * s) / p(1) - secs * p(2)) * std::f32::consts::TAU).sin();
                [u - s * k, v + c * k]
            })
        }
        "Heat Haze" => warp(src, |u, v| {
            let (x, y) = (u * 14.0 / p(1), v * 8.0 / p(1) + secs * p(2) * 2.0);
            [u + p(0) * vnoise(x, y, 51), v + p(0) * 0.6 * vnoise(x, y, 52)]
        }),
        "Kaleidoscope" => {
            let (o, seg) = (center(2), std::f32::consts::TAU / p(0).round());
            warp(src, |u, v| {
                let d = [u - o[0], v - o[1]];
                let a = ((d[1].atan2(d[0]) - deg(1)).rem_euclid(seg) - seg / 2.0).abs();
                let r = d[0].hypot(d[1]) * 0.8;
                [o[0] + r * a.cos(), o[1] + r * a.sin()]
            })
        }
        "Mirror" => {
            let (o, (s, c)) = (center(1), deg(0).sin_cos());
            warp(src, |u, v| {
                let d = (u - o[0]) * c + (v - o[1]) * s;
                if d > 0.0 { [u - 2.0 * d * c, v - 2.0 * d * s] } else { [u, v] }
            })
        }
        "Polar" => warp(src, |u, v| {
            let (a, r) = (u.atan2(-v) / std::f32::consts::TAU, u.hypot(v));
            let q = [a * aspect, 0.5 - r];
            [u + (q[0] - u) * p(0), v + (q[1] - v) * p(0)]
        }),
        "Video Wall" => {
            let (nx, ny) = (p(0).round(), p(1).round());
            warp(src, |u, v| [(((u / aspect + 0.5) * nx).fract() - 0.5) * aspect, ((v + 0.5) * ny).fract() - 0.5])
        }
        "Noise Reduction" => {
            // Bilateral: average nearby pixels of similar colour, so edges stay.
            let (r, tol) = (p(1).round() as isize, 0.02 + p(0) * 0.2);
            paint(w, h, |x, y| {
                let c = src.px[y * w + x];
                let (mut sum, mut n) = ([0.0; 4], 0.0);
                for j in -r..=r {
                    for i in -r..=r {
                        let q = src.px[(y as isize + j).clamp(0, h as isize - 1) as usize * w + (x as isize + i).clamp(0, w as isize - 1) as usize];
                        let d = (0..3).map(|k| (q[k] - c[k]).powi(2)).sum::<f32>();
                        let k = (-d / (tol * tol)).exp() + 1e-6;
                        (0..4).for_each(|m| sum[m] += q[m] * k);
                        n += k;
                    }
                }
                mix(c, sum.map(|s| s / n), (p(0) * 4.0).min(1.0))
            })
        }
        "Deinterlace" => paint(w, h, |x, y| {
            if y % 2 == 0 { src.px[y * w + x] } else { mix(src.px[(y - 1) * w + x], src.px[(y + 1).min(h - 1) * w + x], 0.5) }
        }),
        "Deband" => {
            let r = radius(src, p(1)).max(1);
            let b = blur(src, r, r);
            let tol = 0.005 + 0.04 * p(0);
            paint(w, h, |x, y| {
                let (a, q) = (src.px[y * w + x], b.px[y * w + x]);
                let d = (0..3).map(|i| (a[i] - q[i]).abs()).fold(0.0, f32::max);
                let n = noise(x as u32, y as u32, 81) * 0.5 / 255.0 * a[3];
                let o = mix(a, q, p(0).min(1.0).sqrt() * (1.0 - smoothstep(tol * 0.5, tol, d)));
                [(o[0] + n).max(0.0), (o[1] + n).max(0.0), (o[2] + n).max(0.0), o[3]]
            })
        }

        // ---- generators
        "Solid Color" => paint(w, h, |_, _| fx.c(0)),
        "Four-Color Gradient" => {
            let c = [fx.c(0), fx.c(1), fx.c(2), fx.c(3)];
            paint(w, h, |x, y| {
                let (u, v) = ((x as f32 + 0.5) / w as f32, (y as f32 + 0.5) / h as f32);
                mix(mix(c[0], c[1], u), mix(c[2], c[3], u), v)
            })
        }
        "Color Bars" => paint(w, h, |x, _| {
            const BARS: [[f32; 3]; 8] = [[1., 1., 1.], [1., 1., 0.], [0., 1., 1.], [0., 1., 0.], [1., 0., 1.], [1., 0., 0.], [0., 0., 1.], [0., 0., 0.]];
            let c = BARS[x * 8 / w].map(|v| v * 0.75);
            [c[0], c[1], c[2], 1.0]
        }),
        "Test Bars" => paint(w, h, |x, y| {
            const TOP: [[f32; 3]; 7] = [[1., 1., 1.], [1., 1., 0.], [0., 1., 1.], [0., 1., 0.], [1., 0., 1.], [1., 0., 0.], [0., 0., 1.]];
            let (i, v) = (x * 7 / w, y as f32 / h as f32);
            let c = if v < 0.67 {
                TOP[i].map(|v| v * 0.75)
            } else if v < 0.75 {
                if i % 2 == 0 { TOP[6 - i].map(|v| v * 0.75) } else { [0.0; 3] }
            } else {
                // White next to steps just around black, for setting a screen's brightness.
                match x * 28 / w {
                    0..5 => [0.0, 0.13, 0.3],
                    5..10 => [1.0; 3],
                    10..15 => [0.2, 0.0, 0.42],
                    20..22 => [0.0; 3],
                    22..24 => [0.035; 3],
                    _ => [0.015; 3],
                }
            };
            [c[0], c[1], c[2], 1.0]
        }),
        "Gray Ramp" => paint(w, h, |x, _| {
            let v = x as f32 / (w - 1).max(1) as f32;
            [v, v, v, 1.0]
        }),
        "Gray Steps" => {
            let n = p(0).round() as usize;
            paint(w, h, |x, _| {
                let v = (x * n / w) as f32 / (n - 1).max(1) as f32;
                [v, v, v, 1.0]
            })
        }
        "Spectrum" => paint(w, h, |x, y| {
            let (c, v) = (hue_color(x as f32 / w as f32 * 360.0), y as f32 / h as f32 * 2.0);
            let c = if v < 1.0 { mix3([1.0; 3], c, v) } else { mix3(c, [0.0; 3], v - 1.0) };
            [c[0], c[1], c[2], 1.0]
        }),
        "Checkerboard" => paint(w, h, |x, y| {
            let q = uv(src, x, y).map(|v| (v / p(0)).floor() as i32);
            fx.c(((q[0] + q[1]) & 1) as usize)
        }),
        "Grid" => paint(w, h, |x, y| {
            let on = uv(src, x, y).iter().any(|v| (v / p(0) - (v / p(0)).round()).abs() * p(0) < p(1) / 2.0);
            if on { over(fx.c(0), fx.c(1)) } else { fx.c(1) }
        }),
        "Stripes" => paint(w, h, |x, y| fx.c((((rot(uv(src, x, y), -deg(1))[0] - secs * p(2) * 0.2) / p(0)).floor() as i32 & 1) as usize)),
        "Clouds" => paint(w, h, |x, y| {
            let [u, v] = uv(src, x, y).map(|v| v * p(0));
            let n = fbm(u + secs * p(1), v + 0.5 * fbm(u, v - secs * p(1) * 0.5, 92), 91);
            mix(fx.c(0), fx.c(1), (0.5 + n * p(2) * 0.6).clamp(0.0, 1.0))
        }),
        "Plasma" => paint(w, h, |x, y| {
            let ([u, v], s) = (uv(src, x, y).map(|v| v * p(0) * 3.0), secs * p(1) * 2.0);
            let k = (u + s).sin() + (v * 1.3 - s * 0.7).sin() + ((u + v) * 0.7 + s * 0.4).sin() + (u.hypot(v) - s).sin();
            let c = hue_color(k * 60.0 + secs * 10.0);
            [c[0], c[1], c[2], 1.0]
        }),
        "Static" => paint(w, h, |x, y| {
            let cell = (p(0) * h as f32).max(1.0);
            let v = noise((x as f32 / cell) as u32, (y as f32 / cell) as u32, tick(30.0)) * 0.5 + 0.5;
            [v, v, v, 1.0]
        }),
        "Starfield" => paint(w, h, |x, y| {
            let [u, v] = uv(src, x, y);
            let mut l = 0.0;
            for i in 0..6u32 {
                // Layers fly toward the viewer: each grows, brightens and starts again.
                let z = (secs * p(1) * 0.25 + i as f32 / 6.0).fract();
                let s = 1.0 / (0.12 + (1.0 - z) * 1.6);
                if let Some((q, r)) = flakes(u / s + i as f32 * 5.1, v / s, 100 + i, [0.09; 2], 0.0, p(0) * 0.6) {
                    let size = 0.0035 * (0.4 + r);
                    l += (1.0 - smoothstep(size * 0.3, size, q[0].hypot(q[1]))) * smoothstep(0.0, 0.3, z) * (1.0 - smoothstep(0.9, 1.0, z));
                }
            }
            let l = l.min(1.0);
            [l, l, l, 1.0]
        }),
        "Sunburst" => {
            let o = center(2);
            paint(w, h, |x, y| {
                let [u, v] = uv(src, x, y);
                let a = (v - o[1]).atan2(u - o[0]) / std::f32::consts::TAU + secs * p(1) * 0.2;
                fx.c(((a * p(0).round() * 2.0).floor() as i32 & 1) as usize)
            })
        }
        "Bokeh Lights" => paint(w, h, |x, y| {
            let ([u, v], c, mut o) = (uv(src, x, y), fx.c(0), fx.c(1));
            for i in 0..5u32 {
                let cell = p(0) * 2.4;
                if let Some((q, r)) = flakes(u + i as f32 * 1.7 + 0.05 * (secs * p(1) + i as f32).sin(), v, 120 + i, [cell; 2], -secs * p(1) * 0.05 * (1.0 + i as f32 * 0.4), 0.55) {
                    let (size, d) = (p(0) * (0.25 + 0.25 * r), q[0].hypot(q[1]));
                    let k = (1.0 - smoothstep(size * 0.94, size, d)) * (0.25 + 0.2 * smoothstep(size * 0.6, size, d)) * (0.6 + 0.4 * (secs * p(1) * 2.0 + r * 20.0).sin());
                    (0..3).for_each(|j| o[j] += c[j] * k);
                }
            }
            o
        }),
        "Countdown" => {
            let left = p(0).round() - secs;
            let n = left.ceil().max(0.0);
            let part = n - left.max(0.0); // of this second, gone by
            let text = crate::text::Text { text: format!("{n}"), size: 0.55, bold: true, color: fx.c(0), ..Default::default() };
            let digits = crate::text::render(&text, w, h);
            let (ink, paper) = (fx.c(0), fx.c(1));
            paint(w, h, |x, y| {
                let [u, v] = uv(src, x, y);
                let (r, a) = (u.hypot(v), u.atan2(-v).rem_euclid(std::f32::consts::TAU) / std::f32::consts::TAU);
                let mut o = paper;
                if a < part && left > 0.0 {
                    o = over(ink.map(|v| v * 0.18), o);
                }
                if u.abs().min(v.abs()) < 0.0015 || (r - 0.4).abs() < 0.004 || (r - 0.36).abs() < 0.004 {
                    o = over(ink, o);
                }
                over(digits.px[y * w + x], o)
            })
        }
        _ => src.clone(),
    }
}

fn mosaic(src: &Img, cell: f32) -> Img {
    let n = (cell * src.h as f32).max(1.0);
    // The middle of a blurred cell is close to the cell's average.
    let b = blur(src, (n / 4.0) as usize, (n / 4.0) as usize);
    let at = |v: usize, max: usize| ((((v as f32 / n).floor() + 0.5) * n) as usize).min(max - 1);
    paint(src.w, src.h, |x, y| b.px[at(y, src.h) * src.w + at(x, src.w)])
}

fn rgb_split(src: &Img, d: [f32; 2]) -> Img {
    paint(src.w, src.h, |x, y| {
        let [u, v] = uv(src, x, y);
        let (r, g, b) = (get(src, u + d[0], v + d[1]), src.px[y * src.w + x], get(src, u - d[0], v - d[1]));
        [r[0], g[1], b[2], r[3].max(g[3]).max(b[3])]
    })
}

fn glitch(src: &Img, amount: f32, seed: u32) -> Img {
    let moved = warp(src, |u, v| {
        let (a, b) = ((v * 11.0).floor() as i32 as u32, (v * 47.0).floor() as i32 as u32);
        let jump = |n: u32, s: u32, far: f32| if noise(n, seed, s) * 0.5 + 0.5 < amount * 0.4 { far * noise(n, seed, s + 1) } else { 0.0 };
        [u + amount * (jump(a, 1, 0.25) + jump(b, 3, 0.08)), v]
    });
    rgb_split(&moved, [amount * 0.02 * noise(seed, 5, 5), 0.0])
}

// ---- transitions ------------------------------------------------------------------------------

/// The size an iris shape must grow to before it covers a point (the shapes are around 0,0).
fn iris(name: &str, x: f32, y: f32) -> f32 {
    let r = x.hypot(y);
    // A regular polygon with a corner at the top.
    let ngon = |n: f32| {
        let seg = std::f32::consts::TAU / n;
        let a = (x.atan2(-y) + seg * 100.0).rem_euclid(seg) - seg / 2.0;
        r * a.cos()
    };
    match name {
        "Square Iris" => x.abs().max(y.abs()),
        "Diamond Iris" => x.abs() + y.abs(),
        "Triangle Iris" => ngon(3.0),
        "Pentagon Iris" => ngon(5.0),
        "Hexagon Iris" => ngon(6.0),
        "Cross Iris" => (x.abs().max(y.abs() * 3.0)).min(y.abs().max(x.abs() * 3.0)),
        "Star Iris" => {
            let seg = std::f32::consts::TAU / 5.0;
            let a = ((x.atan2(-y) + seg * 100.0 + seg / 2.0).rem_euclid(seg) - seg / 2.0).abs();
            r * (a.cos() + a.sin() * 2.2)
        }
        "Heart Iris" => {
            // The upper outline is two bumps, the lower one a point.
            let y = -y;
            r * (1.0 - 0.45 * y / r.max(1e-5) + 0.75 * (y / r.max(1e-5)).max(0.0) * (1.0 - (x.abs() / r.max(1e-5))).powi(2))
        }
        "Eye Iris" => x.abs() * 0.6 + y.abs() * (1.0 + 0.4 * (y.abs() / r.max(1e-5))),
        _ => r,
    }
}

/// When a wipe reaches each point: 0 first, 1 last. None if `fx` isn't a wipe.
fn wipe(fx: &Fx, aspect: f32) -> Option<Box<dyn Fn(f32, f32) -> f32 + Sync + '_>> {
    let p = |i: usize| fx.p(i);
    let half = aspect / 2.0;
    // Position across the frame along an angle, 0..1.
    let along = move |a: f32| {
        let (s, c) = a.to_radians().sin_cos();
        let reach = half * c.abs() + 0.5 * s.abs();
        move |u: f32, v: f32| ((u * c + v * s) / reach * 0.5 + 0.5).clamp(0.0, 1.0)
    };
    let name = fx.name.as_str();
    Some(match name {
        n if n.ends_with(" Iris") => {
            let o = [(p(1) - 0.5) * aspect, p(2) - 0.5];
            // The last point covered is somewhere on the frame's edge.
            let edge = (0..=64).flat_map(|i| {
                let k = i as f32 / 64.0 - 0.5;
                [(k * aspect, -0.5), (k * aspect, 0.5), (-half, k), (half, k)]
            });
            let far = edge.map(|(x, y)| iris(name, x - o[0], y - o[1])).fold(1e-3, f32::max);
            Box::new(move |u, v| (iris(name, u - o[0], v - o[1]) / far).clamp(0.0, 1.0))
        }
        "Edge Wipe" => Box::new(along(p(1))),
        "Center Wipe" => {
            let f = along(p(1));
            Box::new(move |u, v| (f(u, v) * 2.0 - 1.0).abs())
        }
        "Clock Wipe" => {
            let o = [(p(1) - 0.5) * aspect, p(2) - 0.5];
            Box::new(move |u, v| (u - o[0]).atan2(o[1] - v).rem_euclid(std::f32::consts::TAU) / std::f32::consts::TAU)
        }
        "Fan Wipe" => {
            let o = [(p(1) - 0.5) * aspect, p(2) - 0.5];
            Box::new(move |u, v| (u - o[0]).atan2(o[1] - v).abs() / std::f32::consts::PI)
        }
        "Spiral Wipe" => Box::new(move |u, v| {
            let (n, r) = (p(1).round(), u.hypot(v) / half.hypot(0.5));
            let a = u.atan2(-v).rem_euclid(std::f32::consts::TAU) / std::f32::consts::TAU;
            (((r * n - a).ceil().max(0.0) + a) / (n + 1.0)).clamp(0.0, 1.0)
        }),
        "Venetian Blinds" => {
            let f = along(p(1));
            Box::new(move |u, v| (f(u, v) * p(2).round()).fract())
        }
        "Band Wipe" => Box::new(move |u, v| {
            let x = u / aspect + 0.5;
            if ((v + 0.5) * p(1).round()) as i32 % 2 == 0 { x } else { 1.0 - x }
        }),
        "Checker Wipe" => Box::new(move |u, v| {
            let q = [(u + half) * p(1).round(), (v + 0.5) * p(1).round()];
            let odd = (q[0].floor() + q[1].floor()) as i32 & 1;
            (q[0].fract() + odd as f32) / 2.0
        }),
        "X Wipe" => Box::new(move |u, v| ((u / half).abs() - (v * 2.0).abs()).abs()),
        "Random Blocks" => Box::new(move |u, v| noise(((u + half) * p(0).round()) as u32, ((v + 0.5) * p(0).round()) as u32, 5) * 0.49 + 0.5),
        "Noise Dissolve" => Box::new(move |u, v| (fbm(u * p(0), v * p(0), 17) * 0.6 + 0.5).clamp(0.0, 1.0)),
        _ => return None,
    })
}

/// A transition in which something travels, so it can have motion blur (`Fx::shutter`).
pub fn travels(s: &Spec) -> bool {
    // Cross Zoom is a blur already; random blocks come and go where they are.
    s.group == Group::Transition && matches!(s.cat, "Motion" | "Wipe" | "Iris") && !matches!(s.name, "Cross Zoom" | "Random Blocks")
}

/// Both pictures, where they never cover each other.
fn plus(a: Img, b: Img) -> Img {
    paint(a.w, a.h, |x, y| std::array::from_fn(|i| a.px[y * a.w + x][i] + b.px[y * a.w + x][i]))
}

/// `top` over `under`.
fn on(top: Img, under: Img) -> Img {
    crate::comp::merge(under, &top, crate::comp::Blend::Normal, 1.0, None)
}

/// From picture `a` to `b` (same size) at `k`, 0..1. `open` is the part of the transition the shutter is open for.
pub fn transition(fx: &Fx, a: &Img, b: &Img, k: f32, open: f32, t: i64) -> Img {
    let (w, h) = (a.w, a.h);
    // Motion blur goes by how fast things move there.
    let (k, speed) = fx.ease.at(k.clamp(0.0, 1.0));
    let open = open * speed;
    if k <= 0.0 || w == 0 || h == 0 {
        return a.clone();
    }
    if k >= 1.0 {
        return b.clone();
    }
    let aspect = w as f32 / h as f32;
    let p = |i: usize| fx.p(i);
    let each = |f: &(dyn Fn(f32, f32, [f32; 4], [f32; 4]) -> [f32; 4] + Sync)| {
        paint(w, h, |x, y| {
            let ([u, v], i) = (uv(a, x, y), y * w + x);
            f(u, v, a.px[i], b.px[i])
        })
    };
    // How strong the middle of the transition is, and which way it moves.
    let peak = (k * std::f32::consts::PI).sin();
    let dir = [[-1.0, 0.0], [1.0, 0.0], [0.0, -1.0], [0.0, 1.0]][p(0).round().clamp(0.0, 3.0) as usize];
    let step = [dir[0] * aspect, dir[1]];
    // How far along it is at each moment of the exposure (just one without motion blur).
    let when = |m: f64| (k + (m as f32 - 0.5) * open).clamp(0.0, 1.0);
    let n = if open > 0.0 && fx.spec().is_some_and(travels) { motion::steps((open * w.max(h) as f32 * 1.5) as f64) } else { 1 };
    let moments: Vec<f32> = (0..n).map(|i| when((i as f64 + 0.5) / n as f64)).collect();
    // A picture where a matrix says its spots come from, in heights from the middle, blurred by the movement.
    let place = |pic: &Img, from: &dyn Fn(f32) -> Mat3, edge: Edge| {
        let at = |m: f64| normal(&from(when(m)), aspect);
        if n > 1 { motion::expose(pic.clone(), at, edge) } else { motion::warp(pic, &at(0.5), edge) }
    };
    let moved = |pic: &Img, from: &dyn Fn(f32) -> Mat3| place(pic, from, Edge::Clear);
    let slide = |x: f32, y: f32| [1., 0., x as f64, 0., 1., y as f64, 0., 0., 1.];
    let shift = |by: f32| slide(step[0] * by, step[1] * by);
    let scale = |size: f32, angle: f32| turn(angle as f64, 1.0 / size.max(1e-3) as f64);
    if let Some(m) = wipe(fx, aspect) {
        let soft = match fx.name.as_str() {
            "Random Blocks" => 0.0,
            "Noise Dissolve" => p(1),
            _ => p(0),
        }
        .max(1.5 / h as f32);
        return each(&|u, v, a, b| {
            let m = m(u, v);
            mix(a, b, moments.iter().map(|k| smoothstep(0.0, 1.0, (k * (1.0 + soft) - m) / soft)).sum::<f32>() / n as f32)
        });
    }
    match fx.name.as_str() {
        "Additive Dissolve" => each(&|_, _, a, b| {
            let (ka, kb) = ((2.0 - 2.0 * k).min(1.0), (2.0 * k).min(1.0));
            std::array::from_fn(|i| (a[i] * ka + b[i] * kb).min(1.0))
        }),
        "Lighten Dissolve" => each(&|_, _, a, b| {
            let (ka, kb) = ((2.0 - 2.0 * k).min(1.0), (2.0 * k).min(1.0));
            std::array::from_fn(|i| (a[i] * ka).max(b[i] * kb))
        }),
        "Blur Dissolve" => {
            let r = radius(a, p(0) * peak);
            let (a, b) = (blur(a, r, r), blur(b, r, r));
            paint(w, h, |x, y| mix(a.px[y * w + x], b.px[y * w + x], smoothstep(0.25, 0.75, k)))
        }
        "Smooth Cut" => crate::flow::morph(a, b, k, p(0) < 0.5),
        "Dip to Color" => {
            let c = fx.c(0);
            each(&|_, _, a, b| if k < 0.5 { mix(a, c, k * 2.0) } else { mix(c, b, k * 2.0 - 1.0) })
        }
        "Flash" => {
            let c = fx.c(0);
            each(&|_, _, a, b| {
                let m = mix(a, b, smoothstep(0.35, 0.65, k));
                [m[0] + c[0] * peak * p(0), m[1] + c[1] * peak * p(0), m[2] + c[2] * peak * p(0), m[3].max(peak.min(1.0) * c[3])]
            })
        }
        // The old and the new picture side by side: never both in one spot, so they add up to one picture.
        "Push" => plus(moved(a, &|k| shift(-k)), moved(b, &|k| shift(1.0 - k))),
        "Whip Pan" => {
            let e = |k: f32| smoothstep(0.0, 1.0, k);
            let len = p(1) * peak * 0.6;
            let both = plus(moved(a, &|k| shift(-e(k))), moved(b, &|k| shift(1.0 - e(k))));
            smear(&both, 32, |u, v, s| [u + dir[0] * len * (s - 0.5), v + dir[1] * len * (s - 0.5)])
        }
        "Slide" => on(moved(b, &|k| shift(1.0 - k)), a.clone()),
        "Slide Away" => on(moved(a, &|k| shift(-k)), b.clone()),
        "Split" | "Barn Door" => {
            let doors = fx.name == "Barn Door";
            // Two halves moving apart (the old picture) or closing in (the new one).
            let (pic, under) = if doors { (b, a) } else { (a, b) };
            let across = dir[1] == 0.0;
            [-1.0, 1.0].into_iter().fold(under.clone(), |under, side: f32| {
                let half = paint(w, h, |x, y| {
                    let q = uv(pic, x, y);
                    if q[!across as usize] * side >= 0.0 { pic.px[y * w + x] } else { [0.0; 4] }
                });
                let far = |k: f32| -side * 0.5 * if doors { 1.0 - k } else { k };
                on(moved(&half, &|k| if across { slide(far(k) * aspect, 0.0) } else { slide(0.0, far(k)) }), under)
            })
        }
        "Zoom Through" => {
            let near = place(a, &|k| scale(1.0 + (p(0) - 1.0) * k * k, 0.0), Edge::Repeat);
            paint(w, h, |x, y| mix(near.px[y * w + x], b.px[y * w + x], smoothstep(0.3, 1.0, k)))
        }
        "Shrink" => on(moved(a, &|k| scale(1.0 - k, 0.0)), b.clone()),
        "Grow" => on(moved(b, &|k| scale(k, 0.0)), a.clone()),
        "Spin Away" => on(moved(a, &|k| scale(1.0 - k, -k * p(0) * std::f32::consts::TAU)), b.clone()),
        "Flip Over" => {
            let thin = |k: f32| (k * std::f32::consts::PI).cos().abs().max(1e-3);
            let mut out = moved(if k < 0.5 { a } else { b }, &|k| {
                let c = 1.0 / thin(k) as f64;
                if dir[1] == 0.0 { [c, 0., 0., 0., 1., 0., 0., 0., 1.] } else { [1., 0., 0., 0., c, 0., 0., 0., 1.] }
            });
            let dark = 0.4 + 0.6 * thin(k);
            par_rows(&mut out.px, w, |_, row| row.iter_mut().for_each(|o| *o = [o[0] * dark, o[1] * dark, o[2] * dark, o[3]]));
            out
        }
        "Cube Turn" => {
            // Two faces side by side, each squeezed as it turns away and shorter at its far edge. Where a column looks
            // is the same all the way down, so it's worked out once: which face, its u, its height and its light.
            let faces: Vec<(bool, f32, f32, f32)> = (0..w)
                .flat_map(|x| moments.iter().map(move |&k| {
                    let (x, edge) = (uv(a, x, 0)[0] / aspect + 0.5, 1.0 - smoothstep(0.0, 1.0, k));
                    let old = x < edge;
                    let (s, away) = if old { (x / edge.max(1e-4), 1.0 - edge) } else { ((x - edge) / (1.0 - edge).max(1e-4), edge) };
                    let near = if old { s } else { 1.0 - s };
                    (old, (s - 0.5) * aspect, 1.0 - 0.35 * away * (1.0 - near), 1.0 - 0.6 * away)
                }))
                .collect();
            let lit = |pic: &Img| paint(w, h, |x, y| motion::light(pic.px[y * w + x]));
            let (a, b) = if n > 1 { (lit(a), lit(b)) } else { (a.clone(), b.clone()) };
            // shortcut: its bent faces need every position of the exposure one by one; slower than the others when quick.
            paint(w, h, |x, y| {
                let v = uv(&a, x, y)[1];
                let mut sum = [0.0; 4];
                for &(old, u, tall, shade) in &faces[x * n..][..n] {
                    let (o, shade) = (get_clear(if old { &a } else { &b }, u, v / tall), if n > 1 { shade * shade } else { shade });
                    (0..4).for_each(|i| sum[i] += o[i] * if i < 3 { shade } else { 1.0 });
                }
                let mean = sum.map(|s| s / n as f32);
                if n > 1 { motion::pixel(mean) } else { mean }
            })
        }
        "Cross Zoom" => {
            let (z, e) = (p(0) * peak * 0.6, smoothstep(0.35, 0.65, k));
            smear(&each(&|_, _, a, b| mix(a, b, e)), 32, |u, v, s| [u * (1.0 - z * s), v * (1.0 - z * s)])
        }
        "Glitch Cut" => glitch(if k + 0.35 * noise((k * 24.0) as u32, 3, 3) * peak < 0.5 { a } else { b }, p(0) * peak, (t / (SEC / 20)) as u32),
        "Pixelate" => mosaic(&each(&|_, _, a, b| mix(a, b, smoothstep(0.4, 0.6, k))), p(0) * peak),
        "Ripple Dissolve" => {
            let bend = |s: &Img, u: f32, v: f32| {
                let r = u.hypot(v).max(1e-4);
                let d = p(0) * peak * ((r * 8.0 - k * 3.0) * std::f32::consts::TAU / 2.0).sin() / r;
                get(s, u + u * d, v + v * d)
            };
            each(&|u, v, _, _| mix(bend(a, u, v), bend(b, u, v), k))
        }
        "Light Burn" => {
            let c = fx.c(0);
            each(&|u, v, a, b| {
                let n = fbm(u * 1.5 + k * 2.0, v * 1.5, 23) * 0.5;
                let l = (peak * 1.1 * (0.6 + n)).max(0.0);
                let m = mix(a, b, smoothstep(0.3, 0.7, k + n * 0.3));
                [m[0] + (c[0] + 0.3 * l) * l, m[1] + (c[1] + 0.3 * l) * l, m[2] + (c[2] + 0.2 * l) * l, m[3].max(l.min(1.0))]
            })
        }
        _ => each(&|_, _, a, b| mix(a, b, k)), // Cross Dissolve, and anything unknown
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whole_picture_moves_match_their_geometry() {
        let aspect = 16.0 / 9.0;
        let set = |name: &str, v: &[f32]| Fx { v: v.to_vec(), ..Fx::named(name) };
        // The turned and tilted plane, ray by ray (what the matrix must sum up).
        let f = set("Perspective", &[35.0, -20.0, 1.3]);
        let ((sy, cy), (sx, cx)) = (35f64.to_radians().sin_cos(), (-20f64).to_radians().sin_cos());
        let inv = invert(&placement(&f, 0, aspect).unwrap().0).unwrap();
        for (x, y) in [(0.5, 0.5), (0.3, 0.6), (0.7, 0.35)] {
            let [u, v] = [(x - 0.5) * aspect as f64 / 1.3, (y - 0.5) / 1.3];
            let (eye, n) = (1.5, [sy * cx, -sx, cy * cx]);
            let z = eye * n[2] / (u * n[0] + v * n[1] + eye * n[2]);
            let q = [u * z, v * z, eye * z - eye];
            let want = [(q[0] * cy - q[2] * sy) / aspect as f64 + 0.5, q[0] * sy * sx + q[1] * cx + q[2] * cy * sx + 0.5];
            let got = crate::track::apply(&inv, [x, y]);
            assert!((got[0] - want[0]).hypot(got[1] - want[1]) < 1e-5, "{got:?} {want:?}");
        }
        // However it shakes, the picture's own edges stay out of sight; far into a clip it still moves smoothly.
        let f = set("Camera Shake", &[0.05, 8.0, 4.0, 0.1, 1.0, 3.0]);
        for i in 0..2000 {
            let t = 30000 * SEC + i * SEC / 60;
            let from = |t| invert(&placement(&f, t, aspect).unwrap().0).unwrap();
            for p in [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]] {
                let q = crate::track::apply(&from(t), p);
                assert!(q.iter().all(|v| (-1e-6..=1.0 + 1e-6).contains(v)), "{i}: {q:?}");
                let next = crate::track::apply(&from(t + SEC / 1000), p);
                assert!((q[0] - next[0]).hypot(q[1] - next[1]) < 0.01, "{i}: a jump");
            }
        }
    }

    fn flat(c: [f32; 4]) -> Img {
        Img { w: 64, h: 36, px: vec![c; 64 * 36] }
    }

    /// Every transition starts at the old picture, ends at the new one, really mixes on the way, and never
    /// makes broken pixels, whatever its settings.
    #[test]
    fn transitions_go_from_one_picture_to_the_other() {
        let (a, b) = (flat([1.0, 0.0, 0.0, 1.0]), flat([0.0, 0.0, 1.0, 1.0]));
        for s in SPECS.iter().filter(|s| s.group == Group::Transition) {
            let base = Fx::new(s);
            assert_eq!(transition(&base, &a, &b, 0.0, 0.02, 0), a, "{}", s.name);
            assert_eq!(transition(&base, &a, &b, 1.0, 0.02, 0), b, "{}", s.name);
            let near = |img: &Img, c: [f32; 4]| img.px.iter().filter(|p| (0..3).all(|i| (p[i] - c[i]).abs() < 0.35)).count() as f32 / img.px.len() as f32;
            // Easing only changes when it gets where.
            let eased = |ease, k| transition(&Fx { ease, ..base.clone() }, &a, &b, k, 0.0, 0);
            assert!(eased(Ease::In, 0.5) == eased(Ease::None, 0.25) && eased(Ease::Out, 0.5) == eased(Ease::None, 0.75) && eased(Ease::InOut, 0.5) == eased(Ease::None, 0.5), "{}", s.name);
            assert_eq!(eased(Ease::InOut, 1.0), b, "{}", s.name);
            assert!(near(&transition(&base, &a, &b, 0.02, 0.02, 0), a.px[0]) > 0.7, "{} jumps at its start", s.name);
            assert!(near(&transition(&base, &a, &b, 0.98, 0.02, 0), b.px[0]) > 0.7, "{} jumps at its end", s.name);
            for pick in 0..2 {
                let fx = Fx { v: s.params.iter().map(|p| if pick == 0 { p.1 } else { p.2 }).collect(), ..base.clone() };
                for k in [0.1, 0.5, 0.9] {
                    let o = transition(&fx, &a, &b, k, [0.0, 0.03][pick], SEC);
                    assert!(o.px.iter().flatten().all(|c| c.is_finite() && *c >= 0.0), "{} at {k}", s.name);
                }
            }
        }
    }

    /// Motion blur in a transition is the light of every moment of the exposure, added up.
    #[test]
    fn blurred_transitions_match_the_slow_way() {
        let (w, h) = (192, 108);
        let img = |c: [f32; 4], d: [f32; 4]| Img { w, h, px: (0..w * h).map(|i| if (i % w / 24 + i / w / 24) % 2 == 0 { c } else { d }).collect() };
        let (a, b) = (img([0.9, 0.5, 0.2, 1.0], [0.4, 0.4, 0.6, 1.0]), img([0.3, 0.7, 0.4, 1.0], [0.7, 0.6, 0.9, 1.0]));
        for s in SPECS.iter().filter(|s| travels(s)) {
            let fx = Fx::new(s);
            for k in [0.3, 0.6] {
                let (open, n) = (0.06, 100);
                let fast = transition(&fx, &a, &b, k, open, 0);
                let sharp = transition(&fx, &a, &b, k, 0.0, 0);
                let mut slow = vec![[0.0f32; 4]; w * h];
                for i in 0..n {
                    let one = transition(&fx, &a, &b, k + ((i as f32 + 0.5) / n as f32 - 0.5) * open, 0.0, 0);
                    slow.iter_mut().zip(&one.px).for_each(|(s, p)| (0..4).for_each(|c| s[c] += motion::light(*p)[c] / n as f32));
                }
                let off = |x: &Img| x.px.iter().zip(&slow).flat_map(|(p, s)| { let s = motion::pixel(*s); (0..4).map(move |c| (p[c] - s[c]).abs()) }).sum::<f32>() / (w * h * 4) as f32;
                let (blurred, sharp) = (off(&fast), off(&sharp));
                println!("{:16} {k}: off by {blurred:.4}, without blur {sharp:.4}", s.name);
                // Whip Pan also has a smear of its own, which isn't made of light.
                let (most, share) = if s.name == "Whip Pan" { (0.008, 0.8) } else { (0.005, 0.6) };
                assert!(blurred < most && blurred < sharp * share, "{} at {k}: {blurred}, without blur {sharp}", s.name);
            }
        }
    }

    /// cargo test --release transition_speed -- --ignored --nocapture
    #[test]
    #[ignore]
    fn transition_speed() {
        let img = Img { w: 1920, h: 1080, px: vec![[0.5, 0.4, 0.3, 1.0]; 1920 * 1080] };
        for s in SPECS.iter().filter(|s| travels(s)) {
            let time = |open: f32| {
                let t = std::time::Instant::now();
                (0..5).for_each(|_| drop(std::hint::black_box(transition(&Fx::new(s), &img, &img, 0.45, open, 0))));
                t.elapsed().as_secs_f64() * 200.0
            };
            println!("{:16} {:6.1} ms, with motion blur {:6.1} ms at 1080p", s.name, time(0.0), time(1.0 / 48.0));
        }
    }

    #[test]
    fn effect_names_are_unique_and_every_picture_effect_does_something() {
        let mut names: Vec<&str> = SPECS.iter().map(|s| s.name).collect();
        names.sort();
        let n = names.len();
        names.dedup();
        assert_eq!(names.len(), n);
        // A busy picture: colour ramps, a bright spot and an edge.
        let mut img = Img::new(64, 36);
        for y in 0..36 {
            for x in 0..64 {
                let hot = if (x as i32 - 20).pow(2) + (y as i32 - 12).pow(2) < 25 { 1.0 } else { 0.0f32 };
                img.px[y * 64 + x] = [(x as f32 / 64.0).max(hot), (y as f32 / 36.0).max(hot), if (x / 8 + y / 8) % 2 == 0 { 0.8f32 } else { 0.1 }.max(hot), 1.0];
            }
        }
        for s in SPECS.iter().filter(|s| matches!(s.group, Group::Filter | Group::Generator)) {
            let mut fx = Fx::new(s);
            // Neutral by default, or needs see-through parts to show.
            for (name, v) in [("Exposure", 1.0), ("White Balance", 0.5)] {
                if s.name == name {
                    fx.v[0] = v;
                }
            }
            let o = render(&fx, &img, SEC * 13 / 10);
            assert!(o.px.iter().flatten().all(|v| v.is_finite()), "{}", s.name);
            assert!(!s.opaque || o.px.iter().all(|p| p[3] > 0.999), "{} should stay opaque", s.name);
            if s.name != "Drop Shadow" {
                let d: f32 = o.px.iter().flatten().zip(img.px.iter().flatten()).map(|(a, b)| (a - b).abs()).sum::<f32>() / o.px.len() as f32;
                assert!(d > 0.002, "{} did nothing ({d})", s.name);
            }
        }
    }
}
