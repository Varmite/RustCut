//! The Compose page, transitions, titles and keyframes through the real interface (no window, no input devices).

use eframe::egui::{self, Key, Modifiers, Pos2, vec2};

use super::Rig;
use crate::app::{Page, Then};
use crate::comp::{Comp, Op};
use crate::timeline::{ClipRef, Kind, SEC};

const CLIP: ClipRef = ClipRef { kind: Kind::Video, track: 0, start: 0 };

/// The app on `page` with one 2 s clip on the timeline and its picture showing.
fn rig(name: &str, page: Page) -> Rig {
    let dir = std::env::temp_dir().join("rustcut-test");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{name}.mp4"));
    crate::export::tests::make_clip(&path, 2);
    let mut r = Rig::new(&dir.join(format!("{name}-library")));
    r.app.import(vec![path], Then::Append);
    r.app.page = page;
    wait(&mut r, |r| r.app.timeline_mon.frame.is_some());
    r.app.page = page;
    r.step(vec![]);
    r.step(vec![]);
    r
}

fn wait(r: &mut Rig, done: impl Fn(&Rig) -> bool) {
    let t0 = std::time::Instant::now();
    while !done(r) {
        assert!(t0.elapsed().as_secs() < 30, "waited too long: {}", r.app.status);
        r.step(vec![]);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

fn press(r: &mut Rig, modifiers: Modifiers, key: Key) {
    r.step(vec![egui::Event::ModifiersChanged(modifiers), egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }]);
    r.step(vec![egui::Event::ModifiersChanged(Modifiers::NONE)]);
}

/// Ctrl+C, Ctrl+X and Ctrl+V as Windows sends them.
fn clipboard(r: &mut Rig, event: egui::Event) {
    r.step(vec![egui::Event::ModifiersChanged(Modifiers::COMMAND), event]);
    r.step(vec![egui::Event::ModifiersChanged(Modifiers::NONE)]);
}

fn click(r: &mut Rig, at: Pos2) {
    r.drag(at, at);
}

/// A node's tile: its name is in the inspector too, further right.
fn node(r: &mut Rig, name: &str) -> Pos2 {
    r.find_all(name).into_iter().min_by(|a, b| a.x.total_cmp(&b.x)).unwrap_or_else(|| panic!("no node {name}"))
}

fn comp(r: &Rig) -> Comp {
    r.app.comp_of(CLIP)
}

fn id(c: &Comp, name: &str) -> u32 {
    c.nodes.iter().find(|n| n.name == name).unwrap_or_else(|| panic!("no node {name}")).id
}

/// A shape added with Media In selected masks it, and so does one whose wire is let go on it.
#[test]
fn media_in_is_masked_from_the_node_editor() {
    let mut r = rig("compose-media-mask", Page::Compose);
    let polygon = || Op::catalog().into_iter().find(|(_, op)| op.label() == "Polygon").unwrap().1;
    let mut c = comp(&r);
    let media = id(&c, "MediaIn");
    let shape = crate::app::compose::add_node(&mut c, polygon(), Some(media), [0.0; 2]);
    assert_eq!(c.node(media).unwrap().inputs, [Some(shape)]);
    c.node_mut(media).unwrap().inputs[0] = None;
    c.node_mut(shape).unwrap().pos = [48.0, 216.0];
    r.app.set_comp(CLIP, c);
    r.step(vec![]);
    r.step(vec![]);
    let (from, to) = (node(&mut r, "Polygon1"), node(&mut r, "MediaIn"));
    r.drag(from + vec2(72.0, 0.0), to);
    assert_eq!(comp(&r).node(media).unwrap().inputs, [Some(shape)], "{}", r.app.status);
    let saved = serde_json::to_string(&r.app.to_project()).unwrap();
    let back: crate::project::Project = serde_json::from_str(&saved).unwrap();
    assert_eq!(back.timeline.video[0].clips[0].comp, r.app.timeline.video[0].clips[0].comp);
}

/// Delete goes to what was pressed last: a key in the panels, else the node. The last key leaves its value.
#[test]
fn delete_takes_the_key_or_the_node() {
    let mut r = rig("compose-delete", Page::Compose);
    let mut c = Comp::new();
    let blur = c.add_effect(Op::Blur { size: [10.0; 2], lock: true });
    c.node_mut(blur).unwrap().anim.entry("Size".into()).or_default().set(SEC, 40.0);
    r.app.set_comp(CLIP, c);
    (r.app.comp_sel, r.app.show_keys) = (Some(blur), true);
    r.step(vec![]);
    r.step(vec![]);
    let row = r.find_all("Size").into_iter().min_by(|a, b| a.x.total_cmp(&b.x)).unwrap();
    click(&mut r, row);
    r.app.key_sel = vec![(blur, vec!["Size".into()], SEC)];
    press(&mut r, Modifiers::NONE, Key::Delete);
    let c = comp(&r);
    assert!(c.node(blur).is_some_and(|n| n.anim.is_empty() && n.op == Op::Blur { size: [40.0, 10.0], lock: true }), "{:?}", c.nodes);
    let tile = node(&mut r, "Blur1");
    click(&mut r, tile);
    press(&mut r, Modifiers::NONE, Key::Delete);
    assert!(comp(&r).node(blur).is_none());
}

/// A render started on the Color page is the timeline, not the page's highlight or bypass.
#[test]
fn renders_leave_out_the_color_pages_viewing_aids() {
    let mut r = rig("compose-output", Page::Color);
    r.app.set_grade(CLIP, crate::grade::Grade { saturation: 0.2, ..Default::default() });
    r.step(vec![]);
    let plain = r.app.output_program();
    assert_eq!(plain, r.app.timeline_program());
    for aid in [|a: &mut crate::app::App, on| a.color_highlight = on, |a: &mut crate::app::App, on| a.grade_bypass = on] {
        aid(&mut r.app, true);
        assert!(r.app.timeline_program() != plain && r.app.output_program() == plain);
        aid(&mut r.app, false);
    }
}

/// New nodes are wired to the selected one, and an output let go on another output makes a Merge; one undo step each.
#[test]
fn added_nodes_wire_themselves_up() {
    let mut r = rig("compose-wire", Page::Compose);
    let inputs = |c: &Comp, name: &str| c.node(id(c, name)).unwrap().inputs.clone();
    let media = node(&mut r, "MediaIn");
    click(&mut r, media);
    let undo = r.app.undo.len();
    let add = |r: &mut Rig, what: &str| {
        let op = Op::catalog().into_iter().find(|(_, op)| op.label() == what).unwrap().1;
        let mut c = comp(r);
        let new = crate::app::compose::add_node(&mut c, op, r.app.comp_sel, [0.0; 2]);
        r.app.comp_sel = Some(new);
        r.app.set_comp(CLIP, c);
        r.step(vec![]);
    };
    add(&mut r, "Text");
    let c = comp(&r);
    assert_eq!(inputs(&c, "Merge1"), [Some(id(&c, "MediaIn")), Some(id(&c, "Text1")), None]);
    assert_eq!(inputs(&c, "MediaOut"), [Some(id(&c, "Merge1"))]);
    assert_eq!((r.app.undo.len(), r.app.comp_sel), (undo + 1, Some(id(&c, "Text1"))));
    // Media Out stands for what feeds it; a mask goes to the free mask input, a second one stays loose.
    r.app.comp_sel = Some(id(&c, "MediaOut"));
    add(&mut r, "Glow");
    add(&mut r, "Ellipse");
    r.app.comp_sel = Some(id(&comp(&r), "Glow1"));
    add(&mut r, "Rectangle");
    let c = comp(&r);
    assert_eq!(inputs(&c, "Glow1"), [Some(id(&c, "Merge1")), Some(id(&c, "Ellipse1"))]);
    assert_eq!(inputs(&c, "MediaOut"), [Some(id(&c, "Glow1"))]);
    assert!(!c.nodes.iter().any(|n| n.inputs.contains(&Some(id(&c, "Rectangle1")))));
    for a in &c.nodes {
        assert!(c.nodes.iter().all(|b| a.id == b.id || (a.pos[0] - b.pos[0]).abs() >= 144.0 || (a.pos[1] - b.pos[1]).abs() >= 24.0), "{} lies on another node", a.name);
    }
    // The Edit page's own step stays last.
    let mut own = c.clone();
    let last = own.inspector();
    let blur = Op::catalog().into_iter().find(|(_, op)| op.label() == "Blur").unwrap().1;
    for (op, sel) in [(blur, id(&own, "MediaOut")), (Op::Text(Default::default()), last)] {
        crate::app::compose::add_node(&mut own, op, Some(sel), [0.0; 2]);
    }
    let name = |i: Option<u32>| i.and_then(|i| own.node(i)).map(|n| n.name.as_str());
    let merge = own.node(last).unwrap().inputs[0];
    assert_eq!((own.node(id(&own, "MediaOut")).unwrap().inputs[0], name(merge)), (Some(last), Some("Merge2")));
    assert_eq!(name(own.node(merge.unwrap()).unwrap().inputs[0]), Some("Blur1"));
    // By hand: a loose Background's output onto Text's output.
    let mut c = comp(&r);
    c.add(Op::Background { color: [1.0; 4] }, [600.0, 240.0]);
    r.app.set_comp(CLIP, c);
    r.step(vec![]);
    let half = vec2(72.0, 0.0);
    let (a, b) = (node(&mut r, "Background1") + half, node(&mut r, "Text1") + half);
    r.drag(a, b);
    let c = comp(&r);
    assert_eq!(inputs(&c, "Merge2"), [Some(id(&c, "Text1")), Some(id(&c, "Background1")), None]);
    assert_eq!(inputs(&c, "Merge1")[1], Some(id(&c, "Merge2")));
}

/// Bypass, rename, copy, cut and paste nodes with the keyboard, one undo step each, also into another clip.
#[test]
fn node_keys_work() {
    let mut r = rig("compose-keys", Page::Compose);
    let mut c = Comp::new();
    let blur = c.add_effect(Op::Blur { size: [10.0; 2], lock: true });
    c.node_mut(blur).unwrap().toggle_key("Size", SEC);
    r.app.set_comp(CLIP, c);
    r.app.comp_sel = Some(blur);
    r.step(vec![]);
    r.step(vec![]);
    let undo = r.app.undo.len();
    press(&mut r, Modifiers::COMMAND, Key::P);
    assert!(comp(&r).node(blur).unwrap().off && r.app.undo.len() == undo + 1);
    press(&mut r, Modifiers::COMMAND, Key::P);
    assert!(!comp(&r).node(blur).unwrap().off);

    let name = |r: &Rig| comp(r).node(blur).unwrap().name.clone();
    for (end, want) in [(Key::Escape, "Blur1"), (Key::Enter, "Soft")] {
        press(&mut r, Modifiers::NONE, Key::F2);
        r.step(vec![]);
        r.step(vec![egui::Event::Text("Soft".into())]);
        press(&mut r, Modifiers::NONE, end);
        r.step(vec![]);
        assert_eq!((name(&r).as_str(), r.app.node_rename.is_some()), (want, false));
    }

    // Pasted with a node selected it goes after it; the clip's half after a split keeps the key's place in the clip.
    clipboard(&mut r, egui::Event::Copy);
    clipboard(&mut r, egui::Event::Paste("x".into()));
    let c = comp(&r);
    assert_eq!(c.node(id(&c, "Soft1")).unwrap().inputs[0], Some(blur));
    assert_eq!(r.app.comp_sel, Some(id(&c, "Soft1")));
    clipboard(&mut r, egui::Event::Cut);
    let c = comp(&r);
    assert_eq!((c.nodes.len(), c.node(c.output().unwrap()).unwrap().inputs[0]), (3, Some(blur)));
    r.app.split_at(SEC);
    r.app.timeline_mon.playhead = SEC + SEC / 2;
    r.step(vec![]);
    press(&mut r, Modifiers::COMMAND, Key::A);
    assert_eq!(r.app.comp_multi.len(), 3);
    r.app.comp_sel = None;
    r.app.comp_multi.clear();
    let undo = r.app.undo.len();
    clipboard(&mut r, egui::Event::Paste("x".into()));
    let c = r.app.comp_of(ClipRef { start: SEC, ..CLIP });
    let new = c.node(id(&c, "Soft1")).unwrap();
    let from = r.app.timeline.get(ClipRef { start: SEC, ..CLIP }).unwrap().file_range().0;
    assert_eq!((new.inputs[0], new.anim["Size"].keys[0].t, r.app.undo.len()), (None, SEC + from, undo + 1));
    // The menu on a node does the same to the node it's opened on.
    let tile = node(&mut r, "Soft");
    r.drag_with(egui::PointerButton::Secondary, tile, tile);
    let item = r.find("Bypass");
    click(&mut r, item);
    let c = r.app.comp_of(ClipRef { start: SEC, ..CLIP });
    assert!(c.node(blur).unwrap().off && !c.node(id(&c, "Soft1")).unwrap().off);
}

/// Shift+Space, a few letters, Enter: the node is added after the selected one. Enter alone adds it again.
#[test]
fn nodes_are_found_by_typing() {
    let mut r = rig("compose-find", Page::Compose);
    r.app.comp_sel = Some(id(&comp(&r), "MediaIn"));
    r.step(vec![]);
    let undo = r.app.undo.len();
    press(&mut r, Modifiers::SHIFT, Key::Space);
    assert!(r.app.node_menu.is_some() && !r.app.timeline_mon.is_playing());
    r.step(vec![egui::Event::Text("Blu".into())]);
    r.step(vec![]);
    r.find("Lens Blur");
    press(&mut r, Modifiers::NONE, Key::Enter);
    let c = comp(&r);
    assert_eq!(c.node(id(&c, "Blur1")).unwrap().inputs[0], Some(id(&c, "MediaIn")), "the name that starts with it comes first");
    assert_eq!((r.app.node_menu, r.app.undo.len(), r.app.comp_sel), (None, undo + 1, Some(id(&c, "Blur1"))));
    press(&mut r, Modifiers::SHIFT, Key::Space);
    press(&mut r, Modifiers::NONE, Key::Enter);
    let c = comp(&r);
    assert_eq!(c.node(id(&c, "Blur2")).unwrap().inputs[0], Some(id(&c, "Blur1")));
    // Down picks the next one; Escape closes without adding.
    press(&mut r, Modifiers::SHIFT, Key::Space);
    r.step(vec![egui::Event::Text("mask".into())]);
    press(&mut r, Modifiers::NONE, Key::Escape);
    assert_eq!((r.app.node_menu, comp(&r).nodes.len()), (None, 4));
    press(&mut r, Modifiers::SHIFT, Key::Space);
    r.step(vec![egui::Event::Text("tracker".into())]);
    press(&mut r, Modifiers::NONE, Key::ArrowDown);
    press(&mut r, Modifiers::NONE, Key::Enter);
    let c = comp(&r);
    assert!(c.nodes.iter().any(|n| n.op.label() == "Planar Tracker") && c.nodes.len() == 5);
}

/// 1 and 2 show the selected node on the left and on the right; renders and other clips don't notice.
#[test]
fn number_keys_pick_what_the_viewers_show() {
    let mut r = rig("compose-view", Page::Compose);
    let mut c = Comp::new();
    let blur = c.add_effect(Op::Blur { size: [10.0; 2], lock: true });
    let media = id(&c, "MediaIn");
    r.app.set_comp(CLIP, c);
    r.app.comp_sel = Some(media);
    r.step(vec![]);
    r.step(vec![]);
    let output = r.app.output_program();
    assert_eq!(r.app.timeline_program(), output);
    press(&mut r, Modifiers::NONE, Key::Num1);
    press(&mut r, Modifiers::NONE, Key::Num2);
    assert_eq!((r.app.comp_view, r.app.right_node()), (Some(media), Some(media)));
    assert!(r.app.timeline_program().video[0].view == Some(media) && r.app.output_program() == output);
    r.find("MediaIn  ×");
    press(&mut r, Modifiers::NONE, Key::Num1);
    press(&mut r, Modifiers::NONE, Key::Num2);
    assert_eq!((r.app.comp_view, r.app.timeline_program() == output), (None, true));
    // The dots at a tile's corner do the same; Media Out on the right is the output.
    let dot = node(&mut r, "Blur1") + vec2(-72.0, 0.0);
    click(&mut r, dot + vec2(12.0, 17.0));
    assert_eq!((r.app.comp_view, r.app.comp_right), (Some(blur), None));
    click(&mut r, dot + vec2(21.0, 17.0));
    assert_eq!(r.app.right_node(), Some(blur));
    r.app.page = Page::Edit;
    r.step(vec![]);
    assert_eq!(r.app.timeline_program(), r.app.output_program());
    r.app.page = Page::Compose;
    r.app.split_at(SEC);
    r.app.timeline_mon.playhead = SEC + SEC / 2;
    r.step(vec![]);
    assert_eq!(r.app.right_node(), None, "it's for the clip it was picked in");
}

/// Ctrl+wheel zooms the nodes around the pointer; dragging them, their wires and Fit go by what's drawn.
#[test]
fn the_node_editor_zooms() {
    let mut r = rig("compose-zoom", Page::Compose);
    let mut c = Comp::new();
    let blur = c.add_effect(Op::Blur { size: [10.0; 2], lock: true });
    c.node_mut(blur).unwrap().pos = [1200.0, 480.0];
    r.app.set_comp(CLIP, c);
    r.step(vec![]);
    r.step(vec![]);
    let before = node(&mut r, "MediaIn");
    r.step(vec![egui::Event::PointerMoved(before)]);
    for _ in 0..3 {
        r.step(vec![egui::Event::Zoom(0.8)]);
    }
    let zoom = r.app.comp_zoom;
    assert!((zoom - 0.512).abs() < 0.01, "{zoom}");
    assert!(node(&mut r, "MediaIn").distance(before) < 2.0, "it zooms around the pointer");
    let pos = |r: &Rig, n| { let c = comp(r); let p = c.node(id(&c, n)).unwrap().pos; p };
    let (was, by) = (pos(&r, "MediaIn"), vec2(96.0, 48.0) * zoom);
    r.drag(before, before + by);
    let now = pos(&r, "MediaIn");
    assert!((now[0] - was[0] - 96.0).abs() <= 12.0 && (now[1] - was[1] - 48.0).abs() <= 12.0 && now[0] % 24.0 == 0.0, "{was:?} {now:?}");
    press(&mut r, Modifiers::SHIFT, Key::Z);
    r.step(vec![]);
    let (a, b) = (node(&mut r, "MediaIn"), node(&mut r, "Blur1"));
    let scale = r.app.comp_zoom;
    let d = pos(&r, "Blur1")[0] - pos(&r, "MediaIn")[0];
    assert!(scale <= 1.0 && ((b.x - a.x) - d * scale).abs() < 3.0 && b.x < 1600.0 && b.y < 900.0, "{a:?} {b:?} {scale}");
}

/// Dynamic Zoom's boxes: over the whole picture in the viewer only, one undo step a drag, kept inside the picture.
#[test]
fn dynamic_zoom_boxes_are_dragged_in_the_viewer() {
    let mut r = rig("zoom-box", Page::Edit);
    r.app.selection = vec![CLIP];
    r.app.show_inspector = true;
    r.app.timeline.get_mut(CLIP).unwrap().zoom = Some(Default::default());
    let moving = r.app.output_program().video;
    assert!(r.app.timeline_program().video == moving);
    r.app.zoom_edit = true;
    r.step(vec![]);
    r.step(vec![]);
    assert!(r.app.timeline_program().video != moving && r.app.output_program().video == moving, "only the viewer stands still");
    let (pic, undo) = (r.picture(), r.app.undo.len());
    let zoom = |r: &Rig| r.app.timeline.get(CLIP).unwrap().zoom.unwrap();
    // The end is the smaller box, 1.2 times.
    r.drag(pic.center(), pic.center() + pic.size() * 0.05);
    let z = zoom(&r);
    assert!((z.to.0[0] - 0.55).abs() < 0.01 && (z.to.0[1] - 0.55).abs() < 0.01 && z.to.1 == 1.2, "{z:?}");
    let c = pic.min + pic.size() * 0.55;
    let corner = c + pic.size() * 0.5 / 1.2;
    r.drag(corner, c + (corner - c) * 0.5);
    assert!((zoom(&r).to.1 - 2.4).abs() < 0.05, "{:?}", zoom(&r));
    r.drag(c, pic.max + vec2(200.0, 200.0));
    let z = zoom(&r);
    assert!((z.to.0[0] - (1.0 - 0.5 / z.to.1)).abs() < 1e-3, "it stops at the edge: {z:?}");
    assert_eq!((z.from, r.app.undo.len()), (([0.5; 2], 1.0), undo + 3));
    // Elsewhere, or on a locked track, the movement shows.
    r.app.panels.inspector_tab = 1;
    let sound = r.app.timeline.with_links(CLIP).len() > 1;
    assert_eq!(r.app.zoom_clip().is_none(), sound);
    r.app.panels.inspector_tab = 0;
    r.app.timeline.video[0].locked = true;
    assert!(r.app.zoom_clip().is_none());
    r.app.timeline.video[0].locked = false;
    r.app.page = Page::Color;
    assert!(r.app.zoom_clip().is_none());
}

/// The box in the viewer moves, sizes and turns a clip on the Edit page, and a title's text; one undo step a drag.
#[test]
fn a_box_in_the_viewer_moves_clips_and_titles() {
    let mut r = rig("compose-box", Page::Edit);
    r.app.selection = vec![CLIP];
    press(&mut r, Modifiers::SHIFT, Key::Backtick);
    assert!(r.app.panels.transform);
    r.step(vec![]);
    let fx = |r: &Rig| comp(r).nodes.iter().find_map(|n| if let Op::Inspector(f) = &n.op { Some(f.xform.clone()) } else { None });
    let pic = r.picture();
    let undo = r.app.undo.len();
    r.drag(pic.center() + vec2(30.0, 20.0), pic.center() + vec2(30.0, 20.0) + pic.size() * 0.1);
    let x = fx(&r).unwrap();
    assert!((x.center[0] - 0.6).abs() < 0.01 && (x.center[1] - 0.6).abs() < 0.01 && x.size == 1.0, "{x:?}");
    // The lower right corner is outside the picture now; the upper left one half as far from the middle halves it.
    let c = pic.min + pic.size() * 0.6;
    let corner = pic.min + pic.size() * 0.1;
    r.drag(corner, c + (corner - c) * 0.5);
    let x = fx(&r).unwrap();
    assert!((x.size - 0.5).abs() < 0.02, "{x:?}");
    let knob = c - vec2(0.0, 44.0);
    r.drag(knob, c - vec2(44.0, 0.0));
    let x = fx(&r).unwrap();
    assert!((x.angle - 90.0).abs() < 1.0 && (x.size - 0.5).abs() < 0.02, "a quarter turn to the left: {x:?}");
    assert_eq!(r.app.undo.len(), undo + 3);
    (0..3).for_each(|_| r.app.undo());
    assert_eq!(fx(&r), None);
    // With another clip selected too, both move.
    r.app.split_at(SEC);
    let second = ClipRef { start: SEC, ..CLIP };
    r.app.selection = vec![CLIP, second];
    r.step(vec![]);
    let undo = r.app.undo.len();
    r.drag(pic.center() + vec2(30.0, 20.0), pic.center() + vec2(30.0, 20.0) + pic.size() * 0.1);
    let other = r.app.comp_of(second).nodes.iter().find_map(|n| if let Op::Inspector(f) = &n.op { Some(f.xform.clone()) } else { None });
    assert!(fx(&r).is_some_and(|x| (x.center[0] - 0.6).abs() < 0.01) && other == fx(&r) && r.app.undo.len() == undo + 1, "{other:?}");
    (0..2).for_each(|_| r.app.undo());
    r.app.selection = vec![CLIP];

    // A title: its text, not the picture.
    let mut c = Comp::new();
    let text = c.add(Op::Text(crate::text::Text { text: "Hello there".into(), ..Default::default() }), [0.0; 2]);
    let out = c.output().unwrap();
    c.connect(text, out, 0);
    r.app.set_comp(CLIP, c);
    r.step(vec![]);
    r.step(vec![]);
    let pic = r.picture();
    r.drag(pic.center(), pic.center() + vec2(0.0, pic.height() * 0.25));
    let title = |r: &Rig| if let Op::Text(t) = &comp(r).node(text).unwrap().op { (t.center, t.size) } else { unreachable!() };
    assert!((title(&r).0[1] - 0.75).abs() < 0.01 && fx(&r).is_none(), "{:?}", title(&r));
    let was = comp(&r);
    r.app.timeline.video[0].locked = true;
    r.step(vec![]);
    r.drag(pic.center() + vec2(0.0, pic.height() * 0.25), pic.center());
    assert_eq!(comp(&r), was);
}

/// Ctrl+T, Alt+T and Shift+T: both ends of the selected clips, or the nearest edit, in one undo step.
#[test]
fn transitions_go_on_every_selected_clip() {
    use crate::timeline::Kind;
    let mut r = rig("compose-trans", Page::Edit);
    r.app.split_at(SEC);
    r.step(vec![]);
    let ends = |r: &Rig, k| r.app.timeline.tracks(k)[0].clips.iter().map(|c| (c.trans_in.is_some(), c.trans_out.is_some())).collect::<Vec<_>>();
    r.app.selection = vec![CLIP, ClipRef { start: SEC, ..CLIP }];
    // A full history doesn't grow, and it's still one step.
    r.app.undo = vec![r.app.timeline.clone(); 200].into();
    press(&mut r, Modifiers::COMMAND, Key::T);
    let all = vec![(true, false), (true, true)];
    assert_eq!((ends(&r, Kind::Video), ends(&r, Kind::Audio), r.app.selection.len()), (all.clone(), all.clone(), 2), "the shared cut has one");
    r.app.undo();
    let none = vec![(false, false); 2];
    assert_eq!((ends(&r, Kind::Video), ends(&r, Kind::Audio)), (none.clone(), none.clone()));
    press(&mut r, Modifiers::ALT, Key::T);
    assert_eq!((ends(&r, Kind::Video), ends(&r, Kind::Audio)), (all.clone(), none.clone()));
    r.app.undo();
    r.app.timeline.audio[0].locked = true;
    press(&mut r, Modifiers::COMMAND, Key::T);
    assert_eq!((ends(&r, Kind::Video), ends(&r, Kind::Audio)), (all, none.clone()));
    r.app.undo();
    r.app.timeline.audio[0].locked = false;
    // Nothing selected: the nearest edit, with the transition set as the standard one.
    r.app.selection.clear();
    r.app.timeline_mon.playhead = SEC + SEC / 10;
    r.app.prefs.std_audio = "Linear Fade".into();
    press(&mut r, Modifiers::SHIFT, Key::T);
    assert_eq!((ends(&r, Kind::Video), ends(&r, Kind::Audio)), (none, vec![(false, false), (true, false)]));
    let t = r.app.timeline.audio[0].clips[1].trans_in.clone().unwrap();
    assert_eq!((t.fx.name.as_str(), r.app.cut_sel), (crate::fx::SPECS.iter().find(|s| s.name == "Linear Fade").map_or("Equal Power Fade", |s| s.name), Some((ClipRef { kind: Kind::Audio, track: 0, start: SEC }, false))));
    // Its alignment is in the inspector.
    let end = r.find("End");
    click(&mut r, end);
    assert_eq!(r.app.timeline.audio[0].clips[1].trans_in.as_ref().unwrap().align, -1);
}

/// [ and ] go through the clip's keys, its volume's too, also on a clip with a speed; the inspector's arrows do as well.
#[test]
fn brackets_go_from_key_to_key() {
    use crate::timeline::Kind;
    let mut r = rig("compose-keyjump", Page::Edit);
    let fps = r.app.clip_fps(CLIP);
    let mut c = Comp::new();
    let i = c.inspector();
    for f in [10, 40] {
        c.node_mut(i).unwrap().toggle_key("Opacity", fps.time_of(f));
    }
    c.node_mut(i).unwrap().toggle_key("Size", fps.time_of(25));
    r.app.set_comp(CLIP, c);
    let sound = ClipRef { kind: Kind::Audio, track: 0, start: 0 };
    r.app.timeline.get_mut(sound).unwrap().add_volume_key(fps.time_of(30));
    r.app.selection = vec![CLIP];
    r.app.timeline_mon.playhead = 0;
    r.step(vec![]);
    let went = |r: &mut Rig, key| { press(r, Modifiers::NONE, key); fps.frame_of(r.app.timeline_mon.playhead) };
    assert_eq!([Key::CloseBracket; 5].map(|k| went(&mut r, k)), [10, 25, 30, 40, 40]);
    assert_eq!([Key::OpenBracket; 5].map(|k| went(&mut r, k)), [30, 25, 10, 10, 10]);
    // The arrow beside the diamond goes to that value's next key.
    r.app.timeline_mon.playhead = 0;
    r.step(vec![]);
    let y = r.find("Size").y;
    let diamond = r.find_all("◇").into_iter().min_by(|a, b| (a.y - y).abs().total_cmp(&(b.y - y).abs())).unwrap();
    click(&mut r, diamond + vec2(15.0, 0.0));
    assert_eq!(fps.frame_of(r.app.timeline_mon.playhead), 25);
    // At half the speed the keys are twice as far apart.
    r.app.timeline.set_speed(CLIP, 0.5, true, |_| 2 * SEC, |t| fps.snap(t));
    r.app.timeline_mon.playhead = 0;
    assert_eq!([Key::CloseBracket; 2].map(|k| went(&mut r, k)), [20, 50]);
}

/// Clips dropped from the pool onto the nodes: over a wire they're merged there, elsewhere loose. Viewer, export
/// and a saved project show them.
#[test]
fn pool_clips_drop_into_the_composition() {
    let mut r = rig("compose-drop", Page::Compose);
    // A purple picture, as a bitmap.
    let photo = std::env::temp_dir().join("rustcut-test").join("compose-purple.bmp");
    let (w, h) = (320u32, 180u32);
    let mut bmp = b"BM".to_vec();
    for v in [54 + w * h * 3, 0, 54, 40, w, h, 1 | 24 << 16, 0, w * h * 3, 0, 0, 0, 0] {
        bmp.extend(v.to_le_bytes());
    }
    bmp.extend([200u8, 0, 200].repeat((w * h) as usize));
    std::fs::write(&photo, bmp).unwrap();
    r.app.import(vec![photo.clone()], Then::Pool);
    wait(&mut r, |r| r.app.media.len() == 2);
    r.step(vec![]);
    r.step(vec![]);
    let undo = r.app.undo.len();
    let (from, a, b) = (r.find("compose-purple.bmp"), node(&mut r, "MediaIn"), node(&mut r, "MediaOut"));
    r.drag(from, a + (b - a) * 0.5);
    let c = comp(&r);
    let (purple, merge) = (id(&c, "compose-purple"), id(&c, "Merge1"));
    assert_eq!(c.node(merge).unwrap().inputs, [Some(id(&c, "MediaIn")), Some(purple), None]);
    assert_eq!((c.node(c.output().unwrap()).unwrap().inputs[0], r.app.undo.len(), r.app.comp_sel), (Some(merge), undo + 1, Some(purple)));
    let is_purple = |rgba: &[u8], w: usize, h: usize| { let p = &rgba[(h / 2 * w + w / 2) * 4..][..3]; p[0].abs_diff(200) < 12 && p[1] < 12 && p[2].abs_diff(200) < 12 };
    wait(&mut r, |r| r.app.timeline_mon.frame.as_ref().is_some_and(|f| is_purple(&f.rgba, f.width, f.height)));

    // The clip itself once more, dropped beside the nodes: loose, and starting with the composition.
    r.app.split_at(SEC);
    r.app.timeline.video[0].clips.remove(0);
    r.app.timeline_mon.playhead = SEC + SEC / 2;
    r.app.comp_sel = None;
    let late = ClipRef { start: SEC, ..CLIP };
    r.step(vec![]);
    r.step(vec![]);
    let (from, out) = (r.find("compose-drop.mp4"), node(&mut r, "MediaOut"));
    r.drag(from, out + vec2(60.0, 110.0));
    let c = r.app.comp_of(late);
    let own = c.node(id(&c, "compose-drop")).unwrap().clone();
    assert!(c.nodes.iter().all(|n| !n.inputs.contains(&Some(own.id))));
    let Op::Clip { shift, .. } = own.op else { unreachable!() };
    let at = r.app.timeline.get(late).unwrap().file_range().0;
    assert_eq!(shift, -at);
    let program = r.app.output_program();
    let stack = program.video.iter().find_map(|s| s.stack.clone()).expect("several files make a stack");
    crate::mf::init_thread().unwrap();
    let mut reels = crate::player::Reels::new(None, 640);
    let times: Vec<i64> = stack.fetch(&mut reels, SEC / 2).unwrap().iter().map(|f| f.start).collect();
    assert!((times[0] - at - SEC / 2).abs() < SEC / 20 && times.len() == 2, "only what's wired in is decoded: {times:?}");
    let need = c.needs(Some(own.id), at + SEC / 2).into_iter().find(|n| n.node == Some(own.id)).unwrap();
    assert_eq!(need.at + need.shift, SEC / 2);
    assert!(program.paths().any(|p| *p == photo), "a render mustn't overwrite it");

    let made = std::env::temp_dir().join("rustcut-test").join("compose-drop-out.mp4");
    let (progress, stop) = Default::default();
    crate::export::export(&program, &made, &Default::default(), &progress, &stop).unwrap();
    let f = crate::player::Reels::new(None, 640).present(&made, SEC + SEC / 2).unwrap().0.unwrap();
    assert!(is_purple(&f.rgba, f.width, f.height));
    let saved: Comp = serde_json::from_str(&serde_json::to_string(&c).unwrap()).unwrap();
    assert_eq!(saved, c);
}

/// Keys in the panels: a box selects several, dragging one moves them all as one undo step, Delete removes them, and
/// zooming in keeps what's under the pointer.
#[test]
fn keys_are_moved_together() {
    let mut r = rig("compose-keys-box", Page::Compose);
    let fps = r.app.clip_fps(CLIP);
    let mut c = Comp::new();
    let blur = c.add_effect(Op::Blur { size: [10.0; 2], lock: true });
    for (f, v) in [(10, 10.0), (20, 30.0), (50, 20.0)] {
        c.node_mut(blur).unwrap().anim.entry("Size".into()).or_default().set(fps.time_of(f), v);
    }
    r.app.set_comp(CLIP, c);
    (r.app.comp_sel, r.app.show_keys) = (Some(blur), true);
    r.step(vec![]);
    r.step(vec![]);
    let keys = |r: &Rig| comp(r).node(blur).unwrap().anim["Size"].keys.iter().map(|k| (fps.frame_of(k.t), k.v)).collect::<Vec<_>>();
    // Where a frame is in the panel: a click on an empty row goes to it.
    let row = node(&mut r, "Size");
    let mut at = std::collections::HashMap::new();
    for i in 0..230 {
        let x = row.x + 145.0 + i as f32;
        click(&mut r, egui::pos2(x, row.y + 30.0));
        at.entry(fps.frame_of(r.app.timeline_mon.playhead)).or_insert(x + 1.0);
    }
    let x = |f: i64| at[&f];
    let undo = r.app.undo.len();
    r.drag(egui::pos2(x(5), row.y - 8.0), egui::pos2(x(25), row.y + 8.0));
    assert_eq!(r.app.key_sel.len(), 2, "{:?}", r.app.key_sel);
    r.drag(egui::pos2(x(20), row.y), egui::pos2(x(30), row.y));
    assert_eq!((keys(&r), r.app.undo.len()), (vec![(20, 10.0), (30, 30.0), (50, 20.0)], undo + 1));
    // Not onto the third key, nor out of the clip.
    r.drag(egui::pos2(x(30), row.y), egui::pos2(x(50), row.y));
    assert_eq!(keys(&r)[2], (50, 20.0));
    assert!(keys(&r)[1].0 < 50, "{:?}", keys(&r));
    r.app.undo();
    r.app.key_sel = vec![(blur, vec!["Size".into()], fps.time_of(20)), (blur, vec!["Size".into()], fps.time_of(30))];
    press(&mut r, Modifiers::SHIFT, Key::L);
    assert!(comp(&r).node(blur).unwrap().anim["Size"].keys[..2].iter().all(|k| k.interp == crate::anim::Interp::Linear));
    r.step(vec![egui::Event::PointerMoved(egui::pos2(x(40), row.y))]);
    for _ in 0..4 {
        r.step(vec![egui::Event::Zoom(1.5)]);
    }
    let (_, a, b) = r.app.key_view.unwrap();
    assert!(((40.0 / 60.0 - a) / (b - a) - 40.0 / 60.0).abs() < 0.03 && b - a < 0.25, "{a} {b}");
    r.app.key_view = None;
    r.app.key_focus = true;
    press(&mut r, Modifiers::NONE, Key::Delete);
    assert_eq!(keys(&r), [(50, 20.0)]);

    // The Spline panel: the same keys, and their values go along. Its value labels say where a value is.
    r.app.undo();
    (r.app.show_keys, r.app.show_spline, r.app.panels.comp_pool) = (false, true, false);
    r.step(vec![]);
    r.step(vec![]);
    let was = keys(&r);
    let (twenty, up) = (value_y(&mut r, "20"), value_y(&mut r, "26"));
    let mut at = std::collections::HashMap::new();
    let mut x = in_spline(&mut r, "20").x + 30.0;
    while !at.contains_key(&53) {
        click(&mut r, egui::pos2(x, up - 3.0));
        x += 1.0;
        at.entry(fps.frame_of(r.app.timeline_mon.playhead)).or_insert(x);
    }
    r.app.key_sel = [was[0].0, was[2].0].map(|f| (blur, vec!["Size".into()], fps.time_of(f))).into();
    r.drag(egui::pos2(at[&50], twenty), egui::pos2(at[&53], up));
    let now = keys(&r);
    assert!(now[0].0 == was[0].0 + 3 && now[1] == was[1] && now[2].0 == 53, "{was:?} {now:?}");
    assert!((now[2].1 - 26.0).abs() < 0.3 && (now[0].1 - 16.0).abs() < 0.3, "{now:?}");
    // The curve goes with its last key.
    r.app.key_sel = now.iter().map(|k| (blur, vec!["Size".into()], fps.time_of(k.0))).collect();
    r.app.key_focus = true;
    r.app.delete_selected_keys();
    (0..2).for_each(|_| r.step(vec![]));
    assert!(comp(&r).node(blur).unwrap().anim.is_empty());
}

/// A text in the Spline panel, under its title; the one furthest left.
fn in_spline(r: &mut Rig, text: &str) -> Pos2 {
    let title = r.find_all("Spline").into_iter().max_by(|a, b| a.y.total_cmp(&b.y)).unwrap();
    let all = r.find_all(text).into_iter().filter(|p| p.x > title.x - 26.0 && p.y > title.y);
    all.min_by(|a, b| a.x.total_cmp(&b.x)).unwrap_or_else(|| panic!("{text:?} isn't in the Spline panel"))
}

/// Where the Spline panel's line for a value is: its number stands just above it, at the graph's left.
fn value_y(r: &mut Rig, v: &str) -> f32 {
    in_spline(r, v).y + 7.0
}

/// Everything in the Spline panel round its graph: zooming, scrolling, the tree, the tools and typed numbers.
#[test]
fn the_spline_panel_shows_and_edits_keys() {
    use crate::anim::Interp;
    let mut r = rig("compose-spline", Page::Compose);
    let fps = r.app.clip_fps(CLIP);
    let mut c = Comp::new();
    let blur = c.add_effect(Op::Blur { size: [10.0; 2], lock: true });
    for (f, v) in [(10, 10.0), (20, 30.0), (50, 20.0)] {
        c.node_mut(blur).unwrap().anim.entry("Size".into()).or_default().set(fps.time_of(f), v);
    }
    r.app.set_comp(CLIP, c);
    (r.app.comp_sel, r.app.show_keys, r.app.show_spline, r.app.panels.comp_pool) = (Some(blur), false, true, false);
    (0..3).for_each(|_| r.step(vec![]));
    let keys = |r: &Rig| comp(r).node(blur).unwrap().anim["Size"].keys.iter().map(|k| (fps.frame_of(k.t), k.v)).collect::<Vec<_>>();
    let pick = |f: i64| (blur, vec!["Size".to_string()], fps.time_of(f));
    let was = keys(&r);
    // The two number boxes are empty without a key; the right one is 41 in from the title's end.
    let boxes = { let mut b = r.find_all("0.0"); b.sort_by(|a, b| a.x.total_cmp(&b.x)); b };
    let (time_box, value_box) = (boxes[boxes.len() - 2], boxes[boxes.len() - 1]);
    let end = value_box.x + 41.0;
    let title = r.find_all("Spline").into_iter().max_by(|a, b| a.y.total_cmp(&b.y)).unwrap();
    let head = |x: f32| egui::pos2(end - x, title.y);
    let (fit, lens, fit_keys, wide, tall) = (head(49.0), head(85.0), head(121.0), head(180.0), head(316.0));
    let left = title.x - 26.0;
    let tool = |i: usize| egui::pos2(left + 25.0 + i as f32 * if end + 8.0 - left > 580.0 { 35.0 } else { 26.0 }, value_box.y);

    // The ruler: a click or a drag in it moves the playhead. Its numbers stand right of their lines.
    let ruler = |r: &mut Rig, n: &str| r.find_all(n).into_iter().filter(|p| p.y > title.y).min_by(|a, b| a.y.total_cmp(&b.y)).unwrap();
    let (a, b) = (ruler(&mut r, "20"), ruler(&mut r, "40"));
    let x = move |f: f32| a.x + (f - 20.0) * (b.x - a.x) / 20.0 - 10.0;
    click(&mut r, egui::pos2(x(30.5), a.y));
    assert_eq!(fps.frame_of(r.app.timeline_mon.playhead), 30);
    r.drag(egui::pos2(x(30.5), a.y), egui::pos2(x(12.5), a.y));
    assert_eq!((fps.frame_of(r.app.timeline_mon.playhead), r.app.key_sel.len()), (12, 0));

    // Sliders zoom around the middle, bars and the wheel move along, Fit shows all again. None of it touches the keys.
    let undo = r.app.undo.len();
    click(&mut r, wide);
    let (_, from, to) = r.app.key_view.expect("zoomed in");
    assert!(to - from < 0.7 && ((from + to) / 2.0 - 0.5).abs() < 0.01, "{from} {to}");
    click(&mut r, egui::pos2(end - 14.0, value_box.y - 24.5));
    let (_, a2, b2) = r.app.key_view.unwrap();
    assert!(a2 > from + 0.1 && b2 <= 1.2001 && (b2 - a2 - (to - from)).abs() < 1e-6, "{a2} {b2}");
    click(&mut r, tall);
    let (_, _, lo, hi) = r.app.spline.rise.expect("zoomed in");
    assert!(hi - lo < 16.0 && (lo + hi) / 2.0 > 15.0 && (lo + hi) / 2.0 < 25.0, "{lo} {hi}");
    let bar = egui::pos2(end + 1.5, (title.y + value_box.y) / 2.0);
    r.drag(bar, bar - vec2(0.0, 15.0));
    let (_, _, lo2, hi2) = r.app.spline.rise.unwrap();
    assert!(lo2 > lo + 0.5 && (hi2 - lo2 - (hi - lo)).abs() < 0.01, "{lo2} {hi2}");
    click(&mut r, fit);
    assert!(r.app.key_view.is_none() && r.app.spline.rise.is_none());

    // A box to zoom to: what was in it fills the graph.
    let (y28, y12) = (value_y(&mut r, "28"), value_y(&mut r, "12"));
    click(&mut r, lens);
    assert!(r.app.spline.lens.is_some());
    r.drag(egui::pos2(x(20.0), y28), egui::pos2(x(50.0), y12));
    let ((_, from, to), (_, _, lo, hi)) = (r.app.key_view.unwrap(), r.app.spline.rise.unwrap());
    assert!(r.app.spline.lens.is_none() && (from - 0.375).abs() < 0.02 && (to - 0.792).abs() < 0.02 && (lo - 12.0).abs() < 0.3 && (hi - 28.0).abs() < 0.3, "{from} {to} {lo} {hi}");
    r.app.key_sel = vec![pick(10), pick(20)];
    r.step(vec![]);
    click(&mut r, fit_keys);
    let ((_, from, to), (_, _, lo, hi)) = (r.app.key_view.unwrap(), r.app.spline.rise.unwrap());
    assert!((from - 10.0 / 60.0).abs() < 0.01 && (to - 20.0 / 60.0).abs() < 0.01 && (lo - 8.0).abs() < 0.1 && (hi - 32.0).abs() < 0.1, "{from} {to} {lo} {hi}");
    click(&mut r, fit);
    assert_eq!((keys(&r), r.app.undo.len()), (was.clone(), undo));

    // The tree: a value's box hides its curve, the node's box all of them, and the arrow folds them away.
    let size = in_spline(&mut r, "Size");
    click(&mut r, size);
    assert!(r.app.spline_hidden.contains("Size"));
    r.find("Every curve is hidden");
    let name = comp(&r).node(blur).unwrap().name.clone();
    let row = in_spline(&mut r, &name);
    click(&mut r, row);
    assert!(r.app.spline_hidden.is_empty());
    let shown = r.find_all("Size").len();
    click(&mut r, egui::pos2(left + 10.0, row.y));
    assert!(r.app.spline.fold && r.find_all("Size").len() == shown - 1);
    click(&mut r, egui::pos2(left + 10.0, row.y));
    assert_eq!(r.find_all("Size").len(), shown);

    // Typed numbers: one undo step each, never onto another key nor out of the clip.
    let typed = |r: &mut Rig, at: Pos2, text: &str| {
        click(r, at);
        r.step(vec![egui::Event::Text(text.into())]);
        press(r, Modifiers::NONE, Key::Enter);
        r.step(vec![]);
    };
    r.app.key_sel = vec![pick(20)];
    r.step(vec![]);
    let undo = r.app.undo.len();
    typed(&mut r, time_box, "25");
    assert_eq!((keys(&r)[1], r.app.undo.len(), r.app.key_sel.clone()), ((25, 30.0), undo + 1, vec![pick(25)]));
    typed(&mut r, value_box, "12.5");
    assert_eq!((keys(&r)[1], r.app.undo.len()), ((25, 12.5), undo + 2));
    for (at, text) in [(time_box, "50"), (time_box, "25"), (value_box, "inf"), (value_box, "NaN"), (value_box, "what")] {
        typed(&mut r, at, text);
        assert_eq!((keys(&r)[1], r.app.undo.len()), ((25, 12.5), undo + 2), "{text}");
    }
    typed(&mut r, time_box, "500");
    assert_eq!(keys(&r)[2], (60, 12.5)); // the clip is a little over 2 s
    typed(&mut r, time_box, "-8");
    assert_eq!(keys(&r)[0], (0, 12.5));
    (0..4).for_each(|_| r.app.undo());
    assert_eq!(keys(&r), was);
    // Several, by how much further; dragging a box is one step too.
    r.app.key_sel = vec![pick(10), pick(20)];
    r.app.spline.offset = [true; 2];
    r.step(vec![]);
    typed(&mut r, time_box, "3");
    typed(&mut r, value_box, "-2");
    assert_eq!(keys(&r), [(13, 8.0), (23, 28.0), (50, 20.0)]);
    typed(&mut r, time_box, "-3");
    assert_eq!(keys(&r), [(10, 8.0), (20, 28.0), (50, 20.0)]);
    r.app.spline.offset = [false; 2];
    r.step(vec![]);
    let undo = r.app.undo.len();
    r.drag(value_box, value_box + vec2(40.0, 0.0));
    let now = keys(&r);
    assert!(now[0].1 > 8.5 && (now[1].1 - now[0].1 - 20.0).abs() < 1e-3 && now[2] == (50, 20.0) && r.app.undo.len() == undo + 1, "{now:?}");
    (0..4).for_each(|_| r.app.undo());
    assert_eq!(keys(&r), was);

    // The tools: nothing without a key; then how it goes on, all keys, and one more at the playhead.
    let ways = |r: &Rig| comp(r).node(blur).unwrap().anim["Size"].keys.iter().map(|k| k.interp).collect::<Vec<_>>();
    r.app.key_sel.clear();
    r.step(vec![]);
    click(&mut r, tool(2));
    assert_eq!(ways(&r), [Interp::Smooth; 3]);
    r.app.key_sel = vec![pick(20)];
    r.step(vec![]);
    for (i, way) in [(2, Interp::Hold), (1, Interp::Linear), (0, Interp::Smooth), (1, Interp::Linear)] {
        click(&mut r, tool(i));
        assert_eq!(ways(&r), [Interp::Smooth, way, Interp::Smooth]);
    }
    click(&mut r, tool(3));
    assert_eq!(r.app.key_sel.len(), 3);
    r.app.timeline_mon.playhead = fps.time_of(35);
    r.step(vec![]);
    click(&mut r, tool(4));
    let now = keys(&r);
    assert!(now.len() == 4 && now[2].0 == 35 && (now[2].1 - 25.0).abs() < 0.01 && r.app.key_sel == [pick(35)], "{now:?}");

    // Joined values have no easing until they're split, with the button in their row.
    let mut c = Comp::new();
    let move_ = c.add_effect(Op::Transform(Default::default()));
    for (name, f, v) in [("Center X", 5, 0.2), ("Center X", 40, 0.8), ("Center Y", 5, 0.5), ("Center Y", 40, 0.1)] {
        c.node_mut(move_).unwrap().anim.entry(name.into()).or_default().set(fps.time_of(f), v);
    }
    r.app.set_comp(CLIP, c.clone());
    (r.app.comp_sel, r.app.key_sel) = (Some(move_), vec![(move_, vec!["Center X".into(), "Center Y".into()], fps.time_of(5))]);
    (0..3).for_each(|_| r.step(vec![]));
    let was = r.app.comp_of(CLIP);
    (0..5).for_each(|i| click(&mut r, tool(i)));
    assert_eq!(r.app.comp_of(CLIP), was);
    let split = in_spline(&mut r, "Split");
    click(&mut r, split);
    assert!(comp(&r).node(move_).unwrap().split.contains("Center"));
    click(&mut r, tool(3));
    click(&mut r, tool(2));
    assert!(comp(&r).node(move_).unwrap().anim.values().all(|c| c.keys[0].interp == Interp::Hold));
}

/// A polygon closed in the viewer has a key there; moving a point on another frame adds one, and the panels know them.
#[test]
fn polygon_points_get_keys() {
    let mut r = rig("compose-shape", Page::Compose);
    let fps = r.app.clip_fps(CLIP);
    let mut c = comp(&r);
    let mask = c.add(Op::Polygon(Default::default()), [240.0, 240.0]);
    r.app.set_comp(CLIP, c);
    (r.app.comp_sel, r.app.show_keys) = (Some(mask), true);
    r.app.timeline_mon.playhead = 0;
    (0..4).for_each(|_| r.step(vec![]));
    let img = r.picture();
    let spot = |x: f32, y: f32| egui::pos2(img.left() + x * img.width(), img.top() + y * img.height());
    for (x, y) in [(0.3, 0.3), (0.7, 0.3), (0.7, 0.7), (0.3, 0.3)] {
        click(&mut r, spot(x, y));
    }
    let shape = |r: &Rig, f: i64| if let Op::Polygon(p) = &*comp(r).node(mask).unwrap().op_at(fps.time_of(f)) { p.clone() } else { unreachable!() };
    assert_eq!(shape(&r, 0).keys.len(), 1);
    r.app.timeline_mon.playhead = fps.time_of(20);
    r.step(vec![]);
    let undo = r.app.undo.len();
    r.drag(spot(0.7, 0.7), spot(0.5, 0.9));
    let (p, half) = (shape(&r, 20), shape(&r, 10));
    assert!(p.keys.len() == 2 && (p.points[2][1] - 0.9).abs() < 0.02 && (half.points[2][1] - 0.8).abs() < 0.02, "{p:?}");
    assert_eq!(r.app.undo.len(), undo + 1);
    press(&mut r, Modifiers::NONE, Key::OpenBracket);
    assert_eq!(r.app.timeline_mon.playhead, 0);
    // Its lane in the Keyframes panel, deleted as any key.
    r.app.key_sel = vec![(mask, vec!["Shape".into()], fps.time_of(20))];
    r.app.key_focus = true;
    press(&mut r, Modifiers::NONE, Key::Delete);
    assert_eq!(shape(&r, 20).keys.len(), 1);
    r.app.undo();
    r.step(vec![]);
    let hold = r.find("Hold");
    click(&mut r, hold);
    let p = shape(&r, 20);
    assert!(p.keys.is_empty() && (p.points[2][1] - 0.7).abs() < 0.02, "{p:?}");
}

/// The star on an effect keeps it in the Favorites folder; a click on it doesn't apply the effect.
#[test]
fn starred_effects_are_in_favorites() {
    let mut r = rig("compose-stars", Page::Edit);
    r.app.effects.on = true;
    r.app.effects.show("twirl");
    (0..3).for_each(|_| r.step(vec![]));
    // The star is at the tile's right end, once the pointer is on it.
    let name = r.find("Twirl");
    r.step(vec![egui::Event::PointerMoved(name)]);
    r.step(vec![]);
    let (undo, prefs) = (r.app.undo.len(), r.app.prefs.favorites.len());
    let star = r.app.effects.star;
    click(&mut r, star);
    click(&mut r, star);
    click(&mut r, star);
    assert_eq!((r.app.prefs.favorites.len(), r.app.undo.len()), (prefs + 1, undo));
    let folder = r.find("Favorites");
    click(&mut r, folder);
    r.step(vec![]);
    r.find("Twirl");
    assert!(r.find_all("Cross Dissolve").is_empty());
}

/// A shape added to a selected shape goes into its mask input, where the inspector says how they combine.
#[test]
fn a_second_mask_joins_the_first() {
    let mut r = rig("compose-masks", Page::Compose);
    let mut c = comp(&r);
    let blur = c.add_effect(Op::Blur { size: [10.0; 2], lock: true });
    let first = super::super::compose::add_node(&mut c, Op::Rectangle(Default::default()), Some(blur), [0.0; 2]);
    let second = super::super::compose::add_node(&mut c, Op::Ellipse(Default::default()), Some(first), [0.0; 2]);
    assert_eq!((c.node(blur).unwrap().inputs[1], c.node(first).unwrap().inputs[0]), (Some(first), Some(second)));
    r.app.set_comp(CLIP, c);
    r.app.comp_sel = Some(first);
    (0..3).for_each(|_| r.step(vec![]));
    let undo = r.app.undo.len();
    let subtract = r.find("Subtract");
    click(&mut r, subtract);
    assert_eq!((comp(&r).node(first).unwrap().combine, r.app.undo.len()), (crate::comp::Combine::Subtract, undo + 1));

    // Saved and read again; a project from when shapes had no input gets one.
    let mut p = r.app.to_project();
    let saved = serde_json::to_string(&p).unwrap();
    let nodes = |p: &mut crate::project::Project| std::sync::Arc::make_mut(p.timeline.video[0].clips[0].comp.as_mut().unwrap()).nodes.clone();
    let back = &mut serde_json::from_str(&saved).unwrap();
    assert_eq!(nodes(back), nodes(&mut p));
    std::sync::Arc::make_mut(p.timeline.video[0].clips[0].comp.as_mut().unwrap()).nodes.iter_mut().filter(|n| n.id >= first).for_each(|n| n.inputs.clear());
    p.normalize();
    assert!(nodes(&mut p).iter().filter(|n| n.id >= first).all(|n| n.inputs == [None]));
}

/// Corner Pin's corners are dragged in the viewer, and each then lies where it was let go.
#[test]
fn corner_pin_corners_drag() {
    let mut r = rig("compose-corners", Page::Compose);
    let mut c = comp(&r);
    let pin = c.add_effect(Op::Fx(crate::fx::Fx::named("Corner Pin")));
    r.app.set_comp(CLIP, c);
    r.app.comp_sel = Some(pin);
    (0..4).for_each(|_| r.step(vec![]));
    let img = r.picture();
    let spot = |x: f32, y: f32| egui::pos2(img.left() + x * img.width(), img.top() + y * img.height());
    let undo = r.app.undo.len();
    r.drag(spot(0.9, 0.8), spot(0.8, 0.7));
    r.drag(spot(0.1, 0.1), spot(0.2, 0.15));
    let c = comp(&r);
    let Op::Fx(f) = &c.node(pin).unwrap().op else { unreachable!() };
    let at = crate::fx::corners(f);
    let near = |a: [f32; 2], b: [f32; 2]| (a[0] - b[0]).hypot(a[1] - b[1]) < 0.03;
    assert!(near(at[0], [0.2, 0.15]) && at[1] == [0.9, 0.2] && near(at[2], [0.8, 0.7]) && at[3] == [0.1, 0.9] && r.app.undo.len() == undo + 2, "{at:?}");
    let m = crate::fx::placement(f, 0, 16.0 / 9.0).unwrap().0;
    let q = crate::track::apply(&m, [1.0, 1.0]).map(|v| v as f32);
    assert!(near(q, at[2]), "{q:?}");
}

/// Edit ▸ Select All, Deselect All and Ctrl+Shift+A are for the nodes here, not for the timeline that isn't shown.
#[test]
fn select_all_and_none_are_for_nodes() {
    let mut r = rig("compose-select", Page::Compose);
    r.app.selection.clear();
    let menu = |r: &mut Rig, item: &str| {
        let top = r.find_all("Edit").into_iter().min_by(|a, b| a.y.total_cmp(&b.y)).unwrap();
        click(r, top);
        let at = r.find(item);
        click(r, at);
    };
    menu(&mut r, "Select All");
    assert_eq!((r.app.comp_multi.len(), r.app.selection.len()), (2, 0));
    menu(&mut r, "Deselect All");
    assert_eq!((r.app.comp_multi.len(), r.app.comp_sel), (0, None));
    press(&mut r, Modifiers::COMMAND, Key::A);
    assert_eq!(r.app.comp_multi.len(), 2);
    press(&mut r, Modifiers::COMMAND | Modifiers::SHIFT, Key::A);
    assert_eq!((r.app.comp_multi.len(), r.app.comp_sel), (0, None));
}

/// A middle-drag that starts on a node, or on its ports, pans like anywhere else.
#[test]
fn middle_drag_on_a_node_pans() {
    let mut r = rig("compose-middle", Page::Compose);
    let was = comp(&r);
    for by in [vec2(0.0, 0.0), vec2(72.0, 0.0)] {
        let (at, pan) = (node(&mut r, "MediaIn") + by, r.app.comp_pan);
        r.drag_with(egui::PointerButton::Middle, at, at + vec2(60.0, 30.0));
        assert!(comp(&r) == was && r.app.comp_wire.is_none() && r.app.comp_sel.is_none(), "{by:?}");
        assert!((r.app.comp_pan - pan - vec2(60.0, 30.0)).length() < 1.0, "{:?}", r.app.comp_pan - pan);
    }
    // On the Color page too.
    r.app.page = Page::Color;
    r.app.panels.color_fx = false;
    r.step(vec![]);
    r.step(vec![]);
    let (tile, pan) = (r.find_all("01").into_iter().find(|p| p.x > 1000.0 && p.y < 400.0).unwrap(), r.app.color_pan);
    let at = tile + vec2(35.0, -27.0);
    r.drag_with(egui::PointerButton::Middle, at, at + vec2(48.0, 24.0));
    assert!(r.app.grade_of(CLIP) == Default::default() && (r.app.color_pan - pan - vec2(48.0, 24.0)).length() < 1.0, "{:?}", r.app.color_pan - pan);
}

/// Keys picked in one clip aren't picked in its other half, which has the same nodes.
#[test]
fn picked_keys_stay_with_their_clip() {
    let mut r = rig("compose-halves", Page::Compose);
    let mut c = Comp::new();
    let blur = c.add_effect(Op::Blur { size: [10.0; 2], lock: true });
    let sizes = c.node_mut(blur).unwrap().anim.entry("Size".into()).or_default();
    sizes.set(SEC / 2, 40.0);
    sizes.set(SEC * 3 / 2, 10.0);
    r.app.set_comp(CLIP, c);
    r.step(vec![]);
    r.app.split_at(SEC);
    (r.app.comp_sel, r.app.show_keys) = (Some(blur), true);
    r.app.timeline_mon.playhead = SEC / 2;
    r.step(vec![]);
    r.step(vec![]);
    let row = r.find_all("Size").into_iter().min_by(|a, b| a.x.total_cmp(&b.x)).unwrap();
    click(&mut r, row);
    r.app.key_sel = vec![(blur, vec!["Size".into()], SEC / 2)];
    r.app.timeline_mon.playhead = SEC * 3 / 2;
    r.step(vec![]);
    let half = r.app.comp_of(ClipRef { start: SEC, ..CLIP });
    press(&mut r, Modifiers::NONE, Key::Delete);
    assert!(r.app.comp_of(ClipRef { start: SEC, ..CLIP }) == half && r.app.key_sel.is_empty());
}

/// F2 brings the nodes back to show the name being typed.
#[test]
fn renaming_shows_the_nodes() {
    let mut r = rig("compose-f2", Page::Compose);
    r.app.comp_sel = Some(id(&comp(&r), "MediaIn"));
    r.app.panels.comp_nodes = false;
    r.step(vec![]);
    press(&mut r, Modifiers::NONE, Key::F2);
    r.step(vec![egui::Event::Text("Shot".into())]);
    press(&mut r, Modifiers::NONE, Key::Enter);
    r.step(vec![]);
    assert_eq!(comp(&r).nodes[0].name, "Shot");
}

/// Delete after a click on a still doesn't take the colour node.
#[test]
fn delete_on_a_still_spares_the_nodes() {
    let mut r = rig("color-still", Page::Color);
    r.app.set_grade(CLIP, crate::grade::Grade { more: vec![Default::default()], ..Default::default() });
    r.step(vec![]);
    r.app.grab_still(&Default::default());
    r.step(vec![]);
    r.click_text("Still 1");
    press(&mut r, Modifiers::NONE, Key::Delete);
    assert_eq!((r.app.grade_of(CLIP).more.len(), r.app.stills.len()), (1, 1));
    let tile = r.find_all("02").into_iter().find(|p| p.x > 1000.0 && p.y < 400.0).unwrap();
    click(&mut r, tile + vec2(35.0, -27.0));
    press(&mut r, Modifiers::NONE, Key::Delete);
    assert_eq!(r.app.grade_of(CLIP).more.len(), 0);
}

/// A file used inside compositions moves: relinking reaches it there too, in every timeline, undo step and copy.
#[test]
fn relinking_reaches_clips_inside_compositions() {
    let mut r = rig("compose-relink", Page::Compose);
    let dir = std::env::temp_dir().join("rustcut-test").join("compose-relink");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("now")).unwrap();
    let (was, now) = (dir.join("over.mp4"), dir.join("now").join("over.mp4"));
    crate::export::tests::make_clip(&was, 1);
    r.app.import(vec![was.clone()], Then::Pool);
    wait(&mut r, |r| r.app.media.len() == 2);
    let mut c = Comp::new();
    let (media, out) = (c.nodes[0].id, c.output().unwrap());
    let file = c.add(Op::Clip { path: was.clone(), shift: 0 }, [0.0; 2]);
    c.merge_into(file, media, out, 0);
    r.app.set_comp(CLIP, c);
    r.step(vec![]);
    (r.app.comp_sel, r.app.comp_multi) = (Some(file), vec![file]);
    clipboard(&mut r, egui::Event::Copy);
    r.app.set_grade(CLIP, crate::grade::Grade { saturation: 0.5, ..Default::default() });
    r.step(vec![]);
    r.app.duplicate_timeline(0);
    r.app.undo(); // this one has no history: nothing happens
    std::fs::rename(&was, &now).unwrap();
    r.app.media[1].offline = true;
    r.app.page = Page::Edit;
    r.step(vec![]);
    assert!(!r.find_all("Media Offline").is_empty() && r.app.timeline_mon.offline, "the viewer says a file of the picture is missing");

    r.app.relink(&[1], dir.join("now"));
    wait(&mut r, |r| r.app.relinking.is_empty());
    let files = |r: &Rig| r.app.output_program().paths().filter(|p| p.ends_with("over.mp4")).cloned().collect::<Vec<_>>();
    assert_eq!(files(&r), [now.clone()]);
    assert!(!r.app.offline_shown());
    r.app.switch_timeline(0);
    assert_eq!(files(&r), [now.clone()], "in the timeline that wasn't open");
    r.app.undo();
    assert_eq!(files(&r), [now.clone()], "in the undo history");
    let Op::Clip { path, .. } = &r.app.node_board.0[0].op else { unreachable!() };
    assert_eq!(*path, now, "in copied nodes");
}

