//! The Effects tab of the Edit page: transitions, titles, generators, filters and sound effects, dragged onto
//! the timeline or double-clicked onto what's selected; and their settings in the inspector.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock};

use eframe::egui::{self, Align2, Color32, ColorImage, FontId, Rect, RichText, Sense, Stroke, StrokeKind, TextureHandle, TextureOptions, pos2, vec2};

use super::widgets::{dial, empty_state, round_fill, round_image, round_stroke};
use super::{ACCENT, App, Media};
use crate::anim::{Interp, Key};
use crate::comp::{Comp, Img, Op, Xform};
use crate::decode::{GENERATOR, generator_info, is_generator};
use crate::fx::{self, Fx, Group, SPECS};
use crate::grade::{Effect, Grade};
use crate::project::Meta;
use crate::text::{Align, Text};
use crate::timeline::{Clip, ClipRef, Kind, SEC, Trans};

/// Dragged from the Effects tab: an index into `library()`.
pub struct DragFx(pub usize);

pub enum What {
    Filter(Op),
    Transition,
    Sound,
    SoundTransition,
    /// Makes a title's composition for a clip of this length.
    Title(fn(i64) -> Comp),
    Generator(Op),
    Adjustment,
    /// A clip with an empty composition, to be built on the Compose page.
    Composition,
}

pub struct Item {
    pub name: &'static str,
    pub section: &'static str,
    pub cat: &'static str,
    pub what: What,
}

impl Item {
    /// The kind of track it goes on.
    pub fn kind(&self) -> Kind {
        if matches!(self.what, What::Sound | What::SoundTransition) { Kind::Audio } else { Kind::Video }
    }

    fn favorite(&self) -> String {
        format!("{}/{}", self.section, self.name)
    }

    /// Makes a clip of its own, rather than changing one.
    pub fn is_clip(&self) -> bool {
        matches!(self.what, What::Title(_) | What::Generator(_) | What::Adjustment | What::Composition)
    }

    pub fn is_transition(&self) -> bool {
        matches!(self.what, What::Transition | What::SoundTransition)
    }

    /// The composition of the clip it makes.
    pub fn comp(&self, len: i64) -> Option<Comp> {
        match &self.what {
            What::Title(f) => Some(f(len)),
            What::Generator(op) => Some(layers(vec![(op.clone(), vec![])])),
            What::Composition => Some(layers(vec![])),
            _ => None,
        }
    }
}

const SECTIONS: [&str; 6] = ["Video Transitions", "Audio Transitions", "Titles", "Generators", "Effects", "Audio Effects"];

/// Everything in the Effects tab.
pub fn library() -> &'static [Item] {
    static ALL: LazyLock<Vec<Item>> = LazyLock::new(|| {
        let mut out: Vec<Item> = TITLES.iter().map(|(cat, name, f)| Item { name, section: "Titles", cat, what: What::Title(*f) }).collect();
        out.push(Item { name: "Adjustment Clip", section: "Effects", cat: "Adjustment", what: What::Adjustment });
        out.push(Item { name: "Mini Composition", section: "Effects", cat: "Adjustment", what: What::Composition });
        for (cat, op) in Op::catalog() {
            // Compose nodes that make sense on their own; the rest need wiring up there.
            match &op {
                Op::Gradient { .. } => out.push(Item { name: "Gradient", section: "Generators", cat: "Generators", what: What::Generator(op) }),
                Op::Fx(f) if f.spec().is_some_and(|s| s.group == Group::Generator) => out.push(Item { name: op.label(), section: "Generators", cat: "Generators", what: What::Generator(op) }),
                Op::Fx(_) | Op::Blur { .. } | Op::ColorCorrect { .. } | Op::Sharpen { .. } | Op::Glow { .. } | Op::Vignette { .. } | Op::Grain { .. } | Op::Invert | Op::ColorSpace(_) | Op::ChromaKey { .. } | Op::LumaKey { .. } => {
                    let cat = match &op {
                        Op::Blur { .. } | Op::Sharpen { .. } => "Blur",
                        Op::Glow { .. } => "Light",
                        Op::Vignette { .. } => "Looks",
                        Op::Grain { .. } => "Texture",
                        Op::ChromaKey { .. } | Op::LumaKey { .. } => "Keying",
                        _ => cat,
                    };
                    out.push(Item { name: op.label(), section: "Effects", cat, what: What::Filter(op) });
                }
                _ => {}
            }
        }
        for s in SPECS {
            let (section, what) = match s.group {
                Group::Transition => ("Video Transitions", What::Transition),
                Group::AudioTransition => ("Audio Transitions", What::SoundTransition),
                Group::Audio => ("Audio Effects", What::Sound),
                _ => continue,
            };
            out.push(Item { name: s.name, section, cat: s.cat, what });
        }
        out
    });
    &ALL
}

// ---- titles ----------------------------------------------------------------------------------

