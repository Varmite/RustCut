//! Icons for the Effects panel, our own line drawings. Each is a few strokes on a field 32 wide and 17 high around 0,0:
//! `l` a line through points, `p` a filled shape, `c`/`d` a circle/disc (x y radius), `b`/`f` a box/filled box (two
//! corners), `a` an arc (x y radius from to, in degrees), `w` a wave (x y length height waves), `o` how bright what
//! follows is (percent).

use eframe::egui::{Color32, Painter, Pos2, Rect, Shape, Stroke, StrokeKind, pos2};

const ICONS: &[(&str, &str)] = &[
    ("Adjustment Clip", "b -11 -7 7 3 o 45 f -6 -3 12 7 o 100 b -6 -3 12 7"),
    ("Mini Composition", "b -13 -6 -5 -1 b -13 1 -5 6 b 4 -3 13 3 o 55 l -5 -3.5 0 -3.5 0 0 4 0 l -5 3.5 0 3.5 0 0"),
    // Blur
    ("Blur", "d 0 0 2 o 60 c 0 0 4.5 o 35 c 0 0 7.5"),
    ("Sharpen", "p 0 -7 7 6 -7 6 o 40 l 0 -7 0 6"),
    ("Directional Blur", "d 6 0 3 o 60 l 1 -3 -8 -3 l 1 0 -13 0 l 1 3 -8 3"),
    ("Radial Blur", "d 0 0 1.5 a 0 0 4 -60 60 a 0 0 4 120 240 o 60 a 0 0 7.5 -40 40 a 0 0 7.5 140 220"),
    ("Zoom Blur", "d 0 0 1.5 l 4 0 13 0 l -4 0 -13 0 o 60 l 3 -2 11 -7 l 3 2 11 7 l -3 -2 -11 -7 l -3 2 -11 7"),
    ("Lens Blur", "l 7 0 3.5 6 -3.5 6 -7 0 -3.5 -6 3.5 -6 7 0 o 55 l 3.5 -6 0 0 l -7 0 0 0 l 3.5 6 0 0"),
    ("Tilt Shift", "l -13 -2.5 13 -2.5 l -13 2.5 13 2.5 d 0 0 1.5 o 40 l -13 -6 13 -6 l -13 6 13 6"),
    ("Mosaic", "f -9 -6 -3 -2 f 3 -6 9 -2 f -3 2 3 6 o 50 f -3 -6 3 -2 f -9 -2 -3 2 f 3 2 9 6 o 25 f -3 -2 3 2 f 3 -2 9 2 f -9 2 -3 6"),
    ("Soft Focus", "c 0 0 4 o 45 l -13 -7 -13 7 l 13 -7 13 7 c 0 0 7"),
    // Colour
    ("Color Correct", "l -9 -7 -9 7 l 0 -7 0 7 l 9 -7 9 7 d -9 3 2.5 d 0 -3 2.5 d 9 1 2.5"),
    ("Invert", "b -7 -7 7 7 p -7 -7 7 -7 -7 7"),
    ("Color Space Transform", "l -9 7 9 3 0 -7 -9 7 o 50 l -4 4.5 4 2.5 0 -2.5 -4 4.5"),
    ("Black & White", "c 0 0 7 p 0 -7 3.5 -6 6 -3.5 7 0 6 3.5 3.5 6 0 7"),
    ("Sepia", "b -11 -7 11 7 o 50 l -11 5 -4 -1 1 4 5 0 11 5 d 5 -4 1.5"),
    ("Tint", "l 0 -7 4 -1 5 2 3 5.5 0 7 -3 5.5 -5 2 -4 -1 0 -7 o 50 p -5 2 5 2 3 5.5 0 7 -3 5.5"),
    ("Duotone", "c -4 0 6 c 4 0 6 o 45 p 0 -4.5 1.6 -2.5 2 0 1.6 2.5 0 4.5 -1.6 2.5 -2 0 -1.6 -2.5"),
    ("Exposure", "b -9 -7 9 7 l -9 7 9 -7 l -7 -3 -2 -3 l -4.5 -5.5 -4.5 -0.5 l 2 3.5 7 3.5"),
    ("White Balance", "c 0 0 3 l 0 -7 0 -5 l 0 5 0 7 l -7 0 -5 0 l 5 0 7 0 o 45 b -13 -4 -10 4 f 10 -4 13 4"),
    ("Vibrance", "o 40 f -11 1 -7 7 o 60 f -5 -2 -1 7 o 80 f 1 -4 5 7 o 100 f 7 -7 11 7"),
    ("Hue Shift", "a 0 0 6.5 -60 200 p 6.5 -2 6 -8.5 0 -5 o 50 d 0 0 2"),
    ("Color Isolation", "o 40 c -9 0 3.5 c 9 0 3.5 o 100 d 0 0 5"),
    ("Posterize", "l -12 7 -12 4 -6 4 -6 1 0 1 0 -2 6 -2 6 -5 12 -5"),
    ("Threshold", "l -12 6 0 6 0 -6 12 -6 o 40 l 0 -8 0 8"),
    ("Solarize", "l -12 7 0 -6 12 7 o 40 l -12 7 12 7"),
    ("Dehaze", "l -12 6 -5 -4 0 2 5 -6 12 6 o 45 l -13 0 -8 0 l 7 0 13 0 l -13 3 -9 3 l 9 3 13 3"),
    ("Local Contrast", "c 0 0 7 o 60 f -4 -4 0 0 f 0 0 4 4 o 25 f 0 -4 4 0 f -4 0 0 4"),
    ("Thermal", "c 0 5 2.5 l -1.5 3 -1.5 -6 0 -7.5 1.5 -6 1.5 3 o 60 l 5 -5 9 -5 l 5 -2 8 -2 l 5 1 9 1"),
    // Looks
    ("Vignette", "b -12 -7 12 7 c 0 0 5.5 o 35 p -12 -7 -6 -7 -12 -2 p 12 -7 6 -7 12 -2 p -12 7 -6 7 -12 2 p 12 7 6 7 12 2"),
    ("Bleach Bypass", "l -5 -7 5 -7 l -3 -7 -3 -2 -8 7 8 7 3 -2 3 -7 o 45 p -5.5 3 5.5 3 8 7 -8 7"),
    ("Cross Process", "l -12 6 -4 5 4 -5 12 -6 o 55 l -12 -6 -4 -5 4 5 12 6"),
    ("Teal & Orange", "a 0 0 7 90 270 l 0 -7 0 7 o 60 p 0 -7 3.5 -6 6 -3.5 7 0 6 3.5 3.5 6 0 7"),
    ("Faded Film", "b -10 -7 10 7 o 60 f -8 -6 -6 -4 f -8 -1 -6 1 f -8 4 -6 6 f 6 -6 8 -4 f 6 -1 8 1 f 6 4 8 6 o 30 f -4 -5 4 5"),
    ("Night Vision", "c -5.5 1 4.5 c 5.5 1 4.5 l -1 0 1 0 l -8 -3 -6 -7 l 8 -3 6 -7 o 50 d -5.5 1 2 d 5.5 1 2"),
    ("Day for Night", "a -4 0 6 60 300 a 0 0 5 110 250 o 60 d 8 -4 1.2 d 11 2 0.9 d 6 4 0.9"),
    // Light
    ("Glow", "d 0 0 3 o 45 c 0 0 5.5 o 60 l 0 -8 0 -7 l 0 7 0 8 l 7 0 8.5 0 l -7 0 -8.5 0 l 5 -5 6 -6 l -5 5 -6 6 l 5 5 6 6 l -5 -5 -6 -6"),
    ("Light Rays", "d -9 -6 2 l -5 -5 13 -3 l -6 -3 13 6 l -8 -2 -2 8 o 45 l -5 -4 13 1 l -7 -2 6 8"),
    ("Lens Flare", "d -9 -5 2.5 o 60 c -2 -1 2 c 4 2 3.5 d 11 6 1.2 o 35 l -15 -8 15 8"),
    ("Glint", "p 0 -8 1.5 -1.5 10 0 1.5 1.5 0 8 -1.5 1.5 -10 0 -1.5 -1.5"),
    ("Light Leak", "b -12 -7 12 7 o 60 p 12 -7 3 -7 7 -1 4 7 12 7 o 30 p 3 -7 -2 -7 2 0 -1 7 4 7 7 -1"),
    ("Halation", "f -3 -5 3 5 o 55 b -5.5 -7 5.5 7 o 25 b -8 -8.5 8 8.5"),
    ("Flicker", "l 2 -8 -4 1 0 1 -2 8 4 -1 0 -1 2 -8 o 45 l -10 -5 -10 5 l 10 -5 10 5"),
    ("Strobe", "f -12 -6 -8 6 f -1 -6 3 6 f 10 -6 13 6 o 35 b -8 -6 -1 6 b 3 -6 10 6"),
    // Stylize
    ("Edge Detect", "b -9 -6 1 4 c 5 1 6"),
    ("Pencil Sketch", "l -9 7 -7 3 5 -7 8 -4 -5 6 -9 7 o 55 l 3 -5 6 -2 l 1 7 11 7"),
    ("Emboss", "l -8 6 -8 -6 8 -6 o 40 l 8 -6 8 6 -8 6 o 70 f -4 -2 4 2"),
    ("Cartoon", "c 0 0 7 d -2.5 -2 1 d 2.5 -2 1 a 0 0 4 20 160"),
    ("Oil Paint", "l 11 -8 2 1 p 3 -1 0 1 -3 5 -8 7 -2 7 3 4 4 1"),
    ("Halftone", "d -10 -5 2.6 d -4 -5 2.1 d 2 -5 1.5 d 8 -5 0.9 d -10 0 2.1 d -4 0 1.5 d 2 0 1 d 8 0 0.6 d -10 5 1.5 d -4 5 1 d 2 5 0.6"),
    ("Crosshatch", "l -12 4 0 -8 l -8 7 7 -8 l -1 7 12 -6 o 55 l -12 -4 0 8 l -7 -8 8 7 l 0 -8 12 4"),
    ("Stained Glass", "b -10 -7 10 7 l -10 -1 -3 1 -1 -7 l -3 1 -5 7 l -3 1 5 -1 10 -5 l 5 -1 6 7"),
    ("Dither", "f -11 -6 -5 6 f -3 -6 -1 -4 f -3 -2 -1 0 f -3 2 -1 4 f 1 -4 3 -2 f 1 0 3 2 f 1 4 3 6 o 60 f 5 -6 6.5 -4.5 f 5 0 6.5 1.5 f 9 -3 10.5 -1.5 f 9 3 10.5 4.5"),
    ("RGB Split", "o 45 b -11 -6 3 6 o 70 b -7 -6 7 6 o 100 b -3 -6 11 6"),
    ("Digital Glitch", "l -11 -7 9 -7 9 -3 l -11 -7 -11 -3 l -7 -2 13 -2 l -13 2 7 2 l 9 3 9 7 -11 7 -11 3 o 60 f -4 -1 5 1"),
    ("Drop Shadow", "b -9 -7 4 3 o 50 p 5 -4 8 -4 8 7 -6 7 -6 4 5 4"),
    ("Border", "b -12 -7.5 12 7.5 o 60 b -9 -5 9 5"),
    ("Letterbox", "b -12 -7.5 12 7.5 f -12 -7.5 12 -4 f -12 4 12 7.5"),
    // Texture
    ("Film Grain", "b -12 -7 12 7 d -8 -4 0.8 d -3 -5 0.8 d 3 -3 0.8 d 8 -5 0.8 d -6 0 0.8 d 0 1 0.8 d 6 1 0.8 d 10 -1 0.8 d -9 4 0.8 d -2 5 0.8 d 4 4.5 0.8 d 9 4 0.8"),
    ("Analog Tape", "b -12 -6 12 6 c -5 0 2.5 c 5 0 2.5 o 50 l -5 -2.5 5 -2.5 l -7 6 -5 4 5 4 7 6"),
    ("Scan Lines", "l -12 -7 12 -7 l -12 -2.3 12 -2.3 l -12 2.3 12 2.3 l -12 7 12 7 o 40 l -12 -4.6 12 -4.6 l -12 0 12 0 l -12 4.6 12 4.6"),
    ("Tube Screen", "l -10 -5 0 -6.5 10 -5 11 0 10 5 0 6.5 -10 5 -11 0 -10 -5 o 50 l -7 -2 7 -2 l -7 2 7 2"),
    ("Film Damage", "b -12 -7 12 7 l -3 -7 -4 7 l 5 -7 5 0 o 60 l -8 3 -7 4 -8 5 l 8 3 9 2 d 1 -3 0.8"),
    ("Paper", "l 4 -7 -8 -7 -8 7 8 7 8 -3 4 -7 4 -3 8 -3 o 45 l -5 0 5 0 l -5 3 3 3"),
    ("Snowfall", "l 0 -7 0 7 l -6 -3.5 6 3.5 l -6 3.5 6 -3.5 o 60 d -11 -4 1 d 11 3 1 d -10 5 1 d 10 -5 1"),
    ("Rainfall", "l -9 -7 -11 -1 l -2 -4 -4 2 l 5 -7 3 -1 l 11 -3 9 3 o 60 l -8 2 -10 8 l 0 3 -1.5 7.5 l 6 2 4 8"),
    // Warp
    ("Lens Distortion", "l -12 -7 0 -4.5 12 -7 l -12 7 0 4.5 12 7 l -12 -7 -9.5 0 -12 7 l 12 -7 9.5 0 12 7 o 50 l -10 0 10 0 l 0 -5 0 5"),
    ("Bulge", "c 0 0 5 l -13 0 -5 0 l 5 0 13 0 l 0 -8 0 -5 l 0 5 0 8 o 50 a 0 -4 5 40 140 a 0 4 5 220 320"),
    ("Twirl", "a 0 0 2.5 0 270 a 1 0 5 -90 120 a -1 0 7 90 300"),
    ("Ripple", "c 0 0 2 o 65 c 0 0 4.8 o 40 c 0 0 7.8"),
    ("Wave", "w -13 -4 26 2 2.5 w -13 0 26 2 2.5 w -13 4 26 2 2.5"),
    ("Heat Haze", "l -7 7 -9 3 -5 -2 -7 -7 l 0 7 -2 3 2 -2 0 -7 l 7 7 5 3 9 -2 7 -7"),
    ("Kaleidoscope", "l 7 0 3.5 6 -3.5 6 -7 0 -3.5 -6 3.5 -6 7 0 l -7 0 7 0 l -3.5 -6 3.5 6 l -3.5 6 3.5 -6 o 50 p 0 0 7 0 3.5 6"),
    ("Mirror", "l 0 -8 0 8 l -4 -5 -11 5 -4 5 -4 -5 o 45 p 4 -5 11 5 4 5"),
    ("Polar", "c 0 0 7 c 0 0 3.5 o 50 l 0 -7 0 7 l -7 0 7 0"),
    ("Video Wall", "b -12 -7 -5 -1 b -3.5 -7 3.5 -1 b 5 -7 12 -1 b -12 1 -5 7 b -3.5 1 3.5 7 b 5 1 12 7"),
    // Transform
    ("Perspective", "l -9 -4 9 -7.5 9 7.5 -9 4 -9 -4 o 50 l -9 0 9 0 l 1 -6 1 6"),
    ("Corner Pin", "l -9 -5 10 -7 7 6 -10 4 -9 -5 d -9 -5 1.8 d 10 -7 1.8 d 7 6 1.8 d -10 4 1.8"),
    ("Camera Shake", "b -8 -5 5 5 l 5 -1 9 -4 9 4 5 1 o 50 l -12 -5 -12 5 l 12 -6 12 6 l -10 -8 6 -8"),
    ("Spin", "a 0 0 6.5 20 160 a 0 0 6.5 200 340 p 6 -5 7.5 1 2.5 -1 p -6 5 -7.5 -1 -2.5 1"),
    ("Skew", "l -6 -6 12 -6 6 6 -12 6 -6 -6 o 40 l -9 -6 -9 0 l 9 0 9 6"),
    // Repair
    ("Noise Reduction", "d -11 -4 0.9 d -7 2 0.9 d -10 5 0.9 d -6 -5 0.9 d -8 -1 0.9 d -4 5 0.9 o 60 l -1 0 4 0 o 100 w 5 0 9 3 1"),
    ("Deinterlace", "l -12 -6 -2 -6 l -9 -3 1 -3 l -12 0 -2 0 l -9 3 1 3 l -12 6 -2 6 o 60 f 5 -6 12 6"),
    ("Deband", "o 25 f -12 -6 -7 6 o 45 f -7 -6 -2 6 o 65 f -2 -6 3 6 o 85 l 6 6 12 -6 l 6 2 10 -6 l 9 6 12 0"),
    // Keying
    ("Chroma Key", "b -12 -7 12 7 d 0 -2 2.5 p -5 7 -4 3 0 1.5 4 3 5 7 o 45 l -12 -2 -7 -7 l -12 4 -8 0 l 12 -2 7 -7 l 12 4 8 0"),
    ("Luma Key", "c -5 0 5.5 l 0 0 12 0 12 4 l 8 0 8 3 o 55 d -5 0 2.5"),
    // Sound
    ("Equalizer", "l -9 -7 -9 7 l -3 -7 -3 7 l 3 -7 3 7 l 9 -7 9 7 f -11 1 -7 4 f -5 -4 -1 -1 f 1 -1 5 2 f 7 -5 11 -2"),
    ("High Pass", "l -12 7 -7 5 -3 -3 1 -5 12 -5 o 40 l -12 7 12 7"),
    ("Low Pass", "l 12 7 7 5 3 -3 -1 -5 -12 -5 o 40 l -12 7 12 7"),
    ("Telephone", "l -10 -5 -6 -7 -4 -3 -6 -1 -1 5 2 4 5 7 2 8 -4 6 -9 0 -10 -5 o 60 a 0 -1 5 -80 10 a 0 -1 9 -80 10"),
    ("Compressor", "l -10 7 1 -3 11 -5 o 40 l 1 -3 5 -7 l -10 7 11 7"),
    ("Limiter", "l -12 -5 12 -5 w -12 1 24 5 2.5"),
    ("Noise Gate", "l -11 7 -11 -7 -4 -7 -4 7 l 4 7 4 -7 11 -7 11 7 o 45 w -3.5 0 7 2 1"),
    ("De-Esser", "l 5 -5 2 -7 -3 -6.5 -5 -4 -3 -1 3 1 5 4 3 6.5 -2 7 -5 5 o 50 l -11 7 11 -7"),
    ("Hum Remover", "w -12 0 24 5 1.5 o 60 l -8 7 8 -7"),
    ("Reverb", "l -11 6 -11 -6 l -7 6 -7 -3 l -3 6 -3 0 l 1 6 1 2 l 5 6 5 3.5 l 9 6 9 4.8 o 40 l -13 6 13 6"),
    ("Echo", "d -10 0 1.8 a -10 0 5 -50 50 o 65 a -10 0 11 -40 40 o 40 a -10 0 17 -28 28"),
    ("Stereo Width", "l -4 0 -12 0 -9 -3 l -12 0 -9 3 l 4 0 12 0 9 -3 l 12 0 9 3 d 0 0 1.5"),
    ("Auto Pan", "a 0 8 11 205 335 p 13 2 7 1 11 -4 p -13 2 -7 1 -11 -4 d 0 4 1.8"),
    ("Mono", "d 0 0 3 c 0 0 6.5"),
    ("Center Cut", "l -4 -6 -4 6 l 4 -6 4 6 o 60 f -12 -4 -7 4 f 7 -4 12 4"),
    ("Pitch", "l -9 4 -9 -6 -2 -7 -2 3 d -11 4 2 d -4 3 2 o 70 l 8 7 8 -7 5 -4 l 8 -7 11 -4"),
    ("Tremolo", "l -12 -1 -12 1 l -9 -4 -9 4 l -6 -7 -6 7 l -3 -4 -3 4 l 0 -1 0 1 l 3 -4 3 4 l 6 -7 6 7 l 9 -4 9 4 l 12 -1 12 1"),
    ("Vibrato", "w -13 0 9 6 2.5 w -4 0 17 6 2.5"),
    ("Chorus", "w -12 -3 24 3 2 o 65 w -10 0 24 3 2 o 40 w -8 3 24 3 2"),
    ("Flanger", "l -12 6 -8 -6 -4 6 0 -6 4 6 8 -6 12 6 o 40 l -12 3 12 -3"),
    ("Phaser", "a 0 0 7 90 270 a 0 0 7 -90 90 w -7 0 14 4 1"),
    ("Robot", "b -7 -4 7 6 l 0 -4 0 -7 d 0 -7.5 1.2 d -3 0 1.3 d 3 0 1.3 l -3 3.5 3 3.5 o 60 l -10 -1 -10 3 l 10 -1 10 3"),
    ("Distortion", "l -12 0 -9 -6 -4 -6 -4 6 1 6 1 -6 6 -6 6 6 10 6 12 0"),
    ("Bit Crusher", "l -12 2 -9 2 -9 -4 -5 -4 -5 -6 -1 -6 -1 0 3 0 3 5 7 5 7 6 10 6 10 1 12 1"),
    // Transitions that aren't a shape
    ("Cross Dissolve", "p -12 -6 6 -6 -12 6 o 45 p 12 6 -6 6 12 -6"),
    ("Additive Dissolve", "p -12 -6 6 -6 -12 6 o 45 p 12 6 -6 6 12 -6 o 100 l -3 0 3 0 l 0 -3 0 3"),
    ("Lighten Dissolve", "p -12 -6 6 -6 -12 6 o 45 p 12 6 -6 6 12 -6 o 100 c 0 0 3"),
    ("Blur Dissolve", "p -12 -6 -2 -6 -12 1 o 60 l 2 -6 -12 5 l 6 -5 -7 6 o 35 p 12 6 2 6 12 -1"),
    ("Dip to Color", "p -13 -6 0 6 -13 6 p 13 -6 0 6 13 6 o 40 l -13 6 13 6"),
    ("Flash", "o 40 f -13 -6 -5 6 f 5 -6 13 6 o 100 p 2 -8 -4 1 0 1 -2 8 4 -1 0 -1"),
    ("Smooth Cut", "c -7 -2.5 2.5 a -7 6 5 180 360 o 45 c 0 -2.5 2.5 a 0 6 5 180 360 o 100 c 7 -2.5 2.5 a 7 6 5 180 360"),
    ("Noise Dissolve", "f -12 -6 -7 6 f -6 -5 -4 -3 f -5 0 -3 2 f -6 4 -4 6 f -1 -2 1 0 f 0 3 1.5 4.5 f 3 -5 4.5 -3.5 o 35 b -12 -6 12 6"),
    ("Glitch Cut", "f -12 -6 -1 -3 f -12 3 1 6 f -9 -2 3 2 o 45 f 0 -6 12 -3 f 4 -2 12 2 f 2 3 12 6"),
    ("Pixelate", "f -12 -6 -4 2 f -4 2 0 6 f 0 -6 4 -2 f 4 2 6 4 f 8 -4 9.5 -2.5 o 40 b -12 -6 12 6"),
    ("Ripple Dissolve", "w -12 -5 24 1.5 2 w -12 0 24 2.5 2 o 45 w -12 5 24 1.5 2"),
    ("Light Burn", "o 40 b -12 -6 12 6 o 100 p -4 -6 0 -2 3 -6 6 0 4 6 -2 6 -6 1"),
    // Shapes and pictures that say little when small
    ("Fan Wipe", "b -12 -7 12 7 p 0 7 -9 -7 9 -7 o 50 l 0 7 0 -7"),
    ("Zoom Through", "b -12 -7.5 12 7.5 o 70 b -7 -4.5 7 4.5 o 100 f -3 -2 3 2 o 45 l -12 -7.5 -3 -2 l 12 -7.5 3 -2 l -12 7.5 -3 2 l 12 7.5 3 2"),
    ("Cross Zoom", "c -2 -1 5 l 2 3 7 7 l -4.5 -1 0.5 -1 l -2 -3.5 -2 1.5 o 45 l 6 -6 11 -6 l 8 -2 13 -2"),
    ("Flip Over", "p -11 -5 -2 -7.5 -2 7.5 -11 5 o 50 p 11 -5 2 -7.5 2 7.5 11 5 o 100 l 0 -8 0 8"),
    ("Grid", "b -12 -7 12 7 o 60 l -6 -7 -6 7 l 0 -7 0 7 l 6 -7 6 7 l -12 -2.3 12 -2.3 l -12 2.3 12 2.3"),
    ("Starfield", "p 0 -4 1 -1 4 0 1 1 0 4 -1 1 -4 0 -1 -1 d -9 -5 1 d 9 4 1.2 d 7 -6 0.8 d -7 5 0.9 o 55 d -12 1 0.8 d 12 -2 0.8 d 3 7 0.7 d -3 -7 0.7"),
    ("Bokeh Lights", "o 45 d -7 1 4.5 o 70 d 3 -3 3.5 o 35 d 9 3 4 o 100 c -7 1 4.5 c 3 -3 3.5 c 9 3 4"),
    // Cross fades
    ("Linear Fade", "l -12 -6 12 6 o 60 l -12 6 12 -6"),
    ("Equal Power Fade", "l -12 -6 -3 -5 6 0 12 6 o 60 l 12 -6 3 -5 -6 0 -12 6"),
    ("Smooth Fade", "l -12 -6 -6 -5.5 0 0 6 5.5 12 6 o 60 l -12 6 -6 5.5 0 0 6 -5.5 12 -6"),
];