/// Stills, kept or saved to a file, show the timeline as it renders: no highlight, bypass or single node.
#[test]
fn stills_leave_out_viewing_aids() {
    let mut r = rig("compose-stills", Page::Color);
    r.app.set_grade(CLIP, crate::grade::Grade { saturation: 0.0, window: Some(crate::grade::Window::new(true)), key_gain: 0.5, ..Default::default() });
    let frame = |r: &mut Rig| {
        r.app.timeline_mon.frame = None;
        r.step(vec![]);
        wait(r, |r| r.app.timeline_mon.frame.is_some());
    };
    r.app.timeline_mon.playhead = SEC;
    r.step(vec![]);
    frame(&mut r);
    let g = r.app.grade_of(CLIP);
    r.app.grab_still(&g);
    let out = std::env::temp_dir().join("rustcut-test").join("compose-still.png");
    let save = |r: &mut Rig| {
        let _ = std::fs::remove_file(&out);
        let ctx = r.ctx().clone();
        r.app.save_still(out.clone(), &ctx);
        wait(r, |r| r.app.status.starts_with("Saved") || r.app.status.starts_with("Couldn't"));
        std::fs::read(&out).unwrap()
    };
    let plain = save(&mut r);
    let far = |a: &str, b: &str| (0..a.len() / 2).map(|i| u8::from_str_radix(&a[i * 2..i * 2 + 2], 16).unwrap().abs_diff(u8::from_str_radix(&b[i * 2..i * 2 + 2], 16).unwrap())).max().unwrap();
    for aid in [|a: &mut crate::app::App, on| a.color_highlight = on, |a: &mut crate::app::App, on| a.grade_bypass = on] {
        aid(&mut r.app, true);
        frame(&mut r);
        r.app.grab_still(&g);
        let [first, .., last] = &r.app.stills[..] else { unreachable!() };
        assert_eq!(first.size, last.size);
        assert!(far(&first.picture, &last.picture) <= 3, "{} levels off", far(&first.picture, &last.picture));
        assert!(save(&mut r) == plain, "a saved still");
        aid(&mut r.app, false);
    }
    // One node in the Compose page's right viewer.
    let mut c = Comp::new();
    let bg = c.add(Op::Background { color: [1.0, 0.0, 0.0, 1.0] }, [0.0; 2]);
    r.app.set_comp(CLIP, c);
    r.app.page = Page::Compose;
    r.app.view_node(bg, true);
    r.step(vec![]);
    assert!(r.app.timeline_program() != r.app.output_program() && save(&mut r) == plain);
}