type Keys = Vec<(&'static str, Vec<(i64, f32)>)>;

/// A composition of drawn layers, first at the bottom, with keyframes.
fn layers(ops: Vec<(Op, Keys)>) -> Comp {
    let mut c = Comp::new();
    let out = c.output().unwrap();
    c.nodes.retain(|n| n.id == out);
    c.nodes[0].inputs = vec![None];
    c.nodes[0].pos = [480.0, 72.0];
    let mut below = None;
    for (i, (op, keys)) in ops.into_iter().enumerate() {
        let id = c.add(op, [48.0, 72.0 + 96.0 * i as f32]);
        for (name, keys) in keys {
            // Steady motion with two keys, eased otherwise (a fade in and out).
            let interp = if keys.len() == 2 && name != "Opacity" && !name.starts_with("Size") { Interp::Linear } else { Interp::Smooth };
            let curve = crate::anim::Curve { keys: keys.into_iter().map(|(t, v)| Key { t, v, interp, bend: [None; 2] }).collect() };
            c.node_mut(id).unwrap().anim.insert(name.into(), curve);
        }
        below = Some(match below {
            None => id,
            Some(b) => {
                let m = c.add(Op::Merge { mode: crate::comp::Blend::Normal, blend: 1.0, xform: Xform::default() }, [264.0, 72.0 + 96.0 * i as f32]);
                c.connect(b, m, 0);
                c.connect(id, m, 1);
                m
            }
        });
    }
    if let Some(b) = below {
        c.connect(b, out, 0);
    }
    c
}

fn text(s: &str, size: f32, center: [f32; 2]) -> Text {
    Text { text: s.into(), size, center, ..Text::default() }
}

fn title(t: Text, keys: Keys) -> Comp {
    layers(vec![(Op::Text(t), keys)])
}

/// Up over the first part of a clip of length `len`, down over the last.
fn in_out(len: i64) -> Vec<(i64, f32)> {
    let d = (SEC * 6 / 10).min(len / 3).max(1);
    vec![(0, 0.0), (d, 1.0), (len.max(3 * d) - d, 1.0), (len.max(3 * d), 0.0)]
}

/// From `a` to `b` in the first `time`.
fn go(time: i64, a: f32, b: f32) -> Vec<(i64, f32)> {
    vec![(0, a), (time, b)]
}

/// The same, both parts of the position (they're keyed together).
fn slide(time: i64, a: [f32; 2], b: [f32; 2]) -> Keys {
    vec![("Center X", go(time, a[0], b[0])), ("Center Y", go(time, a[1], b[1]))]
}

const DARK: [f32; 4] = [0.05, 0.06, 0.09, 0.85];
const ROLL: &str = "DIRECTED BY\nFirst Last\n\nWRITTEN BY\nFirst Last\n\nEDITED BY\nFirst Last\n\nMUSIC BY\nFirst Last\n\nTHANK YOU\nEveryone who helped";

static TITLES: &[(&str, &str, fn(i64) -> Comp)] = &[
    ("Basic", "Text", |_| title(text("Title", 0.12, [0.5, 0.5]), vec![])),
    ("Basic", "Bold Title", |_| title(Text { bold: true, ..text("BIG TITLE", 0.2, [0.5, 0.5]) }, vec![])),
    ("Basic", "Boxed Text", |_| title(Text { box_color: DARK, padding: 0.03, ..text("Boxed text", 0.09, [0.5, 0.5]) }, vec![])),
    ("Basic", "Outlined Text", |_| title(Text { bold: true, outline: 0.006, ..text("Outlined", 0.16, [0.5, 0.5]) }, vec![])),
    ("Basic", "Shadowed Text", |_| title(Text { bold: true, shadow: 0.012, ..text("Shadow", 0.16, [0.5, 0.5]) }, vec![])),
    ("Basic", "Title and Subtitle", |_| layers(vec![
        (Op::Text(Text { bold: true, ..text("Main Title", 0.15, [0.5, 0.45]) }), vec![]),
        (Op::Text(Text { color: [0.8, 0.8, 0.8, 1.0], ..text("A line that says more", 0.055, [0.5, 0.58]) }), vec![]),
    ])),
    ("Basic", "Quote", |_| layers(vec![
        (Op::Text(Text { italic: true, font: "Georgia".into(), ..text("“Something worth\nremembering.”", 0.09, [0.5, 0.45]) }), vec![]),
        (Op::Text(Text { color: [0.8, 0.8, 0.8, 1.0], ..text("Someone Wise", 0.045, [0.5, 0.65]) }), vec![]),
    ])),
    ("Lower Thirds", "Lower Third", |_| layers(vec![
        (Op::Text(Text { align: Align::Left, box_color: DARK, padding: 0.012, ..text("Role or place", 0.042, [0.08, 0.86]) }), slide(SEC / 2, [-0.5, 0.86], [0.08, 0.86])),
        (Op::Text(Text { align: Align::Left, bold: true, box_color: [0.85, 0.42, 0.12, 1.0], padding: 0.012, ..text("First Last", 0.06, [0.08, 0.775]) }), slide(SEC * 4 / 10, [-0.5, 0.775], [0.08, 0.775])),
    ])),
    ("Lower Thirds", "Simple Lower Third", |len| layers(vec![
        (Op::Text(Text { align: Align::Left, color: [0.85, 0.85, 0.85, 1.0], shadow: 0.004, ..text("Role or place", 0.04, [0.08, 0.87]) }), vec![("Opacity", in_out(len))]),
        (Op::Text(Text { align: Align::Left, bold: true, shadow: 0.004, ..text("First Last", 0.065, [0.08, 0.8]) }), vec![("Opacity", in_out(len))]),
    ])),
    ("Lower Thirds", "Location", |_| title(Text { align: Align::Left, bold: true, tracking: 0.12, shadow: 0.004, ..text("CITY, COUNTRY\nDATE", 0.05, [0.08, 0.83]) }, vec![("Write On", go(SEC * 3 / 2, 0.0, 1.0))])),
    ("Lower Thirds", "Corner Label", |_| title(Text { align: Align::Right, bold: true, box_color: [0.75, 0.1, 0.1, 1.0], padding: 0.012, ..text("LIVE", 0.045, [0.94, 0.09]) }, vec![])),
    ("Lower Thirds", "Subtitle", |_| title(Text { outline: 0.0035, ..text("What is being said", 0.055, [0.5, 0.88]) }, vec![])),
    ("Animated", "Fade In and Out", |len| title(text("Title", 0.13, [0.5, 0.5]), vec![("Opacity", in_out(len))])),
    ("Animated", "Typewriter", |_| title(Text { font: "Consolas".into(), ..text("Typed out,\nletter by letter", 0.09, [0.5, 0.5]) }, vec![("Write On", go(SEC * 2, 0.0, 1.0))])),
    ("Animated", "Rise Up", |_| title(Text { bold: true, ..text("Rise Up", 0.14, [0.5, 0.5]) }, [slide(SEC * 7 / 10, [0.5, 0.65], [0.5, 0.5]), vec![("Opacity", go(SEC * 7 / 10, 0.0, 1.0))]].concat())),
    ("Animated", "Slow Zoom", |len| title(Text { bold: true, ..text("Slow Zoom", 0.12, [0.5, 0.5]) }, vec![("Size", vec![(0, 0.11), (len, 0.15)]), ("Opacity", in_out(len))])),
    ("Animated", "Pop In", |_| title(Text { bold: true, ..text("POP!", 0.2, [0.5, 0.5]) }, vec![("Size", vec![(0, 0.01), (SEC * 2 / 10, 0.24), (SEC * 35 / 100, 0.2)])])),
    ("Animated", "Spread Letters", |len| title(Text { bold: true, ..text("CINEMATIC", 0.1, [0.5, 0.5]) }, vec![("Tracking", go(len, 0.05, 0.35)), ("Opacity", in_out(len))])),
    ("Credits", "Rolling Credits", |len| title(text(ROLL, 0.05, [0.5, 1.5]), slide(len, [0.5, 1.55], [0.5, -0.55]))),
    ("Credits", "News Crawl", |len| title(Text { bold: true, box_color: DARK, padding: 0.015, ..text("Breaking: something is happening right now   •   More details to follow", 0.05, [0.5, 0.93]) }, slide(len, [1.7, 0.93], [-0.7, 0.93]))),
    ("Credits", "Running Clock", |_| title(Text { font: "Consolas".into(), box_color: DARK, ..text("{time}", 0.07, [0.5, 0.88]) }, vec![])),
];

// ---- previews --------------------------------------------------------------------------------

pub(super) const TILE: egui::Vec2 = vec2(112.0, 63.0);

/// Two little scenes to show effects on: hills at sunset, and a night street of lit windows.
fn scene(night: bool) -> Img {
    let (w, h) = (TILE.x as usize, TILE.y as usize);
    let mut out = Img::new(w, h);
    for y in 0..h {
        for x in 0..w {
            let (u, v) = (x as f32 / w as f32, y as f32 / h as f32);
            let mix = |a: [f32; 3], b: [f32; 3], k: f32| -> [f32; 3] { std::array::from_fn(|i| a[i] + (b[i] - a[i]) * k) };
            let c = if night {
                let block = (u * 7.0).floor();
                let top = 0.25 + 0.3 * (crate::comp::noise(block as u32, 3, 1) * 0.5 + 0.5);
                let (wx, wy) = ((u * 28.0).fract(), (v * 16.0).fract());
                let lit = crate::comp::noise((u * 28.0) as u32, (v * 16.0) as u32, 9) > 0.1 && (0.2..0.8).contains(&wx) && (0.25..0.75).contains(&wy);
                if v < top { mix([0.05, 0.07, 0.2], [0.2, 0.2, 0.45], v * 2.0) } else if lit && v < 0.9 { [1.0, 0.8, 0.35] } else { [0.08, 0.1, 0.16] }
            } else {
                let sun = ((u - 0.68) * 1.78).hypot(v - 0.36);
                let hill = |base: f32, k: f32, p: f32| base + 0.07 * (u * k + p).sin() + 0.03 * (u * k * 2.7).sin();
                if v > hill(0.8, 7.0, 0.5) {
                    [0.16, 0.36, 0.2]
                } else if v > hill(0.62, 5.0, 2.0) {
                    [0.3, 0.42, 0.45]
                } else if sun < 0.11 {
                    [1.0, 0.93, 0.7]
                } else {
                    mix([0.3, 0.5, 0.85], [1.0, 0.68, 0.45], (v / 0.6).min(1.0))
                }
            };
            out.px[y * w + x] = [c[0], c[1], c[2], 1.0];
        }
    }
    out
}

/// What an item looks like at `k` (0..1) of its preview; None for sound.
fn preview(item: &Item, k: f32) -> Option<Img> {
    static SCENES: LazyLock<[Img; 2]> = LazyLock::new(|| [scene(false), scene(true)]);
    let (day, len) = (&SCENES[0], 4 * SEC);
    let t = (k * len as f32) as i64;
    Some(match &item.what {
        What::Sound | What::SoundTransition => return None,
        What::Transition => fx::transition(&Fx::named(item.name), day, &SCENES[1], k, 0.0, t),
        What::Filter(op) => {
            let mut op = op.clone();
            // Those that start out neutral show what they can do.
            for p in op.params() {
                match (item.name, p.name) {
                    ("Exposure", "Stops") => *p.value = 1.2,
                    ("White Balance", "Temperature") => *p.value = -0.7,
                    ("Color Correct", "Contrast") => *p.value = 1.6,
                    ("Blur", "Size") => *p.value = 60.0,
                    _ => {}
                }
            }
            let mut c = Comp::new();
            c.add_effect(op);
            let mut back = Img::new(day.w, day.h);
            back.px.fill([0.12, 0.12, 0.13, 1.0]);
            crate::comp::merge(back, &c.render(day.clone(), t, None), crate::comp::Blend::Normal, 1.0, None)
        }
        What::Adjustment => {
            let changed = fx::render(&Fx::named("Teal & Orange"), day, t);
            let mut out = day.clone();
            for (i, p) in out.px.iter_mut().enumerate().filter(|(i, _)| (i % day.w) > day.w / 4 && (i % day.w) < day.w * 3 / 4 && (i / day.w) > day.h / 5 && (i / day.w) < day.h * 4 / 5) {
                *p = changed.px[i];
            }
            out
        }
        // What one could hold: a shape of its own over the clips below.
        What::Composition => {
            let disc = crate::comp::Shape { size: [0.5, 0.5], ..Default::default() }.render(day.w, day.h, true);
            let mut out = day.clone();
            out.px.iter_mut().zip(&disc.px).for_each(|(p, d)| *p = std::array::from_fn(|c| p[c] + ([0.95, 0.55, 0.25, 1.0][c] - p[c]) * d[3]));
            out
        }
        What::Title(_) | What::Generator(_) => {
            let mut back = Img::new(day.w, day.h);
            back.px.fill([0.12, 0.13, 0.16, 1.0]);
            let mut c = item.comp(len)?;
            // Letters this small need to be a little bigger to be read.
            c.nodes.iter_mut().for_each(|n| if let Op::Text(t) = &mut n.op && t.size < 0.09 { t.size *= 1.5; });
            crate::comp::merge(back, &c.render(Img::new(day.w, day.h), t, None), crate::comp::Blend::Normal, 1.0, None)
        }
    })
}

/// The panel's tabs and the library's sections on them.
const TABS: [(&str, &[&str]); 6] = [("Video", &["Effects"]), ("Audio", &["Audio Effects"]), ("Transitions", &["Video Transitions", "Audio Transitions"]), ("Titles", &["Titles"]), ("Generators", &["Generators"]), (FAVORITES, &SECTIONS)];
const FAVORITES: &str = "Favorites";

/// Shapes, titles and generators are their own icon: a small grey picture of what they make.
pub(super) fn draws_itself(item: &Item) -> bool {
    super::icons::shape(item.name).is_none() && match item.what {
        What::Transition => matches!(item.cat, "Iris" | "Wipe" | "Motion"),
        What::Title(_) | What::Generator(_) => true,
        _ => false,
    }
}

fn small_picture(item: &Item) -> Option<Img> {
    let (w, h) = (84, 48);
    let flat = |v: f32| {
        let mut i = Img::new(w, h);
        for (k, p) in i.px.iter_mut().enumerate() {
            // An edge, so that a picture that moves away can be told from one that is covered.
            let (x, y) = (k % w, k / w);
            let v = if x < 3 || y < 3 || x >= w - 3 || y >= h - 3 { v + 0.12 } else { v };
            *p = [v, v, v, 1.0];
        }
        i
    };
    Some(match &item.what {
        What::Transition => fx::transition(&Fx::named(item.name), &flat(0.17), &flat(0.5), 0.45, 0.0, SEC),
        What::Generator(_) => {
            let mut i = item.comp(SEC)?.render(flat(0.1), SEC, None);
            for p in &mut i.px {
                let v = 0.12 + 0.45 * crate::comp::luma(*p);
                *p = [v, v, v, 1.0];
            }
            i
        }
        What::Title(_) => {
            // A bar for each line, where the text stands.
            let mut i = flat(0.1);
            let len = 4 * SEC;
            for n in &item.comp(len)?.nodes {
                let Op::Text(t) = &*n.op_at(len * 45 / 100) else { continue };
                let Some([x0, y0, x1, y1]) = crate::text::area(t, 16.0 / 9.0) else { continue };
                let lines: Vec<usize> = t.text.lines().map(|l| l.chars().count()).collect();
                let most = lines.iter().copied().max().unwrap_or(1).max(1) as f32;
                // Bigger than it is, to be seen at this size.
                let step = ((y1 - y0) / lines.len().max(1) as f32).max(0.13);
                let y0 = ((y0 + y1 - step * lines.len() as f32) / 2.0).min(0.94 - step * lines.len() as f32);
                let grown = ((x1 - x0) * 1.5).max(0.3) - (x1 - x0);
                let a = t.align as usize as f32 / 2.0;
                let (x0, x1, y1) = (x0 - grown * a, x1 + grown * (1.0 - a), y0 + step * lines.len() as f32);
                let mut bar = |x0: f32, y0: f32, x1: f32, y1: f32, v: f32| {
                    let px = |v: f32, n: usize| (v.clamp(0.0, 1.0) * n as f32) as usize;
                    for y in px(y0, h)..px(y1, h) {
                        for x in px(x0, w)..px(x1, w) {
                            i.px[y * w + x] = [v, v, v, 1.0];
                        }
                    }
                };
                if t.box_color[3] > 0.0 {
                    bar(x0 - 0.03, y0 - 0.03, x1 + 0.03, y1 + 0.03, 0.27);
                }
                for (k, l) in lines.iter().enumerate().filter(|l| *l.1 > 0) {
                    let (wide, y) = ((x1 - x0) * *l as f32 / most, y0 + step * (k as f32 + 0.5));
                    let x = x0 + (x1 - x0 - wide) * [0.0, 0.5, 1.0][t.align as usize];
                    let half = (step * if t.bold { 0.38 } else { 0.26 }).min(0.09);
                    bar(x, y - half, x + wide, y + half, if t.bold { 0.72 } else { 0.55 });
                }
            }
            i
        }
        _ => return None,
    })
}

#[derive(Default)]
pub struct Tab {
    /// The panel shows effects rather than the media pool.
    pub on: bool,
    search: String,
    node_search: String,
    /// Which of `TABS` is open, and the folded groups (section and category).
    pub tab: usize,
    folded: std::collections::HashSet<(&'static str, &'static str)>,
    /// Pictures for those that draw their own icon.
    icons: HashMap<usize, TextureHandle>,
    /// The tile under the pointer, since when, and its moving preview.
    live: Option<(usize, f64, TextureHandle)>,
    /// Double-clicked on the Color page: for the selected node, once the tiles are drawn.
    for_node: Option<usize>,
    #[cfg(test)]
    pub star: egui::Pos2,
}

impl Tab {
    #[cfg(test)]
    pub fn show(&mut self, search: &str) {
        self.search = search.into();
    }
}

fn image(i: &Img) -> ColorImage {
    ColorImage::from_rgba_premultiplied([i.w, i.h], &i.to_rgba())
}

/// A clip's transition for the inspector: the clip it's stored on, and whether it's at that clip's end.
pub type CutRef = (ClipRef, bool);

impl App {
    pub(super) fn effects_ui(&mut self, ui: &mut egui::Ui) {
        let wide = ui.available_width() > 560.0;
        let search = |ui: &mut egui::Ui, text: &mut String, w: f32| ui.add(egui::TextEdit::singleline(text).hint_text("Search").desired_width(w));
        super::widgets::strip(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            for (i, (name, _)) in TABS.iter().enumerate() {
                let on = i == self.effects.tab;
                let words = ui.painter().layout_no_wrap(name.to_string(), FontId::proportional(12.0), Color32::PLACEHOLDER);
                let (r, resp) = ui.allocate_exact_size(vec2(words.size().x + 18.0, ui.available_height()), Sense::click());
                resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, on, *name));
                let color = Color32::from_gray(if on { 245 } else if resp.hovered() { 215 } else { 155 });
                ui.painter().galley(r.center() - words.size() / 2.0, words, color);
                if on {
                    ui.painter().hline(r.x_range(), r.bottom() - 1.0, Stroke::new(2.0, ACCENT));
                }
                if resp.clicked() {
                    self.effects.tab = i;
                    self.effects.search.clear();
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.menu_button("•••", |ui| {
                    if ui.button("Fold All").clicked() {
                        self.effects.folded = library().iter().map(|i| (i.section, i.cat)).collect();
                    }
                    if ui.button("Unfold All").clicked() {
                        self.effects.folded.clear();
                    }
                });
                if wide {
                    ui.add_space(6.0);
                    search(ui, &mut self.effects.search, 150.0);
                }
            });
        });
        if !wide {
            ui.add_space(4.0);
            search(ui, &mut self.effects.search, f32::INFINITY);
        }
        let needle = self.effects.search.trim().to_lowercase();
        let (name, sections) = TABS[self.effects.tab.min(TABS.len() - 1)];
        let mut groups: Vec<((&'static str, &'static str), Vec<usize>)> = Vec::new();
        for s in SECTIONS {
            for (i, item) in library().iter().enumerate().filter(|(_, i)| i.section == s) {
                // A search looks everywhere.
                let shown = if needle.is_empty() { sections.contains(&s) && (name != FAVORITES || self.prefs.favorites.contains(&item.favorite())) } else { [item.name, item.cat, s].iter().any(|s| s.to_lowercase().contains(&needle)) };
                if shown {
                    match groups.iter_mut().find(|g| g.0 == (s, item.cat)) {
                        Some(g) => g.1.push(i),
                        None => groups.push(((s, item.cat), vec![i])),
                    }
                }
            }
        }
        if groups.is_empty() {
            let r = ui.available_rect_before_wrap();
            empty_state(ui, r, "", if needle.is_empty() { "Point at an effect and click its star to keep it here" } else { "No effect by that name" });
            return;
        }
        ui.add_space(2.0);
        egui::ScrollArea::vertical().id_salt(("effects", self.effects.tab)).auto_shrink(false).show(ui, |ui| {
            for (key, items) in groups {
                let heading = match key.0 {
                    "Video Transitions" => format!("{} Transitions", key.1),
                    "Titles" if !matches!(key.1, "Lower Thirds" | "Credits") => format!("{} Titles", key.1),
                    _ => key.1.to_string(),
                };
                self.effect_group(ui, key, &heading, &items, !needle.is_empty());
            }
        });
    }

    /// A heading that folds, a line under it, and its effects in as many columns as fit. `open`: folded or not.
    fn effect_group(&mut self, ui: &mut egui::Ui, key: (&'static str, &'static str), heading: &str, items: &[usize], open: bool) {
        let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::click());
        let folded = self.effects.folded.contains(&key) && !open;
        let color = Color32::from_gray(if resp.hovered() { 235 } else { 190 });
        let p = ui.painter();
        p.text(r.left_center(), Align2::LEFT_CENTER, heading, FontId::proportional(12.0), color);
        p.hline(r.x_range(), r.bottom() - 1.0, Stroke::new(1.0, Color32::from_gray(58)));
        let (c, up) = (r.right_center() - vec2(9.0, 0.0), if folded { -2.0 } else { 2.0 });
        p.add(egui::Shape::line(vec![c + vec2(-4.0, up), c - vec2(0.0, up), c + vec2(4.0, up)], Stroke::new(1.3, color)));
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, heading));
        if resp.clicked() && !self.effects.folded.remove(&key) {
            self.effects.folded.insert(key);
        }
        if folded {
            return ui.add_space(4.0);
        }
        ui.add_space(3.0);
        const GAP: f32 = 6.0;
        let columns = ((ui.available_width() + GAP) / (142.0 + GAP)).floor().max(1.0);
        let w = (ui.available_width() + GAP) / columns - GAP;
        for row in items.chunks(columns as usize) {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = GAP;
                row.iter().for_each(|&i| self.effect_tile(ui, i, w));
            });
        }
        ui.add_space(8.0);
    }

    /// An effect: its icon and name. Under the pointer, a moving picture of what it does.
    fn effect_tile(&mut self, ui: &mut egui::Ui, i: usize, w: f32) {
        const ICON: f32 = 42.0;
        let item: &'static Item = &library()[i];
        let (rect, resp) = ui.allocate_exact_size(vec2(w, 24.0), Sense::click_and_drag());
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, item.name));
        if !ui.is_rect_visible(rect) {
            return;
        }
        let now = ui.input(|i| i.time);
        let tab = &mut self.effects;
        if !tab.icons.contains_key(&i) && let Some(img) = Some(item).filter(|i| draws_itself(i)).and_then(small_picture) {
            tab.icons.insert(i, ui.ctx().load_texture(format!("fx-{i}"), image(&img), TextureOptions::LINEAR));
        }
        // Under the pointer it plays, over two seconds.
        if resp.hovered() && item.kind() == Kind::Video {
            let since = tab.live.as_ref().filter(|l| l.0 == i).map_or(now, |l| l.1);
            if let Some(img) = preview(item, ((now - since) / 2.0).fract() as f32) {
                tab.live = Some((i, since, ui.ctx().load_texture("fx-live", image(&img), TextureOptions::LINEAR)));
            }
            ui.ctx().request_repaint();
        } else if tab.live.as_ref().is_some_and(|l| l.0 == i) {
            tab.live = None;
        }
        let p = ui.painter();
        let hot = resp.hovered() || resp.dragged();
        round_fill(p, rect, 4.0, Color32::from_gray(if hot { 48 } else { 33 }));
        let icon = Rect::from_min_size(rect.min, vec2(ICON, rect.height()));
        let left = p.with_clip_rect(icon.intersect(ui.clip_rect()));
        round_fill(&left, rect, 4.0, Color32::from_gray(if hot { 60 } else { 46 }));
        match self.effects.icons.get(&i) {
            Some(t) => round_image(p, t, icon.shrink(1.0), 3.0),
            None => {
                super::icons::paint(&left, icon, item.name, Color32::from_gray(if hot { 235 } else { 165 }));
            }
        }
        p.vline(icon.right(), rect.y_range(), Stroke::new(1.0, Color32::from_gray(20)));
        round_stroke(p, rect, 4.0, if hot { Stroke::new(1.0, ACCENT) } else { Stroke::new(1.0, Color32::from_gray(20)) }, StrokeKind::Inside);
        let marked = self.prefs.favorites.contains(&item.favorite());
        let starred = marked || ui.rect_contains_pointer(rect);
        let room = Rect::from_min_max(rect.min, rect.max - vec2(if starred { 20.0 } else { 4.0 }, 0.0));
        p.with_clip_rect(room.intersect(ui.clip_rect())).text(pos2(icon.right() + 9.0, rect.center().y), Align2::LEFT_CENTER, item.name, FontId::proportional(11.5), Color32::from_gray(if hot { 240 } else { 185 }));
        // A star on every one that's marked, and on the one under the pointer to mark it.
        let mut mark = false;
        if starred {
            let at = rect.right_center() - vec2(11.0, 0.0);
            #[cfg(test)]
            (self.effects.star = at);
            let star = ui.interact(Rect::from_center_size(at, vec2(20.0, 20.0)), resp.id.with("star"), Sense::click()).on_hover_text(if marked { "Remove from Favorites" } else { "Add to Favorites" });
            super::widgets::paint_icon(p, "star", at, 6.0, if marked { Color32::from_rgb(240, 200, 90) } else { Color32::from_gray(if star.hovered() { 255 } else { 130 }) });
            mark = star.clicked();
        }
        if resp.double_clicked() {
            self.apply_effect(i);
        }
        resp.dnd_set_drag_payload(DragFx(i));
        let tip = match item.what {
            _ if self.page == super::Page::Color => "Double-click: on the selected node. Or drag it onto a node",
            What::Transition | What::SoundTransition => "Drag onto a cut or a clip's end. Double-click: the edit nearest the playhead",
            What::Filter(_) | What::Sound => "Drag onto a clip. Double-click: the selected clips, or the one at the playhead",
            What::Adjustment => "Drag above other clips: effects and grades on it change everything below. Double-click: at the playhead",
            What::Composition => "An empty clip to build on the Compose page. Drag onto a video track. Double-click: at the playhead, above everything there",
            _ => "Drag onto a video track. Double-click: at the playhead, above everything there",
        };
        if item.is_transition() {
            let std = if item.kind() == Kind::Video { &self.prefs.std_video } else { &self.prefs.std_audio };
            // A corner mark on the one Add Transition uses.
            if std == item.name {
                let c = icon.left_top() + vec2(3.0, 3.0);
                ui.painter().add(egui::Shape::convex_polygon(vec![c, c + vec2(8.0, 0.0), c + vec2(0.0, 8.0)], ACCENT, Stroke::NONE));
            }
        }
        resp.context_menu(|ui| {
            mark |= ui.button(if marked { "Remove from Favorites" } else { "Add to Favorites" }).clicked();
            if item.is_transition() && ui.button("Set as Standard Transition").on_hover_text(format!("What {} adds", self.keymap.label("add_transition"))).clicked() {
                *(if item.kind() == Kind::Video { &mut self.prefs.std_video } else { &mut self.prefs.std_audio }) = item.name.into();
            }
        });
        if mark && !self.prefs.favorites.remove(&item.favorite()) {
            self.prefs.favorites.insert(item.favorite());
        }
        let live = self.effects.live.as_ref().filter(|l| l.0 == i).map(|l| l.2.clone());
        resp.on_hover_ui(|ui| {
            ui.set_max_width(TILE.x * 2.0);
            if let Some(t) = live {
                let r = ui.allocate_exact_size(TILE * 2.0, Sense::hover()).0;
                round_image(ui.painter(), &t, r, 8.0);
            }
            ui.strong(item.name);
            ui.weak(tip);
        });
    }

    // ---- on colour nodes ------------------------------------------------------------------------

    /// The Color page's effects: all there are for a node, and below them those on the selected one.
    pub(super) fn node_effects_ui(&mut self, ui: &mut egui::Ui, g: &mut Grade) {
        super::widgets::title(ui, "Effects", |_| {});
        let h = ui.available_height();
        let sel = self.color_node;
        let n = g.node_mut(sel);
        // Small while there's nothing in it.
        let below = if n.fx.is_empty() { egui::Panel::bottom("no-node-effects").resizable(false).exact_size(88.0) } else { egui::Panel::bottom("node-effects").resizable(true).default_size(h * 0.55).size_range(80.0..=(h - 120.0).max(80.0)) };
        below.frame(super::widgets::bare()).show(ui, |ui| {
            ui.add_space(6.0);
            ui.label(RichText::new(format!("On node {:02}", sel + 1)).small().color(Color32::from_gray(150)));
            egui::ScrollArea::vertical().id_salt("node-effects").auto_shrink(false).show(ui, |ui| node_list(ui, &mut n.fx));
        });
        egui::CentralPanel::default().frame(super::widgets::bare()).show(ui, |ui| {
            ui.add(egui::TextEdit::singleline(&mut self.effects.node_search).hint_text("Search effects").desired_width(f32::INFINITY));
            ui.add_space(4.0);
            let needle = self.effects.node_search.trim().to_lowercase();
            let cats = node_effects();
            egui::ScrollArea::vertical().id_salt("effects").auto_shrink(false).show(ui, |ui| {
                let mut any = false;
                for (cat, items) in cats {
                    let shown: Vec<usize> = items.iter().copied().filter(|&i| [library()[i].name, cat, if matches!(library()[i].what, What::Filter(Op::ColorSpace(_))) { "CST" } else { "" }].iter().any(|s| s.to_lowercase().contains(&needle))).collect();
                    if shown.is_empty() {
                        continue;
                    }
                    any = true;
                    self.effect_group(ui, ("Effects", cat), cat, &shown, !needle.is_empty());
                }
                if !any {
                    ui.weak("No effect by that name");
                }
            });
        });
        if let Some(i) = self.effects.for_node.take() {
            self.add_node_effect(g, i);
        }
    }

    /// Put `library()`'s item `i` on the selected colour node.
    pub(super) fn add_node_effect(&mut self, g: &mut Grade, i: usize) {
        let item = &library()[i];
        let What::Filter(op) = &item.what else { return };
        let sel = self.color_node.min(g.more.len());
        g.node_mut(sel).fx.push(Effect { op: op.clone(), off: false });
        self.status = format!("{} added to node {:02}", item.name, sel + 1);
    }

    // ---- putting them on the timeline -----------------------------------------------------------

    /// Double-click in the Effects tab.
    pub fn apply_effect(&mut self, i: usize) {
        if self.page == super::Page::Color {
            self.effects.for_node = Some(i);
            return;
        }
        let item = &library()[i];
        let kind = item.kind();
        let at = self.fps().snap(self.timeline_mon.playhead);
        if item.is_clip() {
            self.place_generated(i, at, self.generated_len(), None);
        } else if item.is_transition() {
            match self.picked_edge(kind).or_else(|| self.nearest_edge(kind, at)) {
                Some(cut) => self.set_cut(cut, item.name),
                None => self.status = "Put a clip on the timeline first".into(),
            }
        } else {
            let mut refs: Vec<ClipRef> = self.selection.iter().flat_map(|&r| self.timeline.with_links(r)).filter(|r| r.kind == kind).collect();
            refs.sort_by_key(|r| (r.track, r.start));
            refs.dedup();
            if refs.is_empty() {
                let here = match kind {
                    Kind::Video => self.look_clip(),
                    Kind::Audio => (0..self.timeline.audio.len()).find_map(|t| self.timeline.at(kind, t, at)),
                };
                refs.extend(here.filter(|r| !self.timeline.tracks(r.kind)[r.track].locked));
            }
            self.add_effect(&refs, i);
        }
    }

    /// An effect let go over the timeline: on `clip` (if there was one) of an unlocked track, near time `t`.
    pub fn drop_effect(&mut self, i: usize, clip: Option<ClipRef>, track: Option<(Kind, usize)>, t: i64) {
        let item = &library()[i];
        if item.is_clip() {
            let on = track.filter(|t| t.0 == Kind::Video).map(|t| t.1);
            return self.place_generated(i, t, self.generated_len(), on);
        }
        // Dropped on the other half of a linked pair, it goes to the half it's for.
        let Some(r) = clip.and_then(|c| self.timeline.linked(c).into_iter().find(|r| r.kind == item.kind())) else {
            self.status = format!("Drop {} on {} clip", item.name, if item.kind() == Kind::Video { "a video" } else { "an audio" });
            return;
        };
        if item.is_transition() {
            let Some(c) = self.timeline.get(r) else { return };
            let end = t - c.start > c.end() - t;
            self.set_cut(self.edge(r, end), item.name);
        } else {
            // On one of the selected clips, it's for all of them.
            let refs: Vec<ClipRef> = std::iter::once(r).chain(self.selected_with(r)).collect();
            self.add_effect(&refs, i);
        }
    }

    /// Where a transition at an end of a clip is kept: at a cut, on the clip that comes in.
    pub fn edge(&self, r: ClipRef, end: bool) -> CutRef {
        let next = self.timeline.get(r).filter(|_| end).map(|c| ClipRef { start: c.end(), ..r }).filter(|n| self.timeline.get(*n).is_some());
        next.map_or((r, end), |n| (n, false))
    }

    /// The picked edit (`App::edit_point`), or the same edge of the clip of this kind that's linked to its clip.
    fn picked_edge(&self, kind: Kind) -> Option<CutRef> {
        let ((r, end), _) = self.edit_point()?;
        self.timeline.with_links(r).into_iter().find(|x| x.kind == kind).map(|x| self.edge(x, end))
    }

    /// The clip edge nearest `t` on unlocked tracks, subtitles aside; with clips selected, one of theirs.
    pub fn nearest_edge(&self, kind: Kind, t: i64) -> Option<CutRef> {
        let selected: Vec<ClipRef> = self.selection.iter().flat_map(|&r| self.timeline.with_links(r)).filter(|r| r.kind == kind).collect();
        let tracks = self.timeline.tracks(kind).iter().enumerate().filter(|(_, tr)| !tr.locked);
        let clips = tracks.flat_map(|(i, tr)| tr.clips.iter().map(move |c| (ClipRef { kind, track: i, start: c.start }, c)));
        let edges = clips.filter(|(r, c)| if selected.is_empty() { !c.caption } else { selected.contains(r) }).flat_map(|(r, c)| [((c.start - t).abs(), r, false), ((c.end() - t).abs(), r, true)]);
        edges.min_by_key(|e| e.0).map(|(_, r, end)| self.edge(r, end))
    }

    /// Put a transition at a clip's edge, or change the one there to another kind.
    pub fn set_cut(&mut self, cut: CutRef, name: &str) {
        let before = self.timeline.clone();
        self.put_cut(cut, name);
        self.commit(before);
        self.selection.clear();
        self.cut_sel = Some(cut);
        self.status = format!("{name} added");
    }

    fn put_cut(&mut self, (r, end): CutRef, name: &str) {
        // An even number of frames, so a cut in the middle sits on one.
        let fps = self.fps();
        let len = 2 * fps.time_of((fps.frame_of((self.prefs.trans_secs as f64 * SEC as f64) as i64) / 2).max(1));
        // At a cut the clip before may hold one from when it stood alone.
        if !end && let Some(prev) = self.timeline.tracks_mut(r.kind)[r.track].clips.iter_mut().find(|c| c.end() == r.start) {
            prev.trans_out = None;
        }
        let Some(c) = self.timeline.get_mut(r) else { return };
        let slot = if end { &mut c.trans_out } else { &mut c.trans_in };
        let (len, align, ease) = slot.as_ref().map_or((len, 0, Default::default()), |t| (t.len, t.align, t.fx.ease));
        *slot = Some(Trans { fx: Fx { ease, ..Fx::named(name) }, len, align });
    }

    /// The standard transition at both ends of the selected clips, or at the edit nearest the playhead: on the
    /// picture, the sound, or both.
    pub fn add_transition(&mut self, kinds: &[Kind]) {
        let mut cuts: Vec<CutRef> = Vec::new();
        for r in self.selection.iter().flat_map(|&r| self.timeline.with_links(r)) {
            for cut in [self.edge(r, false), self.edge(r, true)] {
                if kinds.contains(&r.kind) && !self.timeline.tracks(r.kind)[r.track].locked && !cuts.contains(&cut) {
                    cuts.push(cut);
                }
            }
        }
        let picked = !self.selection.is_empty();
        if !picked {
            let at = self.fps().snap(self.timeline_mon.playhead);
            let Some(v) = kinds.iter().find_map(|&k| self.picked_edge(k)).or_else(|| kinds.iter().find_map(|&k| self.nearest_edge(k, at))) else {
                return self.status = "Put a clip on the timeline first".into();
            };
            let refs = self.timeline.with_links(v.0).into_iter().filter(|r| kinds.contains(&r.kind));
            cuts = refs.map(|r| self.edge(r, v.1)).collect();
            self.cut_sel = Some(v);
        }
        if cuts.is_empty() {
            return self.status = "No unlocked clip to put a transition on".into();
        }
        let before = self.timeline.clone();
        for &cut in &cuts {
            let (name, group) = if cut.0.kind == Kind::Video { (&self.prefs.std_video, Group::Transition) } else { (&self.prefs.std_audio, Group::AudioTransition) };
            // The settings file may name one this version doesn't have.
            let spec = SPECS.iter().filter(|s| s.group == group).find(|s| s.name == name);
            self.put_cut(cut, spec.map_or(if group == Group::Transition { "Cross Dissolve" } else { "Equal Power Fade" }, |s| s.name));
        }
        self.commit(before);
        self.status = if cuts.len() == 1 { "Transition added".into() } else { format!("{} transitions added", cuts.len()) };
    }

    pub(super) fn add_effect(&mut self, refs: &[ClipRef], i: usize) {
        let item = &library()[i];
        if refs.is_empty() {
            return self.status = format!("Select {} clip first", if item.kind() == Kind::Video { "a video" } else { "an audio" });
        }
        let refs: Vec<ClipRef> = refs.iter().copied().filter(|&r| self.timeline.get(r).is_some_and(|c| !c.caption)).collect();
        if refs.is_empty() {
            return self.status = "Subtitles take no effects; their look is in the Inspector".into();
        }
        let before = self.timeline.clone();
        for &r in &refs {
            let mut comp = self.comp_of(r);
            let Some(c) = self.timeline.get_mut(r) else { continue };
            match &item.what {
                What::Filter(op) => {
                    comp.add_effect(op.clone());
                    c.comp = Some(Arc::new(comp));
                }
                What::Sound => Arc::make_mut(c.sound_fx.get_or_insert_default()).push(Fx::named(item.name)),
                _ => {}
            }
        }
        self.commit(before);
        self.selection = refs;
        self.cut_sel = None;
        self.status = format!("{} added; its settings are in the Inspector", item.name);
    }

    /// The pool's hidden item behind titles and generators, added when first needed.
    pub(super) fn generator_media(&mut self) -> usize {
        self.media.iter().position(|m| is_generator(&m.path)).unwrap_or_else(|| {
            self.media.push(Media { path: GENERATOR.into(), name: "Generated".into(), bin: 0, info: generator_info(), meta: Meta::default(), thumb: None, thumb_px: None, offline: false });
            self.media.len() - 1
        })
    }

    /// Put a title, generator or adjustment clip of this length at `at`: on `track`, else on the lowest one above every clip there.
    pub fn place_generated(&mut self, i: usize, at: i64, len: i64, track: Option<usize>) {
        let item = &library()[i];
        // Subtitles stay on top of it.
        let tracks = &self.timeline.video[..self.timeline.under_subtitles(Kind::Video)];
        let free = || self.timeline.free_track(Kind::Video, at, at + len);
        let Some(v) = track.filter(|&i| tracks.get(i).is_some_and(|t| !t.locked)).or_else(free) else {
            return self.status = "There's no free video track for it".into();
        };
        let before = self.timeline.clone();
        if v == tracks.len() {
            self.timeline.add_track(Kind::Video);
        }
        let media = self.generator_media();
        let clip = Clip { media, start: at, src_out: len, name: item.name.into(), adjust: matches!(item.what, What::Adjustment), comp: item.comp(len).map(Arc::new), ..Clip::default() };
        self.timeline.solo.0 = false;
        self.selection = vec![self.timeline.place(Kind::Video, v, clip)];
        self.timeline.relink_cut(at, at + len);
        self.cut_sel = None;
        self.commit(before);
        self.status = format!("{} added on V{}", item.name, v + 1);
    }

    pub fn generated_len(&self) -> i64 {
        let fps = self.fps();
        fps.snap(generator_info().clip_len()).max(fps.time_of(1))
    }

    /// Remove the selected transition. False if none is.
    pub fn delete_cut(&mut self) -> bool {
        let Some((r, end)) = self.cut_sel.take().filter(|_| self.selection.is_empty()) else { return false };
        let before = self.timeline.clone();
        if let Some(c) = self.timeline.get_mut(r) {
            if end { c.trans_out = None } else { c.trans_in = None }
        }
        self.commit(before);
        true
    }

    // ---- inspector ------------------------------------------------------------------------------

    /// The selected transition's settings. False if none is selected.
    pub(super) fn cut_inspector(&mut self, ui: &mut egui::Ui) -> bool {
        let Some((r, end)) = self.cut_sel.filter(|_| self.selection.is_empty()) else { return false };
        let Some(old) = self.timeline.get(r).and_then(|c| if end { c.trans_out.clone() } else { c.trans_in.clone() }) else {
            self.cut_sel = None;
            return false;
        };
        let (mut t, fps) = (old.clone(), self.fps());
        ui.label(RichText::new("Transition").size(14.0));
        ui.add_space(4.0);
        let group = if r.kind == Kind::Video { Group::Transition } else { Group::AudioTransition };
        egui::ComboBox::from_id_salt("transition").selected_text(&t.fx.name).width(200.0).height(420.0).show_ui(ui, |ui| {
            for s in SPECS.iter().filter(|s| s.group == group) {
                if ui.selectable_label(t.fx.name == s.name, s.name).clicked() && t.fx.name != s.name {
                    t.fx = Fx { ease: t.fx.ease, ..Fx::new(s) };
                }
            }
        });
        let mut secs = (t.len as f64 / SEC as f64) as f32;
        dial(ui, "Length (s)", &mut secs, 0.05..=10.0, false, self.prefs.trans_secs);
        if (secs as f64 - t.len as f64 / SEC as f64).abs() > 1e-4 {
            t.len = 2 * fps.time_of((fps.frame_of((secs as f64 * SEC as f64) as i64) / 2).max(1));
        }
        ui.weak(format!("{} frames", fps.frame_of(t.len)));
        // Where a clip ends at the cut too.
        if !end && self.timeline.tracks(r.kind)[r.track].clips.iter().any(|c| c.end() == r.start) {
            ui.horizontal(|ui| {
                ui.label("Alignment");
                for (align, text, tip) in [(-1, "End", "Ends on the edit"), (0, "Center", "Centred on the edit"), (1, "Start", "Starts on the edit")] {
                    ui.selectable_value(&mut t.align, align, text).on_hover_text(tip);
                }
            });
        }
        if r.kind == Kind::Video {
            ui.horizontal(|ui| {
                ui.label("Ease");
                for (ease, text, tip) in fx::Ease::ALL {
                    ui.selectable_value(&mut t.fx.ease, ease, text).on_hover_text(tip);
                }
            });
        }
        fx_settings(ui, &mut t.fx);
        if t.fx.name == "Smooth Cut" {
            ui.add(egui::Label::new(RichText::new("Hides a jump cut in one shot, such as an interview: each frame before the cut turns into the one after it. Best kept to 2-6 frames, with a background that stays still.").weak().small()).wrap());
        }
        if t.fx.spec().is_some_and(fx::travels) {
            super::compose::shutter_ui(ui, &mut t.fx.shutter, fps);
        }
        ui.add_space(6.0);
        let mut remove = false;
        ui.horizontal(|ui| {
            if ui.button("Reset").clicked() {
                t.fx = Fx::named(&t.fx.name);
            }
            remove = ui.button("Remove").clicked();
        });
        ui.add_space(6.0);
        ui.add(egui::Label::new(RichText::new("Where a clip has no spare footage past its cut, its last or first frame holds.").weak().small()).wrap());
        if t != old {
            self.look_before.get_or_insert_with(|| self.timeline.clone()); // one undo step per drag
            if let Some(c) = self.timeline.get_mut(r) {
                *(if end { &mut c.trans_out } else { &mut c.trans_in }) = Some(t);
            }
        }
        if remove {
            self.delete_cut();
        }
        true
    }

    /// A title's or generator's own settings, then the effects on a video clip.
    pub(super) fn effects_inspector(&mut self, ui: &mut egui::Ui, r: ClipRef) {
        let comp = self.comp_of(r);
        let chain = comp.chain();
        let drawn: Vec<u32> = comp.nodes.iter().filter(|n| n.op.is_source() && n.op != Op::MediaIn).map(|n| n.id).collect();
        for (i, &id) in drawn.iter().rev().enumerate() {
            let name = comp.node(id).map_or_else(String::new, |n| match &n.op {
                Op::Text(t) => format!("Text: {}", t.text.lines().next().unwrap_or("").chars().take(24).collect::<String>()),
                op => op.label().into(),
            });
            egui::CollapsingHeader::new(name).id_salt(("drawn", id)).default_open(i == 0).show(ui, |ui| ui.push_id(id, |ui| self.inspect_node(ui, r, self.comp_of(r), id)));
        }
        let steps: Vec<u32> = chain.into_iter().filter(|&id| comp.node(id).is_some_and(|n| n.op.inputs().first() == Some(&"Input") && !matches!(n.op, Op::MediaOut | Op::Inspector(_)))).collect();
        egui::CollapsingHeader::new(format!("Effects ({})", steps.len())).id_salt("effects").default_open(true).show(ui, |ui| {
            if steps.is_empty() {
                ui.weak("Drag an effect from the Effects tab onto the clip, or double-click one.");
            }
            let mut act = None;
            for (i, &id) in steps.iter().enumerate() {
                let Some(node) = comp.node(id) else { continue };
                ui.horizontal(|ui| {
                    let mut on = !node.off;
                    if ui.checkbox(&mut on, "").on_hover_text("On or off").changed() {
                        act = Some((id, "toggle"));
                    }
                    ui.label(RichText::new(node.op.label()).strong());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| step_buttons(ui, i, steps.len()).map(|a| act = Some((id, a))));
                });
                egui::CollapsingHeader::new(RichText::new("Settings").small()).id_salt(("fx", id)).default_open(true).show(ui, |ui| ui.push_id(id, |ui| self.inspect_node(ui, r, self.comp_of(r), id)));
                ui.separator();
            }
            if let Some((id, a)) = act {
                let mut c = self.comp_of(r);
                let i = steps.iter().position(|&s| s == id).unwrap_or(0);
                match a {
                    "toggle" => c.node_mut(id).into_iter().for_each(|n| n.off = !n.off),
                    "remove" => c.remove(id),
                    "up" => c.swap_steps(steps[i - 1], id),
                    _ => c.swap_steps(id, steps[i + 1]),
                }
                self.set_comp(r, c);
            }
        });
    }

    /// The sound effects on an audio clip.
    pub(super) fn sound_inspector(&mut self, ui: &mut egui::Ui, r: ClipRef) {
        let Some(old) = self.timeline.get(r).map(|c| c.sound_fx.as_deref().cloned().unwrap_or_default()) else { return };
        let mut list = old.clone();
        egui::CollapsingHeader::new(format!("Audio Effects ({})", list.len())).id_salt("sound-effects").default_open(true).show(ui, |ui| {
            if list.is_empty() {
                ui.weak("Drag an audio effect from the Effects tab onto the clip, or double-click one.");
            }
            sound_list(ui, &mut list);
        });
        if list != old {
            self.look_before.get_or_insert_with(|| self.timeline.clone());
            if let Some(c) = self.timeline.get_mut(r) {
                c.sound_fx = (!list.is_empty()).then(|| Arc::new(list));
            }
        }
    }
}