pub(super) fn shape(name: &str) -> Option<&'static str> {
    ICONS.iter().find(|i| i.0 == name).map(|i| i.1)
}

/// Draw `name`'s icon in the middle of `r`. False if it has none.
pub fn paint(p: &Painter, r: Rect, name: &str, color: Color32) -> bool {
    let Some(shape) = shape(name) else { return false };
    let k = (r.width() / 36.0).min(r.height() / 20.0);
    let at = |x: f32, y: f32| r.center() + eframe::egui::vec2(x, y) * k;
    let mut words = shape.split(' ').peekable();
    let mut col = color;
    while let Some(what) = words.next() {
        let mut n: Vec<f32> = Vec::new();
        while let Some(v) = words.peek().and_then(|w| w.parse().ok()) {
            n.push(v);
            words.next();
        }
        let line = Stroke::new(1.2, col);
        let points = |n: &[f32]| -> Vec<Pos2> { n.chunks_exact(2).map(|c| at(c[0], c[1])).collect() };
        match (what, n.as_slice()) {
            ("o", &[v]) => col = color.gamma_multiply(v / 100.0),
            ("l", n) => drop(p.add(Shape::line(points(n), line))),
            ("p", n) => fill(p, points(n), col),
            ("c", &[x, y, r]) => drop(p.circle_stroke(at(x, y), r * k, line)),
            ("d", &[x, y, r]) => drop(p.circle_filled(at(x, y), (r * k).max(0.6), col)),
            ("b", &[x0, y0, x1, y1]) => drop(p.rect_stroke(Rect::from_two_pos(at(x0, y0), at(x1, y1)), 0.0, line, StrokeKind::Middle)),
            ("f", &[x0, y0, x1, y1]) => drop(p.rect_filled(Rect::from_two_pos(at(x0, y0), at(x1, y1)), 0.0, col)),
            ("a", &[x, y, r, a, b]) => {
                let arc = (0..=20).map(|i| (a + (b - a) * i as f32 / 20.0).to_radians()).map(|t| at(x + r * t.cos(), y + r * t.sin()));
                p.add(Shape::line(arc.collect(), line));
            }
            ("w", &[x, y, len, high, n]) => {
                let wave = (0..=48).map(|i| i as f32 / 48.0).map(|u| at(x + len * u, y - high * (u * n * std::f32::consts::TAU).sin()));
                p.add(Shape::line(wave.collect(), line));
            }
            _ => debug_assert!(false, "{name}: {what} {n:?}"),
        }
    }
    true
}