/// The Color page's effects go on the selected node by double-click and on any node by dragging, and a node's key cuts
/// the clip out, so the track below shows.
#[test]
fn color_nodes_take_effects_and_cut_the_clip_out() {
    use crate::grade::{Grade, Window};
    let mut r = rig("color-effects", Page::Color);
    r.app.color_action("add_node", &r.ctx().clone());
    r.step(vec![]);
    let undo = r.app.undo.len();
    let cst = r.find("Color Space Transform");
    let at = |r: &mut Rig, pressed| r.step(vec![egui::Event::PointerMoved(cst), egui::Event::PointerButton { pos: cst, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE }]);
    [true, false, true, false].into_iter().for_each(|p| at(&mut r, p));
    r.step(vec![]);
    let fx = |r: &Rig| r.app.grade_of(CLIP).nodes().map(|n| n.fx.iter().map(|f| f.op.label()).collect::<Vec<_>>()).collect::<Vec<_>>();
    assert_eq!(fx(&r), [vec![], vec!["Color Space Transform"]]);
    assert!(!r.find_all("Gamut").is_empty(), "its settings show below");
    // The clip strip, further down, numbers its clips too.
    let first = |r: &mut Rig| r.find_all("01").into_iter().min_by(|a, b| a.y.total_cmp(&b.y)).unwrap();
    let tile = first(&mut r);
    r.drag(cst, tile);
    assert_eq!((fx(&r), r.app.color_node, r.app.undo.len()), (vec![vec!["Color Space Transform"], vec!["Color Space Transform"]], 0, undo + 2));
    r.click_text("Remove");
    assert_eq!(fx(&r)[0].len(), 0);

    // The alpha output, by right-click on the empty grid.
    let empty = first(&mut r) + vec2(0.0, 60.0);
    r.drag_with(egui::PointerButton::Secondary, empty, empty);
    r.click_text("Add Alpha Output");
    let g = r.app.grade_of(CLIP);
    assert!(g.alpha && !g.cuts(), "nothing is picked out yet: {}", r.app.status);
    // The same clip above, with a window: itself inside, the clip below, made redder, outside.
    let cut = Grade { window: Some(Window::new(true)), alpha: true, ..Grade::default() };
    let still = |r: &Rig, p| std::thread::spawn({ let fps = r.app.fps(); move || crate::player::still(&p, SEC / 2, (640, 360), fps).unwrap().rgba }).join().unwrap();
    r.app.set_grade(CLIP, Grade { gain: [0.0, -0.3, -0.3, 0.0], ..Grade::default() });
    let plain = r.app.output_program();
    r.app.timeline.add_track(Kind::Video);
    let mut c = r.app.timeline.video[0].clips[0].clone();
    (c.grade, c.link) = (Some(cut.into()), 0);
    r.app.timeline.video[1].clips.push(c);
    r.step(vec![]);
    let (below, both) = (still(&r, plain), still(&r, r.app.output_program()));
    let px = |v: &[u8], x: usize, y: usize| <[u8; 3]>::try_from(&v[(y * 640 + x) * 4..][..3]).unwrap();
    let near = |a: [u8; 3], b: [u8; 3]| a.iter().zip(b).all(|(a, b)| a.abs_diff(b) <= 2);
    assert!(near(px(&both, 20, 20), px(&below, 20, 20)) && px(&below, 20, 20)[0] > px(&below, 20, 20)[2] + 20, "the red one below shows outside the window");
    assert!(near(px(&both, 320, 180), [255; 3]) && !near(px(&below, 320, 180), [255; 3]));
    r.app.color_action("alpha_output", &r.ctx().clone());
    assert!(!r.app.grade_of(ClipRef { track: 1, ..CLIP }).alpha, "and taken away again");
}