/// The effects a colour node can have, by folder: those that leave the picture whole (its key does the cutting).
fn node_effects() -> &'static [(&'static str, Vec<usize>)] {
    static ALL: LazyLock<Vec<(&'static str, Vec<usize>)>> = LazyLock::new(|| {
        let mut out: Vec<(&str, Vec<usize>)> = ["Color", "Light", "Looks", "Texture", "Blur"].map(|c| (c, Vec::new())).into();
        for (i, item) in library().iter().enumerate() {
            let What::Filter(op) = &item.what else { continue };
            let mut c = Comp::new();
            c.add_effect(op.clone());
            if !c.is_opaque() {
                continue;
            }
            match out.iter_mut().find(|o| o.0 == item.cat) {
                // First what no node can do without it.
                Some(o) if matches!(op, Op::ColorSpace(_)) => o.1.insert(0, i),
                Some(o) => o.1.push(i),
                None => out.push((item.cat, vec![i])),
            }
        }
        out
    });
    &ALL
}

/// A colour node's effects.
fn node_list(ui: &mut egui::Ui, list: &mut Vec<Effect>) {
    if list.is_empty() {
        ui.weak("Double-click an effect above, or drag it onto a node.");
    }
    effect_list(ui, list, |f| (&mut f.off, f.op.label()), |ui, f| {
        match &mut f.op {
            Op::ColorSpace(c) => super::color::cst_ui(ui, c),
            Op::Fx(f) => super::compose::fx_colors(ui, f),
            _ => {}
        }
        let defaults = f.op.default_values();
        for p in f.op.params() {
            let default = defaults.iter().find(|d| d.0 == p.name).map_or(*p.value, |d| d.1);
            dial(ui, p.name, p.value, p.range, false, default);
        }
    });
}