/// A filled shape that may bend inwards, as triangles.
fn fill(p: &Painter, points: Vec<Pos2>, col: Color32) {
    let mut m = eframe::egui::Mesh::default();
    points.iter().for_each(|q| m.colored_vertex(*q, col));
    let cross = |a: Pos2, b: Pos2, c: Pos2| (b - a).x * (c - b).y - (b - a).y * (c - b).x;
    let way = (0..points.len()).map(|i| points[i].to_vec2()).zip((1..=points.len()).map(|i| points[i % points.len()])).map(|(a, b)| a.x * b.y - a.y * b.x).sum::<f32>();
    let mut left: Vec<usize> = (0..points.len()).collect();
    // One ear after another, until a triangle is left.
    while left.len() > 2 {
        let n = left.len();
        let ear = (0..n).find(|&i| {
            let [a, b, c] = [left[(i + n - 1) % n], left[i], left[(i + 1) % n]];
            let t = [points[a], points[b], points[c]];
            let inside = |q: Pos2| (0..3).all(|k| cross(t[k], t[(k + 1) % 3], q) * way > 0.0);
            cross(t[0], t[1], t[2]) * way >= 0.0 && !left.iter().any(|&q| inside(points[q]))
        });
        let i = ear.unwrap_or(0);
        m.add_triangle(left[(i + n - 1) % n] as u32, left[i] as u32, left[(i + 1) % n] as u32);
        left.remove(i);
    }
    p.add(m);
    let mut edge = points;
    edge.push(edge.first().copied().unwrap_or(pos2(0.0, 0.0)));
    p.add(Shape::line(edge, Stroke::new(0.7, col))); // smooth edges
}

#[cfg(test)]
mod tests {
    /// Everything that doesn't draw itself has an icon, and no icon is for something that's gone.
    #[test]
    fn everything_has_an_icon() {
        use super::super::effects::{draws_itself, library};
        let without: Vec<&str> = library().iter().filter(|i| !draws_itself(i) && super::shape(i.name).is_none()).map(|i| i.name).collect();
        assert!(without.is_empty(), "{without:?}");
        let stray: Vec<&str> = super::ICONS.iter().map(|i| i.0).filter(|n| !library().iter().any(|i| i.name == *n)).collect();
        assert!(stray.is_empty(), "{stray:?}");
    }
}