/// Subtitles have no look: they're not in the clip strip, so "the clip before" is never one of them.
#[test]
fn subtitles_stay_out_of_the_clip_strip() {
    let mut r = rig("compose-strip", Page::Color);
    r.app.split_at(SEC);
    let late = ClipRef { start: SEC, ..CLIP };
    r.app.set_grade(CLIP, crate::grade::Grade { saturation: 0.3, ..Default::default() });
    r.app.add_subtitle_track();
    let track = r.app.timeline.video.len() - 1;
    r.app.timeline_mon.playhead = SEC / 2;
    r.app.add_caption(track);
    r.app.timeline_mon.playhead = SEC + SEC / 2;
    r.step(vec![]);
    assert_eq!(r.app.look_clip(), Some(late));
    let ctx = r.ctx().clone();
    r.app.color_action("grade_prior1", &ctx);
    assert_eq!(r.app.grade_of(late).saturation, 0.3, "from the picture before, not the caption");
    assert_eq!(r.app.strip_clips().len(), 2);
}

/// The viewer, a still, the render and the project opened again all show the same picture, whatever the look.
#[test]
fn every_look_is_the_same_everywhere() {
    use crate::comp::{Polygon, Shape};
    use crate::fx::Fx;
    use crate::grade::{Grade, Join, Mixer, Qualifier, Window};
    let mut r = rig("compose-same", Page::Edit);
    let keyed = |g: Grade| Grade { key_gain: 0.7, qualifier: Some(Qualifier { lum: [0.3, 0.7], softs: Some([0.1, 0.2, 0.1]), blur: 12.0, ratio: 0.4, clean: [0.2, 0.1], ..Default::default() }), ..g };
    let red = || Grade { gain: [0.3, -0.1, -0.2, 0.0], ..Default::default() };
    let grades = [
        Grade { contrast: 1.5, mixer: Some(Mixer { rows: [[0.8, 0.3, 0.0], [0.0, 0.9, 0.2], [0.4, 0.0, 0.6]], ..Default::default() }), luma: [0.05, 0.1, -0.1], ..Default::default() },
        Grade { more: vec![Grade { join: Join::Parallel, ..keyed(red()) }, Grade { join: Join::Layer(crate::comp::Blend::Screen), window: Some(Window::new(true)), key_invert: true, ..red() }, Grade { saturation: 0.6, ..red() }], ..keyed(red()) },
        // Effects, and cut out: over black here, as there's nothing below.
        Grade { fx: vec![crate::grade::Effect { op: Op::Fx(Fx::named("Halation")), off: false }, crate::grade::Effect { op: Op::Grain { amount: 0.1, size: 2.0 }, off: false }], alpha: true, more: vec![red()], ..keyed(Grade::default()) },
    ];
    let mut comps = vec![Comp::new(), Comp::new()];
    let c = &mut comps[0];
    let pin = c.add_effect(Op::Fx(Fx::named("Corner Pin")));
    c.node_mut(pin).unwrap().shutter = SEC / 48;
    let c = &mut comps[1];
    let (media, out) = (c.nodes[0].id, c.output().unwrap());
    let file = c.add(Op::Clip { path: r.app.media[0].path.clone(), shift: SEC / 2 }, [0.0; 2]);
    let shape = [[0.2, 0.2], [0.8, 0.3], [0.5, 0.9]];
    let keys = [(0, shape.to_vec()), (SEC, shape.map(|p| [p[0], p[1] * 0.6]).to_vec())].into();
    let poly = c.add(Op::Polygon(Polygon { points: shape.to_vec(), keys, open: false, smooth: true, softness: 0.05, ..Default::default() }), [0.0; 2]);
    let ring = c.add(Op::Ellipse(Shape { size: [0.5, 0.5], ..Default::default() }), [0.0; 2]);
    let glow = c.add(Op::Invert, [0.0; 2]);
    c.connect(poly, ring, 0);
    c.connect(file, glow, 0);
    c.connect(ring, glow, 1);
    c.merge_into(glow, media, out, 0);
    r.app.timeline_mon.playhead = SEC / 2;
    r.app.add_subtitle_track();
    r.app.add_caption(1);
    let (dir, mut seen) = (std::env::temp_dir().join("rustcut-test"), Vec::<Vec<u8>>::new());
    for (n, (g, c)) in grades.iter().flat_map(|g| comps.iter().map(move |c| (g, c))).enumerate() {
        r.app.timeline.video[1].off = n == 1; // once without the caption
        r.app.set_grade(CLIP, g.clone());
        r.app.set_comp(CLIP, c.clone());
        r.step(vec![]);
        r.app.timeline_mon.playhead = SEC / 2;
        let (p, fps) = (r.app.output_program(), r.app.fps());
        let still = std::thread::spawn({ let p = p.clone(); move || crate::player::still(&p, SEC / 2, (1280, 720), fps).unwrap().rgba }).join().unwrap();
        let far = |a: &[u8], b: &[u8]| (a.iter().zip(b).map(|(a, b)| a.abs_diff(*b)).max().unwrap(), a.iter().zip(b).map(|(a, b)| a.abs_diff(*b) as f64).sum::<f64>() / a.len() as f64);
        // The viewer gets there when its decoder does.
        wait(&mut r, |r| r.app.timeline_mon.frame.as_ref().is_some_and(|f| f.rgba.len() == still.len() && far(&f.rgba, &still).0 <= 3));
        let file = dir.join("compose-same-out.mp4");
        let (progress, stop) = Default::default();
        crate::mf::init_thread().unwrap();
        crate::export::export(&p, &file, &Default::default(), &progress, &stop).unwrap();
        let made = crate::player::Reels::new(None, 1280).present(&file, SEC / 2 + SEC / 1000).unwrap().0.unwrap().rgba;
        assert!(far(&made, &still).1 < 3.0, "look {n}, render and still: {:?}", far(&made, &still));
        assert!(seen.iter().all(|s| far(s, &still).1 > 1.0), "look {n} is a picture of its own");
        seen.push(still);
    }
    let (before, ctx) = (r.app.output_program(), r.ctx().clone());
    let id = r.app.open.clone().unwrap();
    assert!(r.app.close_project(&ctx));
    let packed = dir.join("compose-same.rcproj");
    r.app.library.export(&id, &packed).unwrap();
    let id = r.app.library.import(&packed).unwrap();
    r.app.open_project(&id, &ctx);
    assert!(r.app.output_program() == before, "exported, imported and opened");
}