/// Sound effects.
pub(super) fn sound_list(ui: &mut egui::Ui, list: &mut Vec<Fx>) {
    effect_list(ui, list, |f| (&mut f.off, &f.name), fx_settings);
}

/// Effects in the order they run: switch, move, remove and set each. `head`: its switch and name.
fn effect_list<T>(ui: &mut egui::Ui, list: &mut Vec<T>, head: fn(&mut T) -> (&mut bool, &str), settings: fn(&mut egui::Ui, &mut T)) {
    let (mut act, n) = (None, list.len());
    for (i, f) in list.iter_mut().enumerate() {
        ui.push_id(i, |ui| {
            ui.horizontal(|ui| {
                let (off, name) = head(f);
                let mut on = !*off;
                ui.checkbox(&mut on, "").on_hover_text("On or off");
                *off = !on;
                ui.label(RichText::new(name).strong());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| step_buttons(ui, i, n).map(|a| act = Some((i, a))));
            });
            settings(ui, f);
            ui.separator();
        });
    }
    match act {
        Some((i, "remove")) => {
            list.remove(i);
        }
        Some((i, "up")) => list.swap(i - 1, i),
        Some((i, _)) => list.swap(i, i + 1),
        None => {}
    }
}

/// Remove, down and up buttons for step `i` of `n` (laid out right to left).
fn step_buttons(ui: &mut egui::Ui, i: usize, n: usize) -> Option<&'static str> {
    let mut act = None;
    if ui.small_button("Remove").clicked() {
        act = Some("remove");
    }
    if ui.add_enabled(i + 1 < n, egui::Button::new("Down").small()).clicked() {
        act = Some("down");
    }
    if ui.add_enabled(i > 0, egui::Button::new("Up").small()).clicked() {
        act = Some("up");
    }
    act
}