/// The clip strip's graded pictures follow the clip's own when that changes (another poster frame, another file).
#[test]
fn strip_pictures_follow_their_clip() {
    let mut r = rig("compose-poster", Page::Color);
    r.app.set_grade(CLIP, crate::grade::Grade { saturation: 0.0, gain: [0.0, 0.0, 0.0, 0.3], ..Default::default() });
    r.step(vec![]);
    let ctx = r.ctx().clone();
    let picture = |r: &mut Rig| r.app.strip_picture(&ctx, CLIP, &mut 9).unwrap().id();
    let old = picture(&mut r);
    assert_eq!(picture(&mut r), old, "kept while nothing changes");
    let path = r.app.media[0].path.clone();
    r.app.media[0].meta.poster = Some(SEC * 3 / 2);
    r.app.probes.remove(&path);
    r.app.request_probe(&path);
    wait(&mut r, |r| matches!(r.app.probes.get(&path), Some(crate::app::Probe::Ok { .. })));
    r.step(vec![]);
    assert!(picture(&mut r) != old, "the old poster frame, graded");
}

/// A compound clip looks and sounds like the clips in it, follows edits inside, can be sped up, nested, taken apart and saved.
#[test]
fn compound_clips_work_end_to_end() {
    use crate::timeline::Kind;
    let dir = std::env::temp_dir().join("rustcut-test");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("nested.mp4");
    crate::export::tests::make_clip(&path, 4);
    let library = dir.join("nested-library");
    let _ = std::fs::remove_dir_all(&library);
    let mut r = Rig::new(&library);
    let ctx = r.ctx().clone();
    r.app.new_project("Nested", &ctx);
    r.app.import(vec![path.clone()], Then::Append);
    wait(&mut r, |r| !r.app.timeline.is_empty());
    r.app.page = Page::Edit;
    let still = |r: &Rig, t: i64| {
        let (p, fps, [w, h]) = (r.app.output_program(), r.app.fps(), r.app.canvas().unwrap());
        std::thread::spawn(move || crate::player::still(&p, t, (w, h), fps).unwrap().rgba).join().unwrap()
    };
    let sound = |r: &Rig, t: i64| {
        let p = r.app.output_program();
        std::thread::spawn(move || {
            crate::mf::init_thread().unwrap();
            let mut s: Vec<_> = p.audio.iter().map(|a| crate::audio::Source::new(a.clone(), t)).collect();
            crate::audio::mix(&mut s, &mut Vec::new(), 9600).chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect::<Vec<_>>()
        }).join().unwrap()
    };
    let near = |a: &[u8], b: &[u8]| a.len() == b.len() && a.iter().zip(b).map(|(a, b)| a.abs_diff(*b) as u64).sum::<u64>() as f64 / (a.len() as f64) < 1.0;
    let rms = |s: &[i16]| (s.iter().map(|v| (*v as f64).powi(2)).sum::<f64>() / s.len() as f64).sqrt();
    // Two halves with a dissolve, the second quieter, and a title over them that lets the picture through.
    r.app.split_at(2 * SEC);
    r.app.timeline.audio[0].clips[1].volume = -6.0;
    r.app.timeline_mon.playhead = 2 * SEC;
    r.app.selection.clear();
    r.app.add_transition(&[Kind::Video]);
    let title = crate::app::effects::library().iter().position(|i| i.name == "Lower Third").unwrap();
    r.app.place_generated(title, SEC, 2 * SEC, None);
    let times = [SEC / 2, 3 * SEC / 2, 2 * SEC, 3 * SEC];
    let (looks, was): (Vec<_>, _) = (times.iter().map(|&t| still(&r, t)).collect(), r.app.timeline.clone());
    let (loud, quiet) = (rms(&sound(&r, SEC)), rms(&sound(&r, 3 * SEC)));
    assert!(loud > 1000.0 && (loud / quiet - 2.0).abs() < 0.1);
    r.app.run_action("select_all", &ctx);
    let steps = r.app.undo.len();
    r.app.new_compound();
    let on = |r: &Rig| r.app.timeline.video.iter().chain(&r.app.timeline.audio).map(|t| t.clips.len()).sum::<usize>();
    assert_eq!((r.app.undo.len(), on(&r), r.app.timelines.len()), (steps + 1, 2, 2), "{}", r.app.status);
    for (t, look) in times.iter().zip(&looks) {
        assert!(near(&still(&r, *t), look), "the picture at {t}");
    }
    assert!((rms(&sound(&r, SEC)) / loud - 1.0).abs() < 0.02 && (rms(&sound(&r, 3 * SEC)) / quiet - 1.0).abs() < 0.02);
    // It has a picture of its own and a waveform, and stays out of the pool.
    wait(&mut r, |r| { let m = r.app.media.last().unwrap(); m.thumb.is_some() && r.app.waves.get(&m.path).is_some_and(|w| w.len() > 100) });
    assert!(!r.app.media.last().unwrap().offline && !r.app.pool_items().contains(&(r.app.media.len() - 1)));
    // A render shows it too, and won't write over a file inside it.
    let out = dir.join("nested-out.mp4");
    let render = |r: &Rig, out: std::path::PathBuf| {
        let p = r.app.output_program();
        std::thread::spawn(move || crate::export::export(&p, &out, &Default::default(), &Default::default(), &Default::default()).map_err(|e| e.message())).join().unwrap()
    };
    render(&r, out.clone()).unwrap();
    assert!(render(&r, path.clone()).unwrap_err().contains("one of the clips"));
    // Undo and redo.
    r.app.undo();
    assert!(r.app.timeline == was);
    r.app.redo();
    // Backwards and frozen it goes by its own time.
    let (v, whole) = (CLIP, r.app.timeline.clone());
    r.app.change_speed(&[v], -1.0);
    let t = r.app.timeline.get(v).unwrap().when(3 * SEC / 2 + SEC / 60);
    assert!((-1..=1).any(|n| near(&still(&r, t + n * SEC / 30), &looks[1])), "{t}");
    r.app.timeline = whole.clone();
    r.app.timeline.freeze(v, SEC / 2);
    assert!(near(&still(&r, 3 * SEC), &looks[0]));
    r.app.timeline = whole;
    // Double-click opens it where the playhead is; an edit in there shows outside.
    r.step(vec![]);
    r.app.timeline_mon.playhead = SEC;
    let old = r.app.media.last().unwrap().path.clone();
    let name = r.find_all("Compound Clip").into_iter().max_by(|a, b| a.y.total_cmp(&b.y)).unwrap();
    r.step(vec![egui::Event::PointerMoved(name)]);
    for pressed in [true, false, true, false] {
        r.step(vec![egui::Event::PointerButton { pos: name, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() }]);
    }
    r.step(vec![]);
    assert_eq!((r.app.current_tl, r.app.timeline_mon.playhead), (1, SEC), "{}", r.app.status);
    r.app.timeline.video[1].clips.clear();
    r.app.clip_board = vec![(Kind::Video, 0, crate::timeline::Clip { media: r.app.media.len() - 1, src_out: SEC, ..Default::default() })];
    let now = r.app.timeline.clone();
    r.app.paste_clips(false);
    assert!(r.app.timeline == now && r.app.status.contains("inside itself"), "{}", r.app.status);
    r.app.switch_timeline(0);
    assert!(r.app.media.last().unwrap().path != old && !near(&still(&r, 3 * SEC / 2), &looks[1]) && near(&still(&r, SEC / 2), &looks[0]));
    // One in another, then from disk again: the same picture, and nothing to save.
    r.app.run_action("select_all", &ctx);
    r.app.new_compound();
    let look = still(&r, 3 * SEC / 2);
    r.app.save_project();
    let id = r.app.open.clone().unwrap();
    r.app.close_project(&ctx);
    r.app.open_project(&id, &ctx);
    assert!(!r.app.edited() && near(&still(&r, 3 * SEC / 2), &look));
    // The timelines in use stay; taken apart twice the clips are back.
    r.app.delete_timeline(1);
    assert_eq!(r.app.timelines.len(), 3, "{}", r.app.status);
    for _ in 0..2 {
        r.app.run_action("select_all", &ctx);
        r.app.decompose();
    }
    let bare = |t: &crate::timeline::Track| t.clips.iter().map(|c| (c.start, c.src_in, c.src_out, c.volume, c.trans_in.clone())).collect::<Vec<_>>();
    assert_eq!((bare(&r.app.timeline.video[0]), bare(&r.app.timeline.audio[0])), (bare(&was.video[0]), bare(&was.audio[0])));
    assert!(near(&still(&r, 3 * SEC / 2), &look));
    let links: Vec<u64> = r.app.timeline.video[0].clips.iter().map(|c| c.link).collect();
    assert!(links[0] != 0 && links[0] != links[1] && links == r.app.timeline.audio[0].clips.iter().map(|c| c.link).collect::<Vec<_>>());
    // Now they can go, with their hidden pool items.
    r.app.delete_timeline(2);
    r.app.delete_timeline(1);
    assert_eq!((r.app.timelines.len(), r.app.media.iter().filter(|m| crate::nest::id(&m.path).is_some()).count()), (1, 0), "{}", r.app.status);
    assert!(near(&still(&r, 3 * SEC / 2), &look));
}

/// Compound clips keep each track's sound, never end up inside themselves, and show titles in a project without pictures.
#[test]
fn compound_clips_keep_what_tracks_do() {
    let dir = std::env::temp_dir().join("rustcut-test").join("compound-tracks");
    let mut r = Rig::new(&dir);
    let info = crate::mf::Info { width: 0, height: 0, fps: (30, 1), duration: 9 * SEC, has_audio: true, still: false };
    r.app.media.push(crate::app::Media { path: "no-such.wav".into(), name: "a".into(), bin: 0, info, meta: Default::default(), thumb: None, thumb_px: None, offline: true });
    let put = |r: &mut Rig, track: usize| r.app.timeline.place(Kind::Audio, track, crate::timeline::Clip { src_out: 4 * SEC, ..Default::default() });
    let (a, b) = (put(&mut r, 0), put(&mut r, 1));
    (r.app.timeline.audio[0].volume, r.app.timeline.audio[1].pan) = (-10.0, 0.5);
    let sound = |r: &Rig| r.app.output_program().audio.iter().flatten().filter(|s| s.path.is_some()).map(|s| (s.volume, s.pan)).collect::<Vec<_>>();
    let levels = |r: &Rig| {
        let mut v: Vec<_> = r.app.timeline.audio.iter().filter(|t| !t.clips.is_empty()).map(|t| (t.volume, t.pan)).collect();
        v.sort_by(|a, b| a.partial_cmp(b).unwrap());
        v
    };
    let (heard, was) = (sound(&r), levels(&r));
    r.app.selection = vec![a, b];
    r.app.new_compound();
    // Both faders are inside now, and the clip goes through neither again.
    assert_eq!(levels(&r), [(0.0, 0.0)]);
    let clip = r.app.selection[0];
    let inside = crate::nest::get(&r.app.media[r.app.timeline.get(clip).unwrap().media].path).unwrap();
    assert_eq!(inside.program.audio.iter().flatten().filter(|s| s.path.is_some()).map(|s| (s.volume, s.pan)).collect::<Vec<_>>(), heard);
    r.app.decompose();
    assert_eq!(levels(&r), was, "{}", r.app.status);
    r.app.undo();
    // Put where it's turned down and beside a muted track, what comes back is turned down and not muted.
    r.app.timeline.audio[clip.track].volume = -6.0;
    r.app.timeline.audio.push(crate::timeline::Track { off: true, ..Default::default() });
    r.app.selection = vec![clip];
    r.app.decompose();
    assert_eq!(levels(&r), [(-16.0, 0.0), (-6.0, 0.5)]);
    assert!(r.app.timeline.audio.iter().all(|t| t.clips.is_empty() || !t.off));

    // Soloed inside: the silent one stays silent when it comes back.
    let mut r = Rig::new(&dir.join("solo"));
    r.app.media.push(crate::app::Media { path: "no-such.wav".into(), name: "a".into(), bin: 0, info: crate::mf::Info { width: 0, height: 0, fps: (30, 1), duration: 9 * SEC, has_audio: true, still: false }, meta: Default::default(), thumb: None, thumb_px: None, offline: true });
    r.app.selection = (0..2).map(|t| r.app.timeline.place(Kind::Audio, t, crate::timeline::Clip { src_out: 4 * SEC, ..Default::default() })).collect();
    r.app.new_compound();
    let i = r.app.timelines.len() - 1;
    r.app.timelines[i].timeline.audio[0].solo = true;
    r.app.decompose();
    assert_eq!(r.app.timeline.audio.iter().filter(|t| !t.clips.is_empty() && !t.off).count(), 1);
    // Captions alone keep their look.
    let mut r = Rig::new(&dir.join("captions"));
    r.app.media.push(crate::app::Media { path: "no-such.wav".into(), name: "a".into(), bin: 0, info: crate::mf::Info { width: 0, height: 0, fps: (30, 1), duration: 9 * SEC, has_audio: true, still: false }, meta: Default::default(), thumb: None, thumb_px: None, offline: true });
    let look = std::sync::Arc::new(crate::text::Text { size: 0.2, ..Default::default() });
    r.app.timeline.video = vec![Default::default(), crate::timeline::Track { subtitle: Some(look.clone()), ..Default::default() }];
    r.app.timeline.video[1].clips = vec![crate::timeline::Clip { src_out: SEC, caption: true, name: "Hello".into(), ..Default::default() }];
    r.app.timeline.video[0].volume = 1.0; // not plain: the compound clip gets a track of its own
    r.app.selection = vec![crate::timeline::ClipRef { kind: Kind::Video, track: 1, start: 0 }];
    r.app.new_compound();
    assert_eq!(r.app.timelines.last().unwrap().timeline.video[0].subtitle, Some(look), "{}", r.app.status);

    // Titles alone, in a project with only sound: as big as the timeline shows them.
    let mut r = Rig::new(&dir.join("titles"));
    let i = crate::app::effects::library().iter().position(|i| i.name == "Lower Third").unwrap();
    r.app.place_generated(i, 0, 4 * SEC, None);
    r.app.selection = vec![CLIP];
    r.app.new_compound();
    let m = r.app.timeline.get(r.app.selection[0]).unwrap().media;
    assert_eq!((r.app.media[m].info.width, r.app.media[m].info.height), (1920, 1080));
    // Main shows A, A shows C. C taken out of A, A put into C: undoing the first would close the loop.
    r.app.open_compound();
    r.step(vec![]);
    let a = r.app.current_tl;
    r.app.selection = vec![CLIP];
    r.app.new_compound();
    r.app.open_compound();
    r.step(vec![]);
    let c = r.app.current_tl;
    assert!(a != 0 && c != a);
    r.app.switch_timeline(a);
    let before = r.app.timeline.clone();
    r.app.timeline.remove(&[CLIP]);
    r.app.commit(before);
    r.app.switch_timeline(c);
    r.app.timeline.place(Kind::Video, 3, crate::timeline::Clip { media: m, src_out: SEC, ..Default::default() });
    r.app.switch_timeline(a);
    r.app.undo();
    assert!(r.app.timeline.is_empty() && r.app.status.contains("inside itself"), "{}", r.app.status);
}