/// Colours and sliders of an effect that isn't a node (no keyframes).
fn fx_settings(ui: &mut egui::Ui, f: &mut Fx) {
    super::compose::fx_colors(ui, f);
    let Some(s) = f.spec() else { return };
    f.v.extend(s.params.iter().skip(f.v.len()).map(|p| p.3));
    for (v, (name, lo, hi, default)) in f.v.iter_mut().zip(s.params) {
        if *name == "Direction" {
            ui.horizontal(|ui| {
                ui.label("Direction");
                for (k, d) in ["Left", "Right", "Up", "Down"].iter().enumerate() {
                    ui.selectable_value(v, k as f32, *d);
                }
            });
        } else if *name == "Mode" {
            ui.horizontal(|ui| {
                ui.label("Mode");
                for (k, text, tip) in [(0.0, "Faster", "Looks for the movement on smaller pictures"), (1.0, "Better", "Follows fine detail; takes longer")] {
                    ui.selectable_value(v, k, text).on_hover_text(tip);
                }
            });
        } else {
            dial(ui, name, v, *lo..=*hi, *hi > 1000.0 && *lo > 0.0, *default);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn everything_in_the_library_has_a_preview_that_shows_something() {
        assert!(library().len() > 180, "{}", library().len());
        assert!(library().iter().all(|i| SECTIONS.contains(&i.section)));
        for item in library().iter().filter(|i| i.kind() == Kind::Video) {
            let mid = preview(item, 0.45).unwrap();
            assert!(mid.px.iter().flatten().all(|v| v.is_finite()), "{}", item.name);
            // Not one flat colour (bar the ones that are just that).
            let flat = mid.px.iter().all(|p| *p == mid.px[0]);
            assert!(!flat || ["Solid Color", "Dip to Color", "Strobe"].contains(&item.name), "{} shows nothing", item.name);
        }
    }

    /// Titles are drawn inside the picture in the middle of their clip.
    #[test]
    fn titles_show_their_text() {
        for item in library().iter().filter(|i| i.section == "Titles") {
            let img = item.comp(5 * SEC).unwrap().render(Img::new(480, 270), 5 * SEC / 2, None);
            let ink = img.px.iter().filter(|p| p[3] > 0.5).count();
            assert!(ink > 100, "{}: {ink}", item.name);
        }
    }

    /// `cargo test effect_sheet -- --ignored --nocapture`: every preview on one picture (%TEMP%\rustcut-test\effects.png,
    /// needs FFmpeg), and the time each takes on a 1080p frame.
    #[test]
    #[ignore]
    fn effect_sheet() {
        let items: Vec<&Item> = library().iter().filter(|i| i.kind() == Kind::Video).collect();
        let (w, h, cols) = (TILE.x as usize, TILE.y as usize, 14);
        let mut sheet = Img::new((w + 4) * cols, (h + 4) * items.len().div_ceil(cols));
        for (i, item) in items.iter().enumerate() {
            let img = preview(item, 0.4).unwrap();
            let (x, y) = (i % cols * (w + 4), i / cols * (h + 4));
            (0..h).for_each(|r| sheet.px[(y + r) * ((w + 4) * cols) + x..][..w].copy_from_slice(&img.px[r * w..][..w]));
        }
        let dir = std::env::temp_dir().join("rustcut-test");
        std::fs::write(dir.join("effects.raw"), sheet.to_rgba()).unwrap();
        let size = format!("{}x{}", sheet.w, sheet.h);
        let args = ["-y", "-v", "error", "-f", "rawvideo", "-pix_fmt", "rgba", "-s", &size, "-i", "effects.raw", "effects.png"];
        println!("ffmpeg: {:?}", std::process::Command::new("ffmpeg").args(args).current_dir(&dir).status());
        let big = scene(false).fit(1920, 1080);
        let mut times: Vec<(u128, &str)> = (items.iter())
            .map(|item| {
                let t = std::time::Instant::now();
                match &item.what {
                    What::Transition => drop(fx::transition(&Fx::named(item.name), &big, &big, 0.4, 1.0 / 60.0, SEC)),
                    What::Filter(op) => {
                        let mut c = Comp::new();
                        c.add_effect(op.clone());
                        c.render(big.clone(), SEC, None);
                    }
                    _ => drop(item.comp(5 * SEC).map(|c| c.render(Img::new(1920, 1080), 2 * SEC, None))),
                }
                (t.elapsed().as_millis(), item.name)
            })
            .collect();
        times.sort_by(|a, b| b.cmp(a));
        println!("{times:?}");

        // A lower third over a clip, frame by frame as playback asks for them.
        let path = dir.join("sheet.mp4");
        crate::export::tests::make_clip(&path, 2);
        let mut reels = crate::player::Reels::new(crate::mf::Gpu::new().ok(), 1920);
        let seg = |path, comp| crate::player::Seg { path: Some(path), src_out: 2 * SEC, comp, ..Default::default() };
        let title = library().iter().find(|i| i.name == "Lower Third").and_then(|i| i.comp(2 * SEC)).map(Arc::new);
        let layers = [seg(path, None), seg(GENERATOR.into(), title)].map(|seg| crate::player::Layer { seg, ..Default::default() }).into();
        let stack = crate::player::Stack { size: (1920, 1080), fps: crate::monitor::Fps(30, 1), phase: 0, layers };
        let t = std::time::Instant::now();
        (0..30).for_each(|n| drop(stack.render(&mut reels, n * SEC / 30, 1920, 1080).unwrap()));
        println!("[(lower third over 1080p: {} ms a frame", t.elapsed().as_millis() / 30);
    }
}