/// Trails shows the frames before, forwards and backwards, the same in the viewer's way, a still's and a render's.
#[test]
fn trails_show_the_frames_before() {
    use crate::comp::Mix;
    let dir = std::env::temp_dir().join("rustcut-test");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("trails.mp4");
    crate::app::compose::tests::panning_clip(&path, 40);
    let mut r = Rig::new(&dir.join("trails-library"));
    r.app.import(vec![path.clone()], Then::Append);
    wait(&mut r, |r| !r.app.timeline.is_empty());
    let frame = SEC / 30;
    let still = |r: &Rig, n: i64| {
        let (p, fps) = (r.app.output_program(), r.app.fps());
        std::thread::spawn(move || crate::player::still(&p, n * frame + SEC / 1000, (960, 540), fps).unwrap().rgba).join().unwrap()
    };
    let put = |r: &mut Rig, echoes: f32, spacing: f32, strength: f32, mix: Mix| {
        let mut c = Comp::new();
        let out = c.output();
        super::super::compose::add_node(&mut c, Op::Trails { echoes, spacing, strength, mix, fps: None }, out, [0.0; 2]);
        r.app.set_comp(CLIP, c);
        r.step(vec![]);
    };
    // The most any pixel is off, compression aside.
    let off = |a: &[u8], b: &[u8]| a.iter().zip(b).map(|(a, b)| a.abs_diff(*b) as f64).sum::<f64>() / a.len() as f64;
    for speed in [1.0, -1.0] {
        let c = r.app.timeline.get_mut(CLIP).unwrap();
        (c.comp, c.rate) = (None, crate::timeline::Rate { speed, from: if speed < 0.0 { 40 * frame } else { 0 }, ..Default::default() });
        r.step(vec![]);
        // Played backwards, the frames before on screen are the later ones of the file.
        let plain: Vec<Vec<u8>> = (16..=20).map(|n| still(&r, n)).collect();
        assert!(off(&plain[4], &plain[2]) > 3.0);
        put(&mut r, 2.0, 2.0, 1.0, Mix::Average);
        let want: Vec<u8> = (0..plain[0].len()).map(|i| ((plain[4][i] as u32 + plain[2][i] as u32 + plain[0][i] as u32) as f32 / 3.0).round() as u8).collect();
        assert!(off(&still(&r, 20), &want) < 0.6, "{speed}: {}", off(&still(&r, 20), &want));
        put(&mut r, 1.0, 2.0, 1.0, Mix::Lighten);
        let want: Vec<u8> = (0..plain[0].len()).map(|i| plain[4][i].max(plain[2][i])).collect();
        assert!(off(&still(&r, 20), &want) < 0.6, "{speed}");
        put(&mut r, 5.0, 1.0, 0.0, Mix::Average);
        assert!(off(&still(&r, 20), &plain[4]) < 0.6);
        // One decoder, however many frames it shows, and the same picture as a still's.
        put(&mut r, 5.0, 1.0, 0.6, Mix::Average);
        let stack = r.app.output_program().video[0].stack.clone().unwrap();
        let shown = std::thread::spawn(move || {
            crate::mf::init_thread().unwrap();
            let mut reels = crate::player::Reels::new(crate::mf::Gpu::new().ok(), 960);
            let all: Vec<_> = (10..=20).map(|n| stack.render(&mut reels, n * frame, 960, 540).unwrap().to_rgba()).collect();
            assert_eq!(reels.decoders(), 1);
            all
        }).join().unwrap();
        assert!(off(&shown[10], &still(&r, 20)) < 0.1);
    }
    // Slowed down with frames mixed, the newest one is still what the clip shows without trails.
    let c = r.app.timeline.get_mut(CLIP).unwrap();
    (c.comp, c.src_out, c.rate) = (None, 60 * frame, crate::timeline::Rate { speed: 0.25, blend: true, ..Default::default() });
    r.step(vec![]);
    let plain = still(&r, 22);
    assert!(off(&plain, &still(&r, 20)) > 1.0);
    put(&mut r, 5.0, 1.0, 0.0, Mix::Average);
    assert!(off(&still(&r, 22), &plain) < 0.6, "{}", off(&still(&r, 22), &plain));
    let c = r.app.timeline.get_mut(CLIP).unwrap();
    (c.src_out, c.rate) = (40 * frame, Default::default());
    put(&mut r, 5.0, 1.0, 0.6, Mix::Average);
    let out = dir.join("trails-out.mp4");
    let (p, o) = (r.app.output_program(), out.clone());
    std::thread::spawn(move || crate::export::export(&p, &o, &crate::export::Settings { sound: crate::export::Sound::None, ..Default::default() }, &Default::default(), &Default::default()).unwrap()).join().unwrap();
    let look = still(&r, 20);
    let made = std::thread::spawn(move || {
        crate::mf::init_thread().unwrap();
        crate::player::Reels::new(None, 960).present(&out, 20 * frame + SEC / 1000).unwrap().0.unwrap().rgba
    }).join().unwrap();
    assert!(off(&made, &look) < 3.0, "{}", off(&made, &look));
    // A frozen clip has none.
    r.app.timeline.get_mut(CLIP).unwrap().rate = crate::timeline::Rate { speed: 0.0, from: 10 * frame, ..Default::default() };
    assert!(off(&still(&r, 3), &still(&r, 30)) < 0.01);
}

/// The Time Stretcher shows the frames it should and makes the ones between them, whatever the clip's own speed, the same in
/// the viewer, a still and a render.
#[test]
fn time_stretcher_works_end_to_end() {
    use crate::flow::Fill;
    let dir = std::env::temp_dir().join("rustcut-test");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("stretch.mp4");
    crate::app::compose::tests::panning_clip(&path, 40);
    let mut r = Rig::new(&dir.join("stretch-library"));
    r.app.import(vec![path.clone()], Then::Append);
    r.app.page = Page::Compose;
    wait(&mut r, |r| r.app.timeline_mon.frame.is_some());
    let frame = SEC / 30;
    // How far off the picture is from what the camera saw at frame `f`, in levels.
    let tex = crate::track::tests::texture(1100, 640, 7);
    let off = |rgba: &[u8], f: f32| {
        let (mut sum, mut n) = (0.0, 0.0);
        for y in (40..500).step_by(7) {
            for x in (40..920).step_by(7) {
                let (u, v) = (x as f32 + 20.0 + 3.0 * f, y as f32 + 20.0 + 2.0 * f);
                let (x0, y0) = (u as usize, v as usize);
                let at = |x: usize, y: usize| tex.px[y * tex.w + x];
                let line = |y: usize| at(x0, y) + (at(x0 + 1, y) - at(x0, y)) * u.fract();
                sum += ((line(y0) + (line(y0 + 1) - line(y0)) * v.fract()) * 255.0 - rgba[(y * 960 + x) * 4 + 1] as f32).abs();
                n += 1.0;
            }
        }
        sum / n
    };
    let still = |r: &Rig, t: i64| {
        let (p, fps) = (r.app.output_program(), r.app.fps());
        // `frame` is a hair short.
        std::thread::spawn(move || crate::player::still(&p, t + SEC / 1000, (960, 540), fps).unwrap().rgba).join().unwrap()
    };
    // At 100 % as it's added, else with keys of its own: `keys`, or those of that speed.
    let put = |r: &mut Rig, speed: f32, fill: Fill, keys: &[(i64, f32)]| {
        let mut c = Comp::new();
        let op = Op::catalog().into_iter().find(|(_, op)| op.label() == "Time Stretcher").unwrap().1;
        let out = c.output();
        let id = super::super::compose::add_node(&mut c, op, out, [0.0; 2]);
        let n = c.node_mut(id).unwrap();
        n.op = Op::Stretch { frame: 0.0, fill, count: None };
        let back = r.app.timeline.get(CLIP).unwrap().rate.speed < 0.0;
        let steady = if back { [(-frame, speed * 0.4), (39 * frame, 0.0)] } else { [(0, 0.0), (40 * frame, speed * 0.4)] };
        for &(t, v) in if keys.is_empty() && speed != 100.0 { &steady[..] } else { keys } {
            n.anim.entry("Source Frame".into()).or_default().set(t, v);
        }
        n.anim.values_mut().flat_map(|c| &mut c.keys).for_each(|k| k.interp = crate::anim::Interp::Linear);
        r.app.set_comp(CLIP, c);
        r.step(vec![]);
        id
    };
    // As it's added it changes nothing: frame 0 is keyed at the start and the last one at the end. A number set in between is a
    // key there; without keys the number is the frame that stays.
    let id = put(&mut r, 100.0, Fill::Flow, &[]);
    let mut c = r.app.comp_of(CLIP);
    let keys: Vec<(i64, f32)> = c.node(id).unwrap().anim["Source Frame"].keys.iter().map(|k| (k.t, k.v)).collect();
    assert!(keys.len() == 2 && keys[0] == (0, 0.0) && keys[1].1 == 39.0 && (keys[1].0 - 39 * frame).abs() < 100, "{keys:?}");
    assert!(off(&still(&r, 21 * frame), 21.0) < 4.0);
    // The first key's handle, a third of the way along the line, pulled down flat: it starts slowly. One undo step.
    {
        r.app.comp_sel = Some(id);
        (0..2).for_each(|_| r.step(vec![]));
        let button = r.find("Edit Curve");
        click(&mut r, button);
        (0..2).for_each(|_| r.step(vec![]));
        let picked = r.app.key_sel.clone();
        assert!(r.app.show_spline && picked.len() == 2, "{picked:?}");
        let (low, high) = (egui::pos2(in_spline(&mut r, "0").x, value_y(&mut r, "0")), value_y(&mut r, "40"));
        let y = |v: f32| low.y + (high - low.y) * v / 40.0;
        let mut x = std::collections::HashMap::new();
        for i in 0..2000 {
            let at = low.x + 30.0 + i as f32 * 2.0;
            click(&mut r, egui::pos2(at, y(35.0)));
            let f = r.app.fps().frame_of(r.app.timeline_mon.playhead);
            x.entry(f).or_insert(at);
            if f >= 15 {
                break;
            }
        }
        r.app.key_sel = picked;
        (0..2).for_each(|_| r.step(vec![]));
        let undo = r.app.undo.len();
        r.drag(egui::pos2(x[&13], y(13.0)), egui::pos2(x[&13], y(0.0)));
        let curve = r.app.comp_of(CLIP).node(id).unwrap().anim["Source Frame"].clone();
        let [t, v] = curve.keys[0].bend[1].expect("the handle moved");
        assert!((t / frame as f32 - 13.0).abs() < 1.0 && v.abs() < 1.0 && curve.keys[1].bend == [None; 2], "{t} {v} {curve:?}");
        assert_eq!(r.app.undo.len(), undo + 1);
        let slow = curve.value(12 * frame).unwrap();
        assert!((3.0..9.0).contains(&slow) && off(&still(&r, 12 * frame), slow) < 8.0, "{slow}: {}", off(&still(&r, 12 * frame), slow));
        r.app.undo();
        r.app.show_spline = false;
        r.step(vec![]);
    }
    let n = c.node_mut(id).unwrap();
    let mut op = n.op_at(20 * frame).into_owned();
    let Op::Stretch { frame: number, .. } = &mut op else { unreachable!() };
    *number = 5.0;
    n.edit_at(20 * frame, op);
    r.app.set_comp(CLIP, c.clone());
    assert!(off(&still(&r, 20 * frame), 5.0) < 4.0 && off(&still(&r, 10 * frame), 2.5) < 4.0 && off(&still(&r, 39 * frame), 39.0) < 4.0);
    let n = c.node_mut(id).unwrap();
    n.anim.clear();
    if let Op::Stretch { frame, .. } = &mut n.op {
        *frame = 12.0;
    }
    r.app.set_comp(CLIP, c);
    assert!(off(&still(&r, 0), 12.0) < 4.0 && off(&still(&r, 30 * frame), 12.0) < 4.0);
    // Half as fast: every other picture is between two frames.
    put(&mut r, 50.0, Fill::Flow, &[]);
    for n in [0, 6, 7, 21] {
        let e = off(&still(&r, n * frame), n as f32 / 2.0);
        assert!(e < 4.0, "picture {n}: {e}");
    }
    let (flow, true_place) = (still(&r, 7 * frame), 3.5);
    for fill in [Fill::Blend, Fill::Nearest] {
        put(&mut r, 50.0, fill, &[]);
        let e = off(&still(&r, 7 * frame), true_place);
        assert!(e > 1.5 * off(&flow, true_place), "{fill:?}: {e} against {}", off(&flow, true_place));
    }
    // The viewer and a render show the same.
    put(&mut r, 50.0, Fill::Flow, &[]);
    r.app.timeline_mon.playhead = 7 * frame + SEC / 1000;
    wait(&mut r, |r| r.app.timeline_mon.frame.as_ref().is_some_and(|f| f.width == 960 && off(&f.rgba, true_place) < 4.0));
    let made = dir.join("stretch-out.mp4");
    let (progress, stop) = Default::default();
    crate::mf::init_thread().unwrap();
    crate::export::export(&r.app.output_program(), &made, &Default::default(), &progress, &stop).unwrap();
    let mut reels = crate::player::Reels::new(None, 960);
    for n in [7, 23, 38] {
        reels.rest();
        let f = reels.present(&made, n * frame + SEC / 1000).unwrap().0.unwrap();
        assert!(off(&f.rgba, n as f32 / 2.0) < 5.0, "rendered picture {n}: {}", off(&f.rgba, n as f32 / 2.0));
    }
    // Slower, then held, then backwards.
    put(&mut r, 0.0, Fill::Flow, &[(0, 0.0), (15 * frame, 11.25), (25 * frame, 11.25), (35 * frame, 1.0)]);
    assert!(off(&still(&r, 10 * frame), 7.5) < 4.0 && off(&still(&r, 20 * frame), 11.25) < 4.0 && off(&still(&r, 34 * frame), 2.025) < 4.0);
    // On a clip slowed down on the timeline it fills in between at 100 %; backwards and cut apart it goes on as before.
    put(&mut r, 100.0, Fill::Flow, &[]);
    let set = |r: &mut Rig, speed: f64| {
        let c = r.app.timeline.get_mut(CLIP).unwrap();
        c.rate = crate::timeline::Rate { speed, from: if speed < 0.0 { 40 * frame } else { 0 }, ..Default::default() };
        r.step(vec![]);
    };
    set(&mut r, 0.25);
    assert!(off(&still(&r, 10 * frame), 2.5) < 4.0, "{}", off(&still(&r, 10 * frame), 2.5));
    // There, a number set at any frame of the timeline is what that frame shows, also between two frames of the file.
    for n in [9, 10, 11] {
        r.app.timeline_mon.playhead = r.app.fps().time_of(n);
        let mut c = r.app.comp_of(CLIP);
        let node = c.nodes.iter_mut().find(|n| matches!(n.op, Op::Stretch { .. })).unwrap();
        let kt = r.app.key_time(CLIP, &node.op, r.app.timeline_mon.playhead);
        node.anim.get_mut("Source Frame").unwrap().set(kt, 20.0 - n as f32);
        r.app.set_comp(CLIP, c);
    }
    assert!([9, 10, 11].iter().all(|&n| off(&still(&r, n * frame), 20.0 - n as f32) < 4.0));
    set(&mut r, -1.0);
    r.app.timeline.get_mut(CLIP).unwrap().comp = None;
    let plain = still(&r, 8 * frame);
    put(&mut r, 100.0, Fill::Flow, &[]);
    let at = |p: &[u8]| (0..160).map(|q| q as f32 / 4.0).min_by(|a, b| off(p, *a).total_cmp(&off(p, *b))).unwrap();
    assert_eq!((at(&plain), at(&still(&r, 8 * frame))), (31.0, 31.0));
    put(&mut r, 50.0, Fill::Flow, &[]);
    for n in [3, 4, 5, 32, 33] {
        // Backwards the first picture is the last frame.
        let e = off(&still(&r, n * frame), 39.0 - n as f32 / 2.0);
        assert!(e < 4.0, "backwards, picture {n}: {e}");
    }
    set(&mut r, 1.0);
    put(&mut r, 50.0, Fill::Flow, &[]);
    let whole = still(&r, 33 * frame);
    r.app.timeline.split(CLIP, 20 * frame);
    r.step(vec![]);
    assert!(still(&r, 33 * frame) == whole, "a cut changes nothing");
    // The source viewer opens at the frame on screen, wherever the clock is within a frame the picture is that frame's, and
    // a copy starts at its new clip's first frame, whichever way that plays.
    r.app.timeline_mon.playhead = 14 * frame + frame * 9 / 10;
    r.app.match_frame();
    assert!((r.app.source_mon.playhead - 7 * frame).abs() < 100, "{}", r.app.source_mon.playhead);
    let stack = r.app.output_program().video[0].stack.clone().unwrap();
    let mut shown = |t: i64| stack.show(&mut reels, t, 1).unwrap().0.rgba;
    assert!(shown(7 * frame + 10) == shown(7 * frame + frame * 3 / 4));
    let copied = r.app.timeline.copy(&[CLIP]);
    let c = r.app.timeline.get_mut(CLIP).unwrap();
    (c.comp, c.rate) = (None, crate::timeline::Rate { speed: -1.0, from: 20 * frame, ..Default::default() });
    r.app.timeline.paste_attributes(&copied, &[CLIP], crate::timeline::Attributes { speed: false, ..Default::default() });
    let c = r.app.timeline.get(CLIP).unwrap();
    let look = c.comp.as_ref().unwrap();
    assert!((look.shown_at(c.look_at(c.start)) - 19 * frame).abs() < 100 && (look.shown_at(c.look_at(c.start) - 11 * frame) - 27 * frame / 2).abs() < 100, "half as fast backwards");
    set(&mut r, 1.0);
    put(&mut r, 50.0, Fill::Flow, &[]);
    // A frozen clip holds the frame that was there.
    r.app.timeline.freeze(CLIP, 14 * frame);
    r.step(vec![]);
    assert!(off(&still(&r, 5 * frame), 7.0) < 4.0);
}

/// Easing with no keys selected changes nothing: no undo step, and redo is still there.
#[test]
fn easing_nothing_keeps_redo() {
    let mut r = rig("ease-nothing", Page::Compose);
    let before = r.app.timeline.clone();
    r.app.timeline.mark_in = Some(0);
    r.app.commit(before);
    r.app.undo();
    let steps = (r.app.undo.len(), r.app.redo.len());
    press(&mut r, Modifiers::SHIFT, Key::S);
    r.step(vec![]);
    assert!(r.app.status.starts_with("Select keys"), "{}", r.app.status);
    assert_eq!((r.app.undo.len(), r.app.redo.len(), steps.1), (steps.0, 1, 1));
    assert!(r.app.timeline.get(CLIP).unwrap().comp.is_none());
}
